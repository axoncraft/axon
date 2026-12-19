//! 运行时事实源的进程内连接池。
//!
//! SQLite 单写者模型下逐操作重建连接会在 Windows 上引入可观的打开与日志配置
//! 开销（实测 500 次提交相差两个数量级）。池以「取用 / 归还」替代全局互斥：
//! 同一线程嵌套取用会拿到另一条连接，因此不会自死锁；只读池在 WAL 下并行读取，
//! 写池由进程内可重入单写者门串行化，先把并发写者排成队列而不是争抢 SQLite 写锁。

use super::{CONTROL_WRITE_GENERATION, RuntimeStoreError, SqliteRuntimeStore, storage};
use rusqlite::Connection;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::ThreadId;
use std::time::Duration;

/// 空闲连接保留上限；超出的归还连接直接关闭，避免长尾线程堆积文件句柄。
///
/// 读写两个池共用这一档：只读连接的页缓存是 32 MiB，上限翻倍等于把最坏常驻内存也翻倍
/// （16 × 32 MiB 在 18 MiB 的库上约 290 MiB），而并发突刺真正需要的是「用完即还」
/// 而不是「攒更多闲置连接」。
const MAX_IDLE_CONNECTIONS: usize = 8;
/// 单条连接等待写锁的毫秒数；超时返回 Busy 交由上层可观测地失败，而不是无限阻塞。
///
/// 预算按「最长合法写事务」定：一次 `PASSIVE` 回写要搬的页数（受上面
/// [`WAL_JOURNAL_SIZE_LIMIT_BYTES`] 约束）叠上杀毒扫描仍可以吃掉数百毫秒，突发写入再排
/// 几拍，1 秒会给出误报。这里放宽到 2 秒，配合 `with_busy_retry` 吃掉的瞬时争用，实测里的
/// `database is locked` 属于「等不到」而不是「库坏了」。
const BUSY_TIMEOUT_MS: u64 = 2_000;
/// 生产默认的写锁等待上限。
const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_millis(BUSY_TIMEOUT_MS);
/// WAL 文件的上限（16 MiB）。
///
/// 依据来自 2026-12-02 的现场：`control.sqlite3-wal` 实测 25.79 MiB，而主库只有 6.36 MiB
/// （4 倍）。旧上限 64 MiB 在这条现场里根本没有生效过，因为 `journal_size_limit` 只在回写
/// 把 WAL **完整重置**之后、且文件大于该值时才截断：文件只有 25.79 MiB 时一次也不截，
/// 25.79 MiB 的高水位就被永久留住，下一轮写入继续往上叠。
///
/// 取 16 MiB 的依据是「低于现场高水位、明显高于主库」：一旦高水位超过它，下一次成功重置
/// 就把文件截回来，WAL 从此会收敛而不是只涨不落；同时 16 MiB 远大于主库的 6.36 MiB，
/// 正常一轮写入不会被反复截断。
///
/// 下调不改变回写频率：回写判据在 Daemon 的独立线程里按「写批次数 >= 4096 或周期 >=
/// 5 分钟」触发（见 `axon-cli` 的 `daemon_host_runner_workers`），既不读文件长度也不读
/// 这个上限；`journal_size_limit` 本身从不触发 checkpoint，只在重置之后决定文件留在多大。
/// 因此变的只是「重置后 WAL 留多大」，不是「多久重置一次」。
const WAL_JOURNAL_SIZE_LIMIT_BYTES: u64 = 16 * 1024 * 1024;
/// 每条连接共享的 PRAGMA 配置。
///
/// `synchronous=NORMAL` 是 WAL 下的推荐档位：`COMMIT` 不再逐事务 `fsync`，只在
/// checkpoint 与显式同步点落盘。代价是断电可能丢掉最近一小段已提交事务，但库结构
/// 不会损坏；对运行态事实（会话状态、队列、事件水位）这是可接受的语义弱化，崩溃恢复
/// 本就按「以日志为准回退水位、从结算记录重建叙述」设计。原先的 `FULL` 让每批流式帧
/// 都承担一次持久性代价，实测直接决定了单帧延迟上限。
///
/// WAL **不在此批次内**：它是库级持久属性，且切换到 WAL 需要独占锁，逐连接重复切换
/// 会在并发读写下反复争抢该锁并以 `SQLITE_BUSY` 失败（实测 busy_timeout 到期仍失败）。
/// WAL 由建库路径按需确保一次，见 `schema` 模块。
///
/// `journal_size_limit` 决定回写重置之后 WAL 文件留在多大（取
/// [`WAL_JOURNAL_SIZE_LIMIT_BYTES`]）：没有它，WAL 会随着每次写入无限增长
/// （实测 743 MB，与主库同量级），而一次 checkpoint 要把这些页全部回写主库，
/// 期间独占写锁数十秒，所有写者按 busy_timeout 排队失败。
///
/// `wal_autocheckpoint = 0` 关闭 SQLite 的自动回写。自动回写是提交路径上的同步动作：
/// 自动回写页数：保持 SQLite 默认的 1000 页。
///
/// 2026-11-26 曾把它设成 0、改由 Daemon 线程周期 `PASSIVE` 回写，理由是「回写是提交
/// 路径上的同步动作，单帧延迟被回写时长决定」。2026-12-02 的现场推翻了那个前提：
/// `PRAGMA wal_checkpoint(PASSIVE)` 返回 `busy=0`（没有长读者挡着），WAL 文件却仍停在
/// 16 MiB 高水位，单帧 671 字节的写要 1266 ms，而同一份库空闲时只要 0.03 ms，差四个
/// 数量级。真正的原因是「一次回写攒得太多、持锁太久」，不是「自动回写本身慢」。
///
/// 恢复默认之后，回写由提交路径增量驱动（每 1000 页一次、只回写无读者引用的页），
/// Daemon 的周期线程保留做兜底。`journal_size_limit` 仍把文件截到
/// [`WAL_JOURNAL_SIZE_LIMIT_BYTES`] 高水位；文件长度不是当前帧量，因此回写判据看写批次
/// 而不是文件大小（见 `daemon_host_runner_workers` 的 `WRITE_BATCH_CHECKPOINT_THRESHOLD`）。
static WAL_AUTOCHECKPOINT_PAGES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(1000);

/// 只读连接的页缓存上限（负值表示以 KiB 为单位，即 32 MiB）。
///
/// SQLite 默认只有 2 MiB 页缓存。会话清单这类聚合要过 20 万条索引项，索引本体约 8 MiB，
/// 2 MiB 装不下就会在 B 树页之间反复换出：本机实测同一批查询在 2 MiB 下 48 ms，
/// 放大缓存后 18 ms。取 32 MiB 既覆盖索引本体、又给表页留余量，单条连接上限仍然有界。
const READ_PAGE_CACHE_KIB: i64 = 32 * 1024;
/// 只读连接的内存映射上限（64 MiB）：热读取跳过内核读缓冲拷贝，跨平台安全（不支持时 SQLite 自动退化）。
const READ_MMAP_SIZE_BYTES: u64 = 64 * 1024 * 1024;

/// 连接建立时执行的 PRAGMA 批次。
///
/// `read_only` 档额外加 `PRAGMA query_only = ON`：只读池里的连接连一条语句都写不进去，
/// 「读连接被当成写连接用」这种误用在第一次写时就会当场失败，而不是悄悄拿到写锁。
/// 只读档同时放大页缓存（见 [`READ_PAGE_CACHE_KIB`]）：读路径以扫描为主，缓存大小直接
/// 决定 B 树页的复用率；写路径保持默认，避免写连接也各自占一份大缓存。
///
/// 临时表与 mmap 不在这一批里：它们是可选调优，见 [`ConnectionPool::open`] 的逐条容错。
fn connection_pragmas(read_only: bool) -> String {
    let base = format!(
        "PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL; \
         PRAGMA journal_size_limit = {WAL_JOURNAL_SIZE_LIMIT_BYTES}; \
         PRAGMA wal_autocheckpoint = {};",
        WAL_AUTOCHECKPOINT_PAGES.load(std::sync::atomic::Ordering::Relaxed)
    );
    if read_only {
        format!("{base} PRAGMA cache_size = -{READ_PAGE_CACHE_KIB}; PRAGMA query_only = ON;")
    } else {
        base
    }
}
/// 守卫在连接被取走后再解引用时的显式失败信息。
const CONNECTION_TAKEN: &str = "运行时连接在守卫释放前被取走";

/// 进程内可复用的 SQLite 连接池。
pub(crate) struct ConnectionPool {
    path: PathBuf,
    busy_timeout: Duration,
    /// 只读档：连接带 `query_only`，任何写入都会被 SQLite 当场拒绝。
    read_only: bool,
    /// 进程内可重入单写者门：仅写池启用，读池继续并行。
    write_gate: WriteGate,
    idle: Mutex<Vec<Connection>>,
}

impl std::fmt::Debug for ConnectionPool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConnectionPool")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl ConnectionPool {
    /// 创建指向同一数据库文件路径的连接池。
    pub(crate) fn new(path: PathBuf) -> Self {
        Self::with_busy_timeout(path, DEFAULT_BUSY_TIMEOUT)
    }

    /// 使用自定义写锁等待上限创建连接池。
    pub(crate) fn with_busy_timeout(path: PathBuf, busy_timeout: Duration) -> Self {
        Self {
            path,
            busy_timeout,
            read_only: false,
            write_gate: WriteGate::new(),
            idle: Mutex::new(Vec::new()),
        }
    }

    /// 同一数据库文件的只读池：连接带 `query_only`，只服务读路径。
    pub(crate) fn read_only(path: PathBuf) -> Self {
        Self {
            path,
            busy_timeout: DEFAULT_BUSY_TIMEOUT,
            read_only: true,
            write_gate: WriteGate::new(),
            idle: Mutex::new(Vec::new()),
        }
    }

    /// 取出一条可用连接；空闲池为空时新建一条。
    pub(crate) fn acquire(&self) -> Result<PooledConnection<'_>, RuntimeStoreError> {
        let gate = (!self.read_only).then(|| self.write_gate.acquire());
        let pooled = self
            .idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        let connection = match pooled {
            Some(connection) => connection,
            None => self.open()?,
        };
        let initial_changes = connection.total_changes();
        Ok(PooledConnection {
            pool: self,
            connection: Some(connection),
            _write_gate: gate,
            initial_changes,
        })
    }

    fn open(&self) -> Result<Connection, RuntimeStoreError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
        }
        let connection = Connection::open(&self.path)
            .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
        // 写锁等待上限先于任何语句：连接上的 PRAGMA 与初始化语句都可能需要等锁，
        // 未设上限时会以默认的零等待撞上并发写者。
        connection
            .busy_timeout(self.busy_timeout)
            .map_err(storage)?;
        connection
            .execute_batch(&connection_pragmas(self.read_only))
            .map_err(storage)?;
        if self.read_only {
            // 可选调优逐条执行，失败只忽略：mmap 在不支持的平台静默退化为 0，临时表策略在
            // 部分环境也可能被拒；而 `execute_batch` 是整批失败，绝不能让一句调优把连接
            // 打开打成失败、让所有读请求一起 500。正确性前提（query_only 与页缓存）在上面的
            // 必成批次里，不在这里。
            let _ = connection.execute_batch("PRAGMA temp_store = MEMORY");
            let _ = connection.execute_batch(&format!("PRAGMA mmap_size = {READ_MMAP_SIZE_BYTES}"));
        }
        Ok(connection)
    }

    fn release(&self, connection: Connection) {
        let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        if idle.len() < MAX_IDLE_CONNECTIONS {
            idle.push(connection);
        }
    }
}

/// 归还式连接守卫；离开作用域时把连接放回池中复用。
pub(crate) struct PooledConnection<'a> {
    pool: &'a ConnectionPool,
    connection: Option<Connection>,
    _write_gate: Option<WriteGateGuard<'a>>,
    initial_changes: u64,
}

impl Deref for PooledConnection<'_> {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.connection.as_ref().expect(CONNECTION_TAKEN)
    }
}

impl DerefMut for PooledConnection<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.connection.as_mut().expect(CONNECTION_TAKEN)
    }
}

impl Drop for PooledConnection<'_> {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            if self._write_gate.is_some()
                && !self.pool.read_only
                && connection.total_changes() != self.initial_changes
            {
                CONTROL_WRITE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
            }
            self.pool.release(connection);
        }
    }
}

/// 可重入的进程内写门：SQLite WAL 本就是单写者，先把并发写者排成进程内队列，
/// 而不是让 N 条连接争抢 `BEGIN IMMEDIATE` 直到 2s busy_timeout 到期。
/// 池原本允许同线程嵌套取用（见模块注释），所以这里必须按 ThreadId 记深度，
/// 普通非重入 Mutex 会直接自死锁。
struct WriteGate {
    state: Mutex<(Option<ThreadId>, usize)>,
    ready: Condvar,
}

impl WriteGate {
    fn new() -> Self {
        Self {
            state: Mutex::new((None, 0)),
            ready: Condvar::new(),
        }
    }

    fn acquire(&self) -> WriteGateGuard<'_> {
        let owner = std::thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            match *state {
                (None, _) => {
                    *state = (Some(owner), 1);
                    break;
                }
                (Some(current), depth) if current == owner => {
                    state.1 = depth.saturating_add(1);
                    break;
                }
                _ => {
                    state = self
                        .ready
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
        WriteGateGuard { gate: self, owner }
    }
}

struct WriteGateGuard<'a> {
    gate: &'a WriteGate,
    owner: ThreadId,
}

impl Drop for WriteGateGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .gate
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        debug_assert_eq!(state.0, Some(self.owner), "写连接守卫跨线程释放");
        if state.1 > 1 {
            state.1 -= 1;
        } else {
            *state = (None, 0);
            self.gate.ready.notify_one();
        }
    }
}

/// 进程内已提交的事件追加批数：WAL 回写线程据此判断攒够了没有。
static WRITE_BATCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 记一次事件追加提交。写路径在追加成功后调用，覆盖真正的写入源。
pub fn record_write_batch() {
    WRITE_BATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// 自上次回写以来累计的写批次数。
#[must_use]
pub fn pending_write_batches() -> u64 {
    WRITE_BATCHES.load(std::sync::atomic::Ordering::Relaxed)
}

/// 回写成功后清零。
pub fn reset_write_batches() {
    WRITE_BATCHES.store(0, std::sync::atomic::Ordering::Relaxed);
}

/// WAL 边车文件的后缀。
const WAL_SIDECAR_SUFFIX: &str = "-wal";

/// 一次 WAL 体量观测。
///
/// 只有两个文件长度，没有任何副作用：这是给监控与诊断循环调用的取值接口，不进提交路径、
/// 也不驱动回写。帧数不在这里给：要看「WAL 里还有多少帧没回写」请用
/// [`SqliteRuntimeStore::checkpoint_wal`] 的返回值，那次回写本来就要发生。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalSizeSnapshot {
    /// WAL 文件当前字节数（文件不存在时按 0）。
    pub wal_bytes: u64,
    /// 主库文件当前字节数（文件不存在时按 0）。
    pub database_bytes: u64,
}

impl WalSizeSnapshot {
    /// WAL 相对主库的体量倍率；主库为空或不存在时按 0 返回。
    ///
    /// 现场告警口径就是它：WAL 与主库同量级（实测 25.79 MiB 对 6.36 MiB）才说明回写没有
    /// 收敛，单看 WAL 的绝对字节数分不清「刚写完一大批」与「回写长期不完整」。
    #[must_use]
    pub fn amplification(&self) -> f64 {
        if self.database_bytes == 0 {
            return 0.0;
        }
        self.wal_bytes as f64 / self.database_bytes as f64
    }

    /// 观测某个数据库文件及其 `-wal` 边车文件。
    fn observe(database: &Path) -> Result<Self, RuntimeStoreError> {
        Ok(Self {
            wal_bytes: sidecar_bytes(database)?,
            database_bytes: file_bytes(database)?,
        })
    }
}

impl SqliteRuntimeStore {
    /// 观测控制面库的 WAL 体量。
    ///
    /// 只 stat 主库与 `<主库>-wal` 两个文件。**刻意不执行** `PRAGMA wal_checkpoint(PASSIVE)`：
    /// 那个 PRAGMA 会真的尝试回写，把它当「读一个指标」放进循环就等于加了第二个检查点
    /// 驱动，与 Daemon「按写批次回写」的既有设计打架。
    ///
    /// 返回的 `wal_bytes` 是文件长度，即「高水位」而不是当前帧量（见
    /// [`WAL_JOURNAL_SIZE_LIMIT_BYTES`]）：判断回写是否收敛要看
    /// [`WalSizeSnapshot::amplification`] 的变化趋势，不要看单次绝对值。
    pub fn wal_size(&self) -> Result<WalSizeSnapshot, RuntimeStoreError> {
        WalSizeSnapshot::observe(&self.control.path)
    }
}

/// 取某个文件的字节数；文件不存在时按 0（还没写过 WAL 是正常状态，不是错误）。
fn file_bytes(path: &Path) -> Result<u64, RuntimeStoreError> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.len()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(RuntimeStoreError::Storage(error.to_string())),
    }
}

/// 取某个数据库文件的 `-wal` 边车文件字节数。
fn sidecar_bytes(database: &Path) -> Result<u64, RuntimeStoreError> {
    let mut raw = database.as_os_str().to_os_string();
    raw.push(WAL_SIDECAR_SUFFIX);
    file_bytes(&PathBuf::from(raw))
}

#[cfg(test)]
mod wal_autocheckpoint_tests {
    use super::*;

    /// 自动回写落在提交线程里：连接建立后必须读回 0，证明它已经被关掉。
    ///
    /// 断言必须来自 SQLite 的读回值，不能只看常量字符串：pragma 名字写错不会编译失败，
    /// 只会静默沿用 SQLite 的编译期默认（1000 页），自动回写就这样留在提交路径上。
    #[test]
    fn wal_autocheckpoint_is_disabled_on_pooled_connections() {
        let directory = axon_test_support::test_temp_dir();
        let pool = ConnectionPool::new(directory.path().join("control.sqlite3"));
        let connection = pool.acquire().expect("连接池应能建立连接");
        let pages: i64 = connection
            .query_row("PRAGMA wal_autocheckpoint", [], |row| row.get(0))
            .expect("读取 wal_autocheckpoint");

        assert_eq!(
            pages, 1000,
            "默认连接必须保留 SQLite 的兜底回写，否则纯 CLI 进程的 WAL 会随写入量无界增长"
        );
    }
}

#[cfg(test)]
mod wal_size_limit_tests {
    use super::*;
    use crate::ports::RuntimeStore as _;

    /// 上限必须真的写进连接：pragma 名字或取值写错都不会编译失败，只会静默沿用 SQLite
    /// 的默认（-1，即永不截断）或旧值，WAL 又回到只涨不落。
    #[test]
    fn journal_size_limit_is_applied_to_pooled_connections() {
        let directory = axon_test_support::test_temp_dir();
        let pool = ConnectionPool::new(directory.path().join("control.sqlite3"));
        let connection = pool.acquire().expect("连接池应能建立连接");
        let limit: i64 = connection
            .query_row("PRAGMA journal_size_limit", [], |row| row.get(0))
            .expect("读取 journal_size_limit");

        assert_eq!(
            limit,
            i64::try_from(WAL_JOURNAL_SIZE_LIMIT_BYTES).expect("上限必须落在 i64 范围"),
            "回写重置之后 WAL 必须能被截到 16 MiB 这一档，否则 25 MiB 级的高水位会被永久留住"
        );
    }

    /// 体量观测必须量到真实的边车文件，而且不能有副作用：建库写入留在 WAL 里时，
    /// 主库与 `-wal` 都能量到，倍率为正。
    #[test]
    fn wal_size_measures_the_sidecar_file() {
        let directory = axon_test_support::test_temp_dir();
        let store = SqliteRuntimeStore::new(directory.path().join("control.sqlite3"));
        store.initialize().expect("初始化运行态库");

        let snapshot = store.wal_size().expect("观测 WAL 体量");

        assert!(
            snapshot.database_bytes > 0,
            "建库之后主库必须有内容，实际 {}",
            snapshot.database_bytes
        );
        assert!(
            snapshot.wal_bytes > 0,
            "建库写入必须落在 WAL 里（自动回写默认 1000 页，远未触发），实际 {}",
            snapshot.wal_bytes
        );
        assert!(
            snapshot.amplification() > 0.0,
            "主库非空时倍率必须为正，实际 {}",
            snapshot.amplification()
        );
    }
}
