//! Host 租约的进程内快照：事件写路径上的 fence 判定只读这里。
//!
//! 背景（2026-12-02 两次停摆）：`control.sqlite3` 是全局单写者，续租写进去与逐帧事件写入
//! 争同一把写锁。抖动期间续租失败，`daemon_instances.lease_expires_at_ms` 停在旧值，任何
//! 业务 tick 的 fence 判定都会读到「已过期」并返回终态 `Fenced`，整个 Supervisor 停摆。
//!
//! 现在租约真值落在独立的 `lease.sqlite3`（见 [`super::lease_store`]），本模块是它的
//! **内存投影**：续租线程写成功后把新的到期时刻发布到这里，`check_fence` 只做一次原子读。
//! 判定因此与库体量、连接数、写锁抖动无关。
//!
//! 开销口径（热路径上唯一的成本）：
//! - 一次 [`fence`] 指令 + 4 次 `Relaxed` 原子读 + 1 次 `Acquire` 校验读，常数级；
//! - 身份比对是两次字符串哈希（`host_id` + `generation`，不分配内存）；
//! - 不加锁、不分配、不碰文件系统、不发 SQL。
//!
//! 判定三分支，任何一支都不引入新的阻塞点：
//! - [`FenceDecision::Allow`]：本进程领取的这一代仍在有效期内，或落在常驻宽限（TTL/2）内；
//! - [`FenceDecision::Deny`]：已确证代际失效或超出宽限期，终态、不可重试；
//! - [`FenceDecision::Unknown`]：本进程没有这一代的快照（例如测试里手工构造的记录、
//!   或宿主处于 `upgrade_requested` 等非运行态），调用方回落到控制面库的**既有**只读
//!   判据。这条回落保证语义与改造前逐字一致，不是新增 IO。

use crate::domain::runtime::DaemonHostRecord;
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    hint::spin_loop,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU8, AtomicU64, Ordering, fence},
    },
};

/// 读侧最多重试次数。
///
/// 写侧在进程内互斥下只做「置奇数 → 4 次原子写 → 置偶数」，临界区只有几条指令；
/// 读侧撞上进行中的写入时重试一次即可拿到稳定快照。上限存在的意义是**让读侧永远
/// 有界**：拿不到稳定快照就返回 `Unknown`，交给旧判据，绝不在这里自旋等待。
const SNAPSHOT_READ_ATTEMPTS: u32 = 8;

/// 本进程还没有发布过任何租约。
const STATE_ABSENT: u8 = 0;
/// 宿主处在 `running`，可以判定。
const STATE_RUNNING: u8 = 1;
/// 已确证代际失效：终态。
const STATE_FENCED: u8 = 2;
/// 宿主处在 `upgrade_requested` / `handoff_ready` 等非运行态。
///
/// 这些状态下 `check_fence` / `ensure_fence` 的既有判据是「`state = 'running'`」，
/// 直接判死而不是放行。这里不做判断，回落到控制面库，逐字保持改造前的语义。
const STATE_NOT_RUNNING: u8 = 3;

/// 续租重试宽限期的分母：TTL 30 秒 → 宽限 15 秒。
///
/// 依据：`HOST_RENEW_INTERVAL_MS` 是 TTL 的三分之一（10 秒），一次抖动最多吃掉两个
/// 续租窗口；宽限取 TTL 的一半，等于「连丢两拍续租」仍然只收紧准入、不收摊子，
/// 而连丢三拍（超过 30 秒）说明续租线程已经不在了，必须 fail-closed。
const RENEW_GRACE_DENOMINATOR: u64 = 2;

/// 进程内租约快照。
static SNAPSHOT: LeaseSnapshot = LeaseSnapshot::new();

/// 写侧进程内互斥：让「置奇数 → 写 → 置偶数」成为单个写者的序列。
///
/// 它只在领取与续租时加（每 10 秒一次），**不在 fence 读路径上**：读侧永远无锁。
/// 没有这把锁就必须用 CAS 自旋来争夺序号写权，代价与不确定性都更高。
static WRITER: Mutex<()> = Mutex::new(());

/// 一份可读的租约快照。
#[derive(Debug, Clone, Copy)]
struct Snapshot {
    /// `host_id` 与 `generation` 的联合哈希；与热路径上重新算出的值比对。
    identity: u64,
    /// 租约硬到期时刻；越过之后不再接收新工作。
    expires_at_ms: u64,
    /// 允许写入的最后时刻；正常等于 `expires_at_ms`，续租重试期间放宽到 `expires + TTL/2`。
    grace_deadline_ms: u64,
    state: u8,
}

/// fence 判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FenceDecision {
    /// 本进程这一代仍然有效：放行。
    Allow,
    /// 已确证失效：终态。
    Deny,
    /// 本进程没有这一代的快照：调用方回落到既有只读判据。
    Unknown,
}

struct LeaseSnapshot {
    /// 序号：奇数表示正在写入。写侧靠它让读侧发现「读到一半」。
    seq: AtomicU64,
    identity: AtomicU64,
    expires_at_ms: AtomicU64,
    grace_deadline_ms: AtomicU64,
    state: AtomicU8,
}

impl LeaseSnapshot {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            identity: AtomicU64::new(0),
            expires_at_ms: AtomicU64::new(0),
            grace_deadline_ms: AtomicU64::new(0),
            state: AtomicU8::new(STATE_ABSENT),
        }
    }

    /// 读一份稳定快照；写侧的序号变了就重读。
    ///
    /// 结构性说明：立刻重读不能保证「读到的一定是最新值」（那需要读侧重试到写者退出，
    /// 会把读侧拖成等待），但能保证「读到的四个字段属于同一次写入」。判定只需要自洽。
    fn read(&self) -> Option<Snapshot> {
        for _ in 0..SNAPSHOT_READ_ATTEMPTS {
            let before = self.seq.load(Ordering::Acquire);
            if before & 1 == 1 {
                spin_loop();
                continue;
            }
            let snapshot = Snapshot {
                identity: self.identity.load(Ordering::Relaxed),
                expires_at_ms: self.expires_at_ms.load(Ordering::Relaxed),
                grace_deadline_ms: self.grace_deadline_ms.load(Ordering::Relaxed),
                state: self.state.load(Ordering::Relaxed),
            };
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == before {
                return Some(snapshot);
            }
        }
        None
    }

    /// 发布一份新快照。
    fn write(&self, snapshot: Snapshot) {
        let _guard = WRITER.lock().unwrap_or_else(PoisonError::into_inner);
        let seq = self.seq.load(Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.identity.store(snapshot.identity, Ordering::Relaxed);
        self.expires_at_ms
            .store(snapshot.expires_at_ms, Ordering::Relaxed);
        self.grace_deadline_ms
            .store(snapshot.grace_deadline_ms, Ordering::Relaxed);
        self.state.store(snapshot.state, Ordering::Relaxed);
        fence(Ordering::Release);
        self.seq.store(seq.wrapping_add(2), Ordering::Release);
    }
}

/// 把 `host_id` 与 `generation` 折成一个 64 位身份。
///
/// 热路径每次都要重算，因此不分配内存：`Hash` 直接喂两个 `&str`。
fn identity_of(host: &DaemonHostRecord) -> u64 {
    let mut hasher = DefaultHasher::new();
    host.host_id.as_str().hash(&mut hasher);
    host.generation.hash(&mut hasher);
    hasher.finish()
}

/// 租约有效期内允许写入的最后时刻。
fn grace_deadline(expires_at_ms: u64, lease_duration_ms: u64) -> u64 {
    expires_at_ms.saturating_add(lease_duration_ms / RENEW_GRACE_DENOMINATOR)
}

/// 判定本进程这一代的租约状态。
///
/// 纯内存：一次序号校验读 + 四次字段读 + 一次哈希比对，无锁、无分配、无 IO。
pub(crate) fn decide(host: &DaemonHostRecord, now_ms: u64) -> FenceDecision {
    decide_snapshot(SNAPSHOT.read(), identity_of(host), now_ms)
}

/// 判定的纯函数内核：与全局快照无关，因此可以按边界条件逐条验证。
///
/// `snapshot` 为 `None` 表示读不出自洽快照（长期写入中）；这不是「失效」。
fn decide_snapshot(snapshot: Option<Snapshot>, identity: u64, now_ms: u64) -> FenceDecision {
    let Some(snapshot) = snapshot else {
        return FenceDecision::Unknown;
    };
    if snapshot.identity != identity {
        // 不是本进程领取的这一代（或本进程还没发布过）：不在这里做结论。
        return FenceDecision::Unknown;
    }
    match snapshot.state {
        STATE_RUNNING if now_ms <= snapshot.grace_deadline_ms => FenceDecision::Allow,
        // 越过宽限期：续租线程连续多拍没有成功，必须 fail-closed。
        STATE_RUNNING => FenceDecision::Deny,
        STATE_FENCED => FenceDecision::Deny,
        _ => FenceDecision::Unknown,
    }
}

/// 发布「这一代刚刚领取/续租成功」。
///
/// 宽限**不**在续租成功时归零：续租线程自己也会被整机资源压制（全仓编译、内存回收）
/// 连续两拍拿不到 CPU。那种情况下它既没有成功也没有报错，[`open_renew_grace`] 根本
/// 没有调用点；若把宽限钉死在到期时刻，一次 30 秒的调度饥饿就会在到期瞬间判死整个
/// Supervisor（2026-12-07 16:29:16 现场：租约到期 16:29:16.401，停摆 16:29:16.517）。
/// 因此宽限从发布起就常驻 TTL/2，续租成功只负责刷新起点；终态仍由 [`publish_fenced`]
/// 与越过宽限期给出。
pub(crate) fn publish_running(host: &DaemonHostRecord, expires_at_ms: u64, lease_duration_ms: u64) {
    SNAPSHOT.write(running_snapshot(
        identity_of(host),
        expires_at_ms,
        lease_duration_ms,
    ));
}

/// 构造「运行中且带常驻宽限」的快照。
///
/// 纯函数：全局快照在同一测试进程里被并行用例共享，只有把发布逻辑抽出来才能按边界
/// 逐条验证，而不会读到别的用例写进去的身份。
fn running_snapshot(identity: u64, expires_at_ms: u64, lease_duration_ms: u64) -> Snapshot {
    Snapshot {
        identity,
        expires_at_ms,
        grace_deadline_ms: grace_deadline(expires_at_ms, lease_duration_ms),
        state: STATE_RUNNING,
    }
}

/// 发布「这一代已进入非运行态」（升级排空等）。
///
/// 判定回落到控制面库的既有判据，与改造前的行为逐字一致。
pub(crate) fn publish_not_running(host: &DaemonHostRecord, expires_at_ms: u64) {
    SNAPSHOT.write(Snapshot {
        identity: identity_of(host),
        expires_at_ms,
        grace_deadline_ms: expires_at_ms,
        state: STATE_NOT_RUNNING,
    });
}

/// 发布「这一代已确证失效」：终态，此后所有写入立刻 fail-closed。
pub(crate) fn publish_fenced(host: &DaemonHostRecord) {
    SNAPSHOT.write(Snapshot {
        identity: identity_of(host),
        expires_at_ms: 0,
        grace_deadline_ms: 0,
        state: STATE_FENCED,
    });
}

/// 续租遇到可重试的存储错误时，把宽限期放宽到 `到期时刻 + TTL/2`。
///
/// 调用方只在**续租重试中**调用它（见 `renew_host`）：它表达的是「续租线程还活着，
/// 只是这一拍照写不进去」。上限由 `到期时刻 + TTL/2` 钉死，重复调用不会叠加放宽。
///
/// 宽限自 2026-12-07 起已在 [`publish_running`] 常驻，这里是幂等兜底：续租失败至少
/// 说明线程确实在跑，理应保住这次窗口。
pub(crate) fn open_renew_grace(host: &DaemonHostRecord, lease_duration_ms: u64) {
    let Some(snapshot) = SNAPSHOT.read() else {
        return;
    };
    if snapshot.identity != identity_of(host) || snapshot.state != STATE_RUNNING {
        return;
    }
    let deadline = grace_deadline(snapshot.expires_at_ms, lease_duration_ms);
    if deadline <= snapshot.grace_deadline_ms {
        return;
    }
    SNAPSHOT.write(Snapshot {
        grace_deadline_ms: deadline,
        ..snapshot
    });
}

#[cfg(test)]
mod fence_decision_tests {
    use super::*;

    /// 测试只驱动纯函数内核：全局快照在同一个测试进程里被并行用例共享，
    /// 任何「先发布再判定」的断言都会被别的用例插进来改写，那是假失败而不是真缺陷。
    const IDENTITY: u64 = 0x5EED;
    const LEASE_DURATION_MS: u64 = 30_000;

    fn running(expires_at_ms: u64, grace_deadline_ms: u64) -> Snapshot {
        Snapshot {
            identity: IDENTITY,
            expires_at_ms,
            grace_deadline_ms,
            state: STATE_RUNNING,
        }
    }

    #[test]
    fn unreadable_snapshot_never_decides() {
        assert_eq!(
            decide_snapshot(None, IDENTITY, 10),
            FenceDecision::Unknown,
            "读不出自洽快照不是失效，必须交回旧判据"
        );
    }

    /// 别的代际（例如换代之后的老 generation）必须交回旧判据，不能在这里放行。
    #[test]
    fn a_foreign_generation_is_not_the_decision_of_this_snapshot() {
        assert_eq!(
            decide_snapshot(Some(running(1_000, 1_000)), IDENTITY ^ 1, 10),
            FenceDecision::Unknown
        );
    }

    #[test]
    fn a_live_lease_allows_writes_without_touching_any_database() {
        assert_eq!(
            decide_snapshot(Some(running(1_000, 1_000)), IDENTITY, 1_000),
            FenceDecision::Allow
        );
    }

    /// 手工构造的快照把宽限设成到期时刻，用来验证内核「越过宽限即 Deny」的语义；
    /// 正常发布的快照带常驻宽限，见 `a_published_running_snapshot_keeps_half_the_ttl_as_grace`。
    #[test]
    fn an_expired_snapshot_without_grace_denies_immediately() {
        assert_eq!(
            decide_snapshot(Some(running(1_000, 1_000)), IDENTITY, 1_001),
            FenceDecision::Deny
        );
    }

    /// 续租重试期间只放宽到「到期时刻 + TTL/2」，越过之后仍然 fail-closed。
    #[test]
    fn the_renew_retry_grace_is_bounded_to_half_the_ttl() {
        let grace = grace_deadline(1_000, LEASE_DURATION_MS);
        assert_eq!(grace, 1_000 + LEASE_DURATION_MS / 2);
        assert_eq!(
            decide_snapshot(Some(running(1_000, grace)), IDENTITY, grace),
            FenceDecision::Allow,
            "宽限期内允许存量工作收口"
        );
        assert_eq!(
            decide_snapshot(Some(running(1_000, grace)), IDENTITY, grace + 1),
            FenceDecision::Deny,
            "宽限期只延长存量收口，不构成永久延期"
        );
    }

    /// 已确证代际失效是终态：就算时间还在到期之前也一律拒绝。
    #[test]
    fn a_fenced_snapshot_denies_even_before_expiry() {
        let fenced = Snapshot {
            state: STATE_FENCED,
            ..running(9_999, 9_999)
        };
        assert_eq!(
            decide_snapshot(Some(fenced), IDENTITY, 1),
            FenceDecision::Deny
        );
    }

    /// 非运行态（升级排空）一律交回旧判据，保持改造前的语义。
    #[test]
    fn non_running_states_fall_back_to_the_legacy_predicate() {
        let not_running = Snapshot {
            state: STATE_NOT_RUNNING,
            ..running(9_999, 9_999)
        };
        assert_eq!(
            decide_snapshot(Some(not_running), IDENTITY, 1),
            FenceDecision::Unknown
        );
    }

    /// 续租成功只刷新起点，不把宽限归零：续租线程即使被整机压制到期，也要留够 TTL/2
    /// 让它在下一次调度里恢复，而不是到期立刻判死（2026-12-07 两次停摆的成因）。
    #[test]
    fn a_published_running_snapshot_keeps_half_the_ttl_as_grace() {
        let snapshot = running_snapshot(IDENTITY, 1_000, LEASE_DURATION_MS);
        let grace = 1_000 + LEASE_DURATION_MS / 2;

        assert_eq!(snapshot.grace_deadline_ms, grace);
        assert_eq!(
            decide_snapshot(Some(snapshot), IDENTITY, 1_001),
            FenceDecision::Allow,
            "到期之后仍在常驻宽限内，必须放行存量工作"
        );
        assert_eq!(
            decide_snapshot(Some(snapshot), IDENTITY, grace),
            FenceDecision::Allow
        );
        assert_eq!(
            decide_snapshot(Some(snapshot), IDENTITY, grace + 1),
            FenceDecision::Deny,
            "常驻宽限不是永久延期"
        );
    }
}
