//! 独立租约库：Daemon 进程存活证明的真值。
//!
//! 为什么单独一个库：`control.sqlite3` 是全局单写者，事件序号分配、投影、Host 续租、
//! 各类 tick 与 Interaction 存储共用同一把写锁。一次存储抖动（`database is locked`）
//! 期间续租写不进去，而业务 tick 的 fence 判定又把「租约行没被刷新」读成「代际已失效」，
//! 于是整个 Supervisor 停摆（2026-12-02 两次，机制链见 [`super::lease_watch`] 文档）。
//!
//! 把租约搬出来之后，两者的故障域彻底分开：
//! - 租约库只有一个写者（续租线程，每 10 秒一次）加零星读者，永远不与逐帧写入争锁；
//! - 业务库再抖，续租照常成功，[`super::lease_watch`] 里的内存投影保持新鲜，
//!   事件写路径上的 fence 判定是纯内存的，不会因为业务库忙而判死进程。
//!
//! 连接口径：本模块**不持有常驻连接、不做进程级缓存**，每次操作现开现关。理由有三：
//! 1. 调用频率极低（续租 6 次/分钟，领取一次），一次打开几万纳秒完全不影响任何时限；
//! 2. 不引入新的进程级全局表，因此不存在「缓存没有上界」或「缓存与磁盘不一致」的问题；
//! 3. 租约库不能被业务库的 `busy_timeout` 与连接池配置牵连，独立连接才能各管各的等待上限。
//!
//! 路径口径：库文件固定放在运行态库同目录（`<运行态根>/data/lease.sqlite3`），由调用方
//! 传入控制面库所在目录解析，不在这里猜测 `AXON_RUNTIME_ROOT`，也不硬编码任何绝对路径。

use crate::domain::runtime::DaemonHostRecord;
use crate::ports::RuntimeStoreError;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 租约库文件名，与控制面库同目录。
pub const LEASE_DATABASE_FILE_NAME: &str = "lease.sqlite3";

/// 租约库 schema 版本。
///
/// 与业务库版本各自独立：租约库只有一个进程级小表，任何结构调整都必须递增这里，
/// 版本对不上直接拒绝打开，不做补列与回填。
const LEASE_SCHEMA_VERSION: i64 = 1;

/// 租约库连接的写锁等待上限。
///
/// 依据：这个库只有一个写者，锁冲突只可能来自另一个进程的领取动作（升级换代的瞬间）。
/// 打到 2 秒那种业务库级别的预算在这里没有意义，反而会让续租线程白白挂住；500 毫秒
/// 足够覆盖一次领取事务，超时按可重试错误交回给续租重试循环。
const LEASE_BUSY_TIMEOUT: Duration = Duration::from_millis(500);

/// 迁移完成标记在 `lease_meta` 里的键名。
const LEGACY_MIGRATION_KEY: &str = "daemon_instances_migrated";

/// `host_lease.state` 的「运行中」取值，与控制面库 `daemon_instances` 同口径。
pub(super) const HOST_STATE_RUNNING: &str = "running";
/// `host_lease.state` 的「已请求升级」取值。
///
/// 排空中的 Host 仍然持有租约、必须能继续续租，否则一次正常升级会在排空窗口里被
/// 自己判死。取值与控制面库 `daemon_instances.state` 保持一致。
pub(super) const HOST_STATE_UPGRADE_REQUESTED: &str = "upgrade_requested";
/// `host_lease.state` 的「已停止」取值。
const HOST_STATE_STOPPED: &str = "stopped";
/// `host_lease.state` 的「升级交接就绪」取值。
pub(super) const HOST_STATE_HANDOFF_READY: &str = "handoff_ready";

/// 租约库表结构。
///
/// `host_lease` 以 `host_id` 为主键（与 `daemon_instances` 对齐）：同一台守护进程换代时
/// 覆盖同一行，`generation` 与 `lease_expires_at_ms` 一起前进，老代际的续租必然落空。
const LEASE_DDL: &str = "
    CREATE TABLE IF NOT EXISTS host_lease (
        host_id TEXT PRIMARY KEY NOT NULL,
        generation TEXT NOT NULL,
        pid INTEGER NOT NULL,
        process_start_id TEXT,
        state TEXT NOT NULL,
        lease_expires_at_ms INTEGER NOT NULL,
        created_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS host_lease_active
        ON host_lease(state, lease_expires_at_ms);
    CREATE TABLE IF NOT EXISTS lease_meta (
        key TEXT PRIMARY KEY NOT NULL,
        value TEXT NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );
";

/// 一次续租的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RenewOutcome {
    /// 续租成功，行仍属于本代际。
    Renewed,
    /// 行不属于本代际、已被停止、或已经过期：不可重试的终态。
    Rejected,
}

/// 从控制面库路径解析租约库路径：同目录、固定文件名。
#[must_use]
pub fn lease_database_path(control_database_path: &Path) -> PathBuf {
    control_database_path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
        .join(LEASE_DATABASE_FILE_NAME)
}

/// 租约库里的一行活跃租约（只读快照）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveHostLease {
    /// Host 标识。
    pub host_id: String,
    /// 代际标识。
    pub generation: String,
    /// 绝对到期时刻（Unix 毫秒）。
    pub lease_expires_at_ms: u64,
}

/// 只读取当前活跃租约；库文件不存在时返回 `None`，**不会顺手建库**。
///
/// 供只读路由（`/api/v1/system/status`）使用：它要的是「此刻谁持有租约」这一条事实，
/// 不需要也不应该为了回答而创建任何文件。
pub fn read_active_host_lease(
    control_database_path: &Path,
) -> Result<Option<ActiveHostLease>, RuntimeStoreError> {
    let path = lease_database_path(control_database_path);
    if !path.is_file() {
        return Ok(None);
    }
    let connection = Connection::open(path).map_err(storage)?;
    connection
        .busy_timeout(LEASE_BUSY_TIMEOUT)
        .map_err(storage)?;
    connection
        .query_row(
            "SELECT host_id,generation,lease_expires_at_ms FROM host_lease \
             WHERE state=?1 ORDER BY lease_expires_at_ms DESC LIMIT 1",
            params![HOST_STATE_RUNNING],
            |row| {
                Ok(ActiveHostLease {
                    host_id: row.get(0)?,
                    generation: row.get(1)?,
                    lease_expires_at_ms: row.get::<_, i64>(2)?.max(0).unsigned_abs(),
                })
            },
        )
        .optional()
        .map_err(storage)
}

/// 租约库句柄。
///
/// 只持有路径：连接现开现关（理由见模块文档），因此克隆与传递都不带任何资源。
#[derive(Debug, Clone)]
pub(super) struct LeaseStore {
    path: PathBuf,
}

impl LeaseStore {
    /// 指向控制面库同目录下的租约库。
    pub(super) fn beside(control_database_path: &Path) -> Self {
        Self {
            path: lease_database_path(control_database_path),
        }
    }

    /// 确保库与表处于当前版本；新建库时顺带打开 WAL。
    pub(super) fn ensure_schema(&self) -> Result<(), RuntimeStoreError> {
        let connection = self.connection()?;
        Self::ensure_schema_on(&connection)
    }

    /// 在既有连接上确认 schema；每次操作都过一遍，库文件被外部删掉时能自愈。
    ///
    /// 成本是一次 `PRAGMA user_version`（库头的一次内存读），相对一次磁盘写可忽略。
    fn ensure_schema_on(connection: &Connection) -> Result<(), RuntimeStoreError> {
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(storage)?;
        if version == LEASE_SCHEMA_VERSION {
            return Ok(());
        }
        if version != 0 {
            axon_logger::error(&format!(
                "租约库 schema 版本不匹配: expected={LEASE_SCHEMA_VERSION}, found={version}"
            ));
            return Err(RuntimeStoreError::DataIncompatible {
                expected: LEASE_SCHEMA_VERSION,
                found: version,
            });
        }
        // WAL 是库级持久属性，只在建库路径切换一次；租约库体量极小，不参与业务库的
        // 自动回写开关（`wal_autocheckpoint` 保持 SQLite 默认的 1000 页兜底即可）。
        let _mode: String = connection
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(storage)?;
        connection.execute_batch(LEASE_DDL).map_err(storage)?;
        connection
            .execute_batch(&format!("PRAGMA user_version = {LEASE_SCHEMA_VERSION}"))
            .map_err(storage)?;
        Ok(())
    }

    /// 领取：把自己写成唯一活跃租约，并把已经失效的活跃行停掉。
    ///
    /// 两道防线保证「同一时刻只有一个所有者」：
    /// 1. 先查有没有**别人**的行仍在有效期内，有就拒绝领取，单写者由此排他。这条判据放在
    ///    租约库里才真正可靠，控制面库的镜像可能因业务库抖动而落后。
    /// 2. 再把自己以外、已经不在有效期内的 `running` 行改成 `stopped`：换代瞬间老代际手上
    ///    可能还留着一行 `running`，改掉之后它下一次续租必然落空并立刻 fail-closed。
    pub(super) fn claim(
        &self,
        host: &DaemonHostRecord,
        now_ms: u64,
    ) -> Result<(), RuntimeStoreError> {
        let mut connection = self.connection()?;
        Self::ensure_schema_on(&connection)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let active: Option<String> = transaction
            .query_row(
                "SELECT host_id FROM host_lease WHERE state=?1 AND lease_expires_at_ms > ?2 \
                   AND host_id<>?3 LIMIT 1",
                params![
                    HOST_STATE_RUNNING,
                    i64_value(now_ms)?,
                    host.host_id.as_str()
                ],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage)?;
        if active.is_some() {
            return Err(RuntimeStoreError::Conflict(
                "已有 Daemon Host 持有 lease".to_owned(),
            ));
        }
        transaction
            .execute(
                "UPDATE host_lease SET state=?1,updated_at_ms=?2 \
                 WHERE state=?3 AND host_id<>?4 AND lease_expires_at_ms <= ?2",
                params![
                    HOST_STATE_STOPPED,
                    i64_value(now_ms)?,
                    HOST_STATE_RUNNING,
                    host.host_id.as_str()
                ],
            )
            .map_err(storage)?;
        transaction
            .execute(
                "INSERT INTO host_lease(host_id,generation,pid,process_start_id,state,\
                     lease_expires_at_ms,created_at_ms,updated_at_ms) \
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?7) \
                 ON CONFLICT(host_id) DO UPDATE SET generation=excluded.generation,\
                     pid=excluded.pid,process_start_id=excluded.process_start_id,\
                     state=excluded.state,lease_expires_at_ms=excluded.lease_expires_at_ms,\
                     updated_at_ms=excluded.updated_at_ms",
                params![
                    host.host_id.as_str(),
                    host.generation,
                    i64::from(host.pid),
                    host.process_start_id.as_deref(),
                    HOST_STATE_RUNNING,
                    i64_value(host.lease_expires_at_ms)?,
                    i64_value(now_ms)?,
                ],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)
    }

    /// 续租：同一代际的行会被推进；行仍属本代际时，过期也允许重新领取。
    ///
    /// `upgrade_requested` 必须放行：排空中的 Host 仍在跑存量工作，租约断了就没人能收口。
    ///
    /// 过期要分两种，必须区别对待（2026-12-07 现场：租约到期 16:29:16.401，停摆
    /// 16:29:16.517）：
    /// - 行还在、`generation` 也没变：这是**本代际只是晚了一拍**（续租线程被整机资源
    ///   压制，或它在过期之后才被调度）。重新领取即可自愈，不能升级成终态。
    /// - 行不存在或 `generation` 已被覆盖：真的被另一个 Host 接管，`Rejected` 是唯一终态。
    ///
    /// 第二跳因此只按 `host_id + generation` 定位，不再要求未过期；被接管的老代际
    /// `generation` 不匹配，或者已被 `claim` 改成 `stopped`，仍然拿不到 `Renewed`。
    pub(super) fn renew(
        &self,
        host: &DaemonHostRecord,
        expires_at_ms: u64,
        now_ms: u64,
    ) -> Result<RenewOutcome, RuntimeStoreError> {
        let connection = self.connection()?;
        Self::ensure_schema_on(&connection)?;
        let advanced = connection
            .execute(
                "UPDATE host_lease SET lease_expires_at_ms=?1,updated_at_ms=?2 \
                 WHERE host_id=?3 AND generation=?4 AND state IN (?5,?6) \
                   AND lease_expires_at_ms > ?2",
                params![
                    i64_value(expires_at_ms)?,
                    i64_value(now_ms)?,
                    host.host_id.as_str(),
                    host.generation,
                    HOST_STATE_RUNNING,
                    HOST_STATE_UPGRADE_REQUESTED,
                ],
            )
            .map_err(storage)?;
        if advanced > 0 {
            return Ok(RenewOutcome::Renewed);
        }
        // 只放过「本代际 + 仍活跃」的过期行：被接管的一代 generation 已变或 state 已改。
        let revived = connection
            .execute(
                "UPDATE host_lease SET lease_expires_at_ms=?1,updated_at_ms=?2 \
                 WHERE host_id=?3 AND generation=?4 AND state IN (?5,?6)",
                params![
                    i64_value(expires_at_ms)?,
                    i64_value(now_ms)?,
                    host.host_id.as_str(),
                    host.generation,
                    HOST_STATE_RUNNING,
                    HOST_STATE_UPGRADE_REQUESTED,
                ],
            )
            .map_err(storage)?;
        Ok(if revived == 0 {
            RenewOutcome::Rejected
        } else {
            RenewOutcome::Renewed
        })
    }

    /// 把某一代际的状态改成指定取值（升级排空、停机收尾）。
    pub(super) fn mark_state(
        &self,
        host: &DaemonHostRecord,
        state: &str,
        now_ms: u64,
    ) -> Result<(), RuntimeStoreError> {
        let connection = self.connection()?;
        Self::ensure_schema_on(&connection)?;
        connection
            .execute(
                "UPDATE host_lease SET state=?1,updated_at_ms=?2 \
                 WHERE host_id=?3 AND generation=?4",
                params![
                    state,
                    i64_value(now_ms)?,
                    host.host_id.as_str(),
                    host.generation
                ],
            )
            .map_err(storage)?;
        Ok(())
    }

    /// 把指定 Host 的活跃行停掉（回收已退出进程的租约）。
    ///
    /// 不按代际过滤：回收的结论是「这台 Host 已经不在了」，它名下的任何代际都不该继续
    /// 对外报活跃，否则只读路由会把一个已经死掉的进程当成当前所有者。
    pub(super) fn stop_host(&self, host_id: &str, now_ms: u64) -> Result<(), RuntimeStoreError> {
        let connection = self.connection()?;
        Self::ensure_schema_on(&connection)?;
        connection
            .execute(
                "UPDATE host_lease SET state=?1,updated_at_ms=?2 WHERE host_id=?3",
                params![HOST_STATE_STOPPED, i64_value(now_ms)?, host_id],
            )
            .map_err(storage)?;
        Ok(())
    }

    /// 现网迁移是否已经完成。
    pub(super) fn legacy_migration_done(&self) -> Result<bool, RuntimeStoreError> {
        let connection = self.connection()?;
        Self::ensure_schema_on(&connection)?;
        let found = connection
            .query_row(
                "SELECT 1 FROM lease_meta WHERE key=?1",
                params![LEGACY_MIGRATION_KEY],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(storage)?;
        Ok(found.is_some())
    }

    /// 把现网 `daemon_instances` 的历史行一次性搬进租约库，并写下完成标记。
    ///
    /// 幂等：逐行 `ON CONFLICT DO NOTHING`，标记与写入在同一个事务里，崩溃后重入只会
    /// 重放一遍。标记存在之后调用方直接跳过，不再碰控制面库，因此**不会进入启动热路径**。
    pub(super) fn migrate_legacy_rows(
        &self,
        rows: &[LegacyHostRow],
        now_ms: u64,
    ) -> Result<usize, RuntimeStoreError> {
        let mut connection = self.connection()?;
        Self::ensure_schema_on(&connection)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let mut inserted = 0_usize;
        for row in rows {
            inserted = inserted.saturating_add(
                transaction
                    .execute(
                        "INSERT INTO host_lease(host_id,generation,pid,process_start_id,state,\
                             lease_expires_at_ms,created_at_ms,updated_at_ms) \
                         VALUES(?1,?2,?3,?4,?5,?6,?7,?7) ON CONFLICT(host_id) DO NOTHING",
                        params![
                            row.host_id,
                            row.generation,
                            i64::from(row.pid),
                            row.process_start_id.as_deref(),
                            row.state,
                            i64_value(row.lease_expires_at_ms)?,
                            i64_value(now_ms)?,
                        ],
                    )
                    .map_err(storage)?,
            );
        }
        transaction
            .execute(
                "INSERT INTO lease_meta(key,value,updated_at_ms) VALUES(?1,?2,?3) \
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at_ms=excluded.updated_at_ms",
                params![LEGACY_MIGRATION_KEY, inserted.to_string(), i64_value(now_ms)?],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        Ok(inserted)
    }

    /// 现开现关一条租约库连接。
    fn connection(&self) -> Result<Connection, RuntimeStoreError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
        }
        let connection = Connection::open(&self.path).map_err(storage)?;
        connection
            .busy_timeout(LEASE_BUSY_TIMEOUT)
            .map_err(storage)?;
        // WAL 下 `NORMAL` 与业务库同档位：租约是「最近一次续租时刻」这类可重建事实，
        // 断电丢最后一拍只会让下一次领取更快发生，不会损坏任何状态。
        connection
            .execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")
            .map_err(storage)?;
        Ok(connection)
    }
}

/// 从控制面库读出的一行历史 Host 记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LegacyHostRow {
    /// Host 标识。
    pub host_id: String,
    /// 代际标识。
    pub generation: String,
    /// 进程号。
    pub pid: u32,
    /// 进程启动标识。
    pub process_start_id: Option<String>,
    /// 状态。
    pub state: String,
    /// 绝对到期时刻。
    pub lease_expires_at_ms: u64,
}

fn storage(error: rusqlite::Error) -> RuntimeStoreError {
    RuntimeStoreError::Storage(error.to_string())
}

fn i64_value(value: u64) -> Result<i64, RuntimeStoreError> {
    i64::try_from(value)
        .map_err(|_| RuntimeStoreError::Storage("数值超出 SQLite INTEGER 范围".to_owned()))
}

#[cfg(test)]
mod lease_store_tests {
    use super::*;

    fn lease_host(host_id: &str, generation: &str) -> DaemonHostRecord {
        DaemonHostRecord {
            host_id: axon_domain::RuntimeHostId::new(host_id).expect("合法 Host 标识"),
            generation: generation.to_owned(),
            pid: 1,
            process_start_id: None,
            state: HOST_STATE_RUNNING.to_owned(),
            lease_expires_at_ms: 1_000,
        }
    }

    fn store() -> LeaseStore {
        let directory = axon_test_support::test_temp_dir();
        LeaseStore::beside(&directory.path().join("control.sqlite3"))
    }

    /// 只有还活着的那一代能续租。老代际必须拿到 `Rejected`，它是不可重试的终态信号，
    /// 也是「真的被另一个 Host 接管了 generation」的唯一来源。
    #[test]
    fn only_the_living_generation_can_renew() {
        let store = store();
        let host = lease_host("host-a", "gen-1");
        store.claim(&host, 0).expect("领取");

        assert_eq!(
            store.renew(&host, 1_000, 10).expect("续租"),
            RenewOutcome::Renewed
        );
        let stale = DaemonHostRecord {
            generation: "gen-0".to_owned(),
            ..host
        };
        assert_eq!(
            store.renew(&stale, 1_000, 10).expect("续租"),
            RenewOutcome::Rejected
        );
    }

    /// 租约有效期内不允许第二个 Host 领取：这是「不会有两个 Host 同时认为自己是 owner」
    /// 的第一道防线，判据放在租约库里才真正排他（控制面库的镜像可能落后）。
    #[test]
    fn a_live_owner_blocks_a_second_claim() {
        let store = store();
        store
            .claim(&lease_host("host-a", "gen-1"), 0)
            .expect("上一次领取");

        let conflict = store.claim(&lease_host("host-b", "gen-1"), 10);
        assert!(
            matches!(conflict, Err(RuntimeStoreError::Conflict(_))),
            "有效期内的租约不得被第二个 Host 抢占: {conflict:?}"
        );
    }

    /// 有效期过后新 Host 可以接手，且老代际那一行被停掉，它的续租必然落空。
    #[test]
    fn taking_over_stops_the_expired_previous_owner() {
        let store = store();
        let previous = lease_host("host-a", "gen-1");
        store.claim(&previous, 0).expect("上一次领取");
        let successor = DaemonHostRecord {
            lease_expires_at_ms: 9_000,
            ..lease_host("host-b", "gen-1")
        };
        store.claim(&successor, 5_000).expect("过期之后可以接手");

        assert_eq!(
            store.renew(&previous, 9_000, 5_000).expect("续租"),
            RenewOutcome::Rejected,
            "被接管的一代不得继续续租"
        );
        assert_eq!(
            store.renew(&successor, 14_000, 5_000).expect("续租"),
            RenewOutcome::Renewed
        );
    }

    /// 过期行只对**同代际**复活：同样的过期状态，被接管的一代必须仍然是 `Rejected`。
    ///
    /// 「晚了一拍」与「被接管」在旧实现里被合并成同一个终态，导致一次调度饥饿就能让
    /// 整机自我退出（2026-12-07 现场）。
    #[test]
    fn an_expired_row_revives_only_for_the_same_generation() {
        let store = store();
        let host = lease_host("host-a", "gen-1");
        store.claim(&host, 0).expect("领取");

        assert_eq!(
            store.renew(&host, 2_000, 1_000).expect("刚好到期"),
            RenewOutcome::Renewed,
            "本代际只是晚了一拍，必须自愈而不是终态"
        );
        assert_eq!(
            store.renew(&host, 2_000, 999).expect("到期前一毫秒"),
            RenewOutcome::Renewed
        );

        let stale = DaemonHostRecord {
            generation: "gen-0".to_owned(),
            ..host
        };
        assert_eq!(
            store.renew(&stale, 3_000, 2_500).expect("被换代的代际"),
            RenewOutcome::Rejected,
            "被接管的一代不得靠过期复活"
        );
    }

    /// 迁移只做一次：标记写下之后重放不再插入任何行，第二次启动因此零成本跳过。
    #[test]
    fn the_legacy_migration_runs_once_and_stays_idempotent() {
        let store = store();
        let rows = vec![LegacyHostRow {
            host_id: "host-legacy".to_owned(),
            generation: "gen-legacy".to_owned(),
            pid: 7,
            process_start_id: None,
            state: HOST_STATE_RUNNING.to_owned(),
            lease_expires_at_ms: 999,
        }];

        assert!(!store.legacy_migration_done().expect("首次没有标记"));
        assert_eq!(store.migrate_legacy_rows(&rows, 7).expect("首次迁移"), 1);
        assert!(store.legacy_migration_done().expect("标记已写下"));
        assert_eq!(
            store.migrate_legacy_rows(&rows, 8).expect("重放迁移"),
            0,
            "已完成之后不得再次插入"
        );
    }

    /// 迁移过来的活跃行必须能被只读路由读到：换代瞬间不能出现「谁都不持有租约」的空档。
    #[test]
    fn the_migrated_running_row_is_visible_to_readers() {
        let directory = axon_test_support::test_temp_dir();
        let control = directory.path().join("control.sqlite3");
        let store = LeaseStore::beside(&control);
        store
            .migrate_legacy_rows(
                &[LegacyHostRow {
                    host_id: "host-legacy".to_owned(),
                    generation: "gen-legacy".to_owned(),
                    pid: 7,
                    process_start_id: None,
                    state: HOST_STATE_RUNNING.to_owned(),
                    lease_expires_at_ms: 1_234,
                }],
                7,
            )
            .expect("迁移");

        let active = read_active_host_lease(&control)
            .expect("读取")
            .expect("有活跃行");
        assert_eq!(active.host_id, "host-legacy");
        assert_eq!(active.generation, "gen-legacy");
        assert_eq!(active.lease_expires_at_ms, 1_234);
        // 租约库路径只取控制面库所在目录，因此「不存在」要换一个干净目录来验证。
        let empty = axon_test_support::test_temp_dir();
        assert!(
            read_active_host_lease(&empty.path().join("control.sqlite3"))
                .expect("读不到不报错")
                .is_none(),
            "库文件不存在时不得顺手建库"
        );
        assert!(
            !lease_database_path(&empty.path().join("control.sqlite3")).exists(),
            "只读路由不得创建租约库文件"
        );
    }
}
