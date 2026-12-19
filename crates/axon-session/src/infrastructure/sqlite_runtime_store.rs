//! `runtime.sqlite3` 的统一事实源。
use crate::domain::runtime::{
    DaemonHostRecord, RuntimeScheduleRecord, SessionActionRecord, SessionRuntimeRecord,
};
use crate::ports::{RuntimeStoreError, ingress_cursor_store::SessionIngressCursorStore};
use axon_domain::{DaemonSessionId, SessionActionStatus};
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

#[path = "sqlite_runtime_store/action_repository.rs"]
pub mod action_repository;
#[path = "sqlite_runtime_store/agent_continuation_repository.rs"]
mod agent_continuation_repository;
#[path = "sqlite_runtime_store/agent_mailbox_repository.rs"]
mod agent_mailbox_repository;

#[path = "sqlite_runtime_store/busy_retry.rs"]
mod busy_retry;
pub(crate) use busy_retry::with_busy_retry;

#[path = "sqlite_runtime_store/client_delivery_repository.rs"]
mod client_delivery_repository;
#[path = "sqlite_runtime_store/commit_repository.rs"]
mod commit_repository;
#[path = "sqlite_runtime_store/connection_pool.rs"]
mod connection_pool;
#[path = "sqlite_runtime_store/context_snapshot_projection.rs"]
mod context_snapshot_projection;
#[path = "sqlite_runtime_store/context_snapshot_repository.rs"]
mod context_snapshot_repository;
#[path = "sqlite_runtime_store/decision_repository.rs"]
mod decision_repository;
/// 行解码错误的统一入口。
mod decode;
#[path = "sqlite_runtime_store/event_body_tiering.rs"]
mod event_body_tiering;
#[path = "sqlite_runtime_store/event_log_repository.rs"]
mod event_log_repository;
#[path = "sqlite_runtime_store/execution_repository.rs"]
mod execution_repository;
#[path = "sqlite_runtime_store/execution_repository_batch.rs"]
mod execution_repository_batch;
#[path = "sqlite_runtime_store/failure_repository.rs"]
mod failure_repository;
#[path = "sqlite_runtime_store/goal_commit_repository.rs"]
mod goal_commit_repository;
#[path = "sqlite_runtime_store/goal_repository.rs"]
mod goal_repository;
#[path = "sqlite_runtime_store/goal_result_document.rs"]
mod goal_result_document;
#[path = "sqlite_runtime_store/health_repository.rs"]
mod health_repository;
#[path = "sqlite_runtime_store/helpers.rs"]
mod helpers;
#[path = "sqlite_runtime_store/host_process.rs"]
mod host_process;
#[path = "sqlite_runtime_store/interaction_query_repository.rs"]
mod interaction_query_repository;
#[path = "sqlite_runtime_store/interaction_repository.rs"]
mod interaction_repository;
#[path = "sqlite_runtime_store/interaction_repository_row.rs"]
mod interaction_repository_row;
#[path = "sqlite_runtime_store/interrupted_execution_repository.rs"]
mod interrupted_execution_repository;
#[path = "sqlite_runtime_store/interrupted_interaction_repository.rs"]
mod interrupted_interaction_repository;
#[path = "sqlite_runtime_store/ledger_commit_repository.rs"]
mod ledger_commit_repository;
#[path = "sqlite_runtime_store/ledger_event_repository.rs"]
mod ledger_event_repository;
#[path = "sqlite_runtime_store/notification_repository.rs"]
mod notification_repository;
#[path = "sqlite_runtime_store/recovering_settlement_repository.rs"]
mod recovering_settlement_repository;
#[path = "sqlite_runtime_store/session_query_repository.rs"]
mod session_query_repository;
#[path = "sqlite_runtime_store/session_resolution.rs"]
mod session_resolution;
#[path = "sqlite_runtime_store/session_title_repository.rs"]
mod session_title_repository;
#[path = "sqlite_runtime_store/workspace_repository.rs"]
mod workspace_repository;
use connection_pool::{ConnectionPool, PooledConnection};
use helpers::storage;
#[path = "sqlite_runtime_store/lease_mirror.rs"]
mod lease_mirror;
#[path = "sqlite_runtime_store/lease_repository.rs"]
pub mod lease_repository;
#[path = "sqlite_runtime_store/result_repository.rs"]
mod result_repository;
#[path = "sqlite_runtime_store/resume_pointer_repository.rs"]
mod resume_pointer_repository;
#[path = "sqlite_runtime_store/runtime_repository.rs"]
pub mod runtime_repository;
#[path = "sqlite_runtime_store/runtime_store_impl.rs"]
mod runtime_store_impl;
#[path = "sqlite_runtime_store/schedule_repository.rs"]
pub mod schedule_repository;
#[path = "sqlite_runtime_store/schema.rs"]
mod schema;
#[path = "sqlite_runtime_store/schema_context_snapshot.rs"]
mod schema_context_snapshot;
#[path = "sqlite_runtime_store/schema_outbox.rs"]
mod schema_outbox;
#[path = "sqlite_runtime_store/session_control_repository.rs"]
mod session_control_repository;
#[path = "sqlite_runtime_store/session_facts_projection.rs"]
pub(super) mod session_facts_projection;
#[path = "sqlite_runtime_store/session_facts_repository.rs"]
pub(super) mod session_facts_repository;
#[path = "sqlite_runtime_store/session_metrics_repository.rs"]
pub(crate) mod session_metrics_repository;
#[path = "sqlite_runtime_store/thread_turn_facts_repository.rs"]
mod thread_turn_facts_repository;
#[path = "sqlite_runtime_store/transaction.rs"]
pub mod transaction;
#[path = "sqlite_runtime_store/turn_activity_projection.rs"]
mod turn_activity_projection;
#[path = "sqlite_runtime_store/turn_activity_repository.rs"]
mod turn_activity_repository;
#[path = "sqlite_runtime_store/user_question_repository.rs"]
mod user_question_repository;
#[path = "sqlite_runtime_store/work_item_archive.rs"]
mod work_item_archive;
#[path = "sqlite_runtime_store/work_item_claim.rs"]
mod work_item_claim;
#[path = "sqlite_runtime_store/work_item_settlement.rs"]
mod work_item_settlement;
pub use work_item_settlement::conclusive_work_items_without_terminal_kind_sql;

/// 控制面库文件名：会话、队列、目标、调度、游标、账本。
pub const CONTROL_DATABASE_FILE_NAME: &str = "control.sqlite3";

/// 进程内控制面写入代数：每次通过写池提交变更都会递增，供只读投影缓存做零延迟精确失效。
pub static CONTROL_WRITE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// 读取当前控制面写入代数。
#[must_use]
pub fn control_write_generation() -> u64 {
    CONTROL_WRITE_GENERATION.load(Ordering::Acquire)
}
/// 待消费队列库文件名：Agent 消息、continuation、通知、用户提问、客户端在线。
const OUTBOX_DATABASE_FILE_NAME: &str = "outbox.sqlite3";
/// 会话事件日志根目录名。
const EVENTS_DIR: &str = "events";
const HOST_STATE_RUNNING: &str = "running";

/// Session 事件正文的内联上限（字节）。
///
/// 超过上限的正文按会话追加写入 `<库目录>/archive/session-events/<session>/<分片>.jsonl`，
/// 库里只留引用：B-Tree 只承载定长元数据，大段 tool 结果、diff 与终端输出不再撑大
/// 主库与 WAL。上限取 4 KiB：实测事件正文平均 605 B，只有少数大事件需要外置。
///
/// 流式帧（`wire_event`）不受这个上限约束，一律外置：它们单条只有数百字节，却占
/// 每日写入量的 99% 以上，内联会让主库随帧数线性膨胀。
pub const SESSION_EVENT_INLINE_PAYLOAD_LIMIT_BYTES: usize = 4 * 1024;

/// 一次 WAL 回写的结果。
///
/// `log_frames` 与 `checkpointed_frames` 一起回答「WAL 里还有多少帧没回写」；
/// `busy` 表示这一次被并发读者挡住，剩余部分留给下一次维护周期。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalCheckpoint {
    /// 是否被并发读者挡住。
    pub busy: bool,
    /// checkpoint 开始前 WAL 的帧数。
    pub log_frames: i64,
    /// 本次已回写到主库的帧数。
    pub checkpointed_frames: i64,
}

/// SQLite Runtime Store。
///
/// 事实源按生命周期拆成两个库：`control.sqlite3` 承载需要长期保留与原子条件更新的
/// 控制面状态，`outbox.sqlite3` 承载有界待消费队列。分库后清理 outbox 不会与核心
/// 事务争同一把写锁，两个库各自的 WAL 也互不影响。
///
/// Store 在进程内共享连接池：SQLite 单写者模型下，逐操作重建连接会反复承担
/// 文件打开与 WAL 配置开销，实测每次提交代价相差两个数量级。
#[derive(Debug, Clone)]
pub struct SqliteRuntimeStore {
    control: Arc<DatabaseHandle>,
    outbox: Arc<DatabaseHandle>,
    events_root: PathBuf,
    /// 按会话分片的事件面写入锁，见 `event_log_write_lock`。
    event_log_write_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
}

/// 单个数据库文件的连接池与建库状态。
///
/// 每个库各自持有进度位与建库互斥：两个库的 DDL 互不相关，共享一把锁只会让
/// 首次打开多等一轮无用时间。
#[derive(Debug)]
struct DatabaseHandle {
    path: PathBuf,
    kind: schema::SchemaKind,
    pool: ConnectionPool,
    /// 只读池：连接带 `query_only`，只服务读路径，写语句当场失败。
    read_pool: ConnectionPool,
    schema_ready: AtomicBool,
    schema_init_lock: Mutex<()>,
}

impl DatabaseHandle {
    fn new(path: PathBuf, kind: schema::SchemaKind, busy_timeout: Option<Duration>) -> Self {
        let pool = match busy_timeout {
            Some(timeout) => ConnectionPool::with_busy_timeout(path.clone(), timeout),
            None => ConnectionPool::new(path.clone()),
        };
        Self {
            path: path.clone(),
            kind,
            pool,
            read_pool: ConnectionPool::read_only(path),
            schema_ready: AtomicBool::new(false),
            schema_init_lock: Mutex::new(()),
        }
    }

    fn connection(&self) -> Result<PooledConnection<'_>, RuntimeStoreError> {
        self.pool.acquire()
    }

    fn read_connection(&self) -> Result<PooledConnection<'_>, RuntimeStoreError> {
        self.read_pool.acquire()
    }

    fn ensure_schema(&self) -> Result<(), RuntimeStoreError> {
        // 「进度位」只能证明本实例建过库；磁盘现状由 `prepare_schema` 按 `user_version`
        // 确认，不能按路径认定（库文件被删除或替换后路径不变，但表已经没了）。
        if self.schema_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        let _guard = self
            .schema_init_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.schema_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut connection = self.connection()?;
        schema::prepare_schema(self.kind, &mut connection).map_err(|error| match error {
            schema::SchemaPrepareError::VersionMismatch { expected, found } => {
                // 版本号只进日志：用户可见文案只留「重启后台服务」这一条可执行动作。
                axon_logger::error(&format!(
                    "运行态库 schema 版本不匹配: kind={:?}, expected={expected}, found={found}",
                    self.kind
                ));
                RuntimeStoreError::DataIncompatible { expected, found }
            }
            schema::SchemaPrepareError::Sqlite(error) => storage(error),
        })?;
        self.schema_ready.store(true, Ordering::Release);
        Ok(())
    }

    /// 在空闲窗口把 WAL 回写主库。
    fn checkpoint_wal(&self) -> Result<WalCheckpoint, RuntimeStoreError> {
        self.checkpoint("PASSIVE")
    }

    /// 把 WAL 全量回写主库并截断 WAL 文件本身。
    ///
    /// `PASSIVE` 只回写、不缩文件，WAL 会一直占着历史峰值大小；维护窗口用
    /// `TRUNCATE` 把它压回 0。它会等待现有读者，因此只在清理任务里用，不进热路径。
    fn checkpoint_truncate(&self) -> Result<WalCheckpoint, RuntimeStoreError> {
        self.checkpoint("TRUNCATE")
    }

    fn checkpoint(&self, mode: &str) -> Result<WalCheckpoint, RuntimeStoreError> {
        let connection = self.connection()?;
        connection
            .query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |row| {
                Ok(WalCheckpoint {
                    busy: row.get::<_, i64>(0)? != 0,
                    log_frames: row.get(1)?,
                    checkpointed_frames: row.get(2)?,
                })
            })
            .map_err(storage)
    }
}

pub use busy_retry::message_is_transient_busy;
pub use connection_pool::{pending_write_batches, record_write_batch, reset_write_batches};

impl SqliteRuntimeStore {
    /// 从数据库文件路径创建 Store。
    ///
    /// 传入的路径只用于确定**所在目录**：控制面库与待消费队列库固定为该目录下的
    /// `control.sqlite3` 与 `outbox.sqlite3`。调用方不必关心具体文件名，也就不会出现
    /// 「run 写 control、daemon 读 runtime」这类分叉。
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::build(path.into(), None)
    }

    /// 使用自定义写锁等待上限创建 Store。
    ///
    /// 默认构造器沿用生产写锁上限；本构造器用于注入更小的上限，让
    /// 「超过等待上限后有界失败且不留下幽灵 claim」得到确定性验证，
    /// 而不必空转完整生产超时。
    #[must_use]
    pub fn with_busy_timeout(path: impl Into<PathBuf>, busy_timeout: Duration) -> Self {
        Self::build(path.into(), Some(busy_timeout))
    }

    fn build(path: PathBuf, busy_timeout: Option<Duration>) -> Self {
        let directory = path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        let events_root = directory.join(EVENTS_DIR);
        Self {
            control: Arc::new(DatabaseHandle::new(
                directory.join(CONTROL_DATABASE_FILE_NAME),
                schema::SchemaKind::Control,
                busy_timeout,
            )),
            outbox: Arc::new(DatabaseHandle::new(
                directory.join(OUTBOX_DATABASE_FILE_NAME),
                schema::SchemaKind::Outbox,
                busy_timeout,
            )),
            events_root,
            event_log_write_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 取一条会话的事件面写入锁。
    ///
    /// 序号在控制面事务里分配、文件追加在事务提交之后，两步之间原本没有任何互斥：
    /// 两个写者可以按相反顺序落盘，后落盘的那个必然撞上「序号与文件尾不一致」，
    /// 只能回退水位并按文件尾重排。重排会把已经发布给订阅者的序号改掉，订阅端把这一
    /// 批当成重复帧丢掉，界面上于是出现「服务端早就收口、界面还在跑」，随后再被运行
    /// 证据判成过期。因此分配与落盘必须落在同一把会话锁里。
    ///
    /// 锁按会话分片：一条慢会话不会挡住别的会话。进程内互斥管不到别的进程，
    /// 那一层仍由文件追加自身的乐观校验与既有重排兜底。
    pub(crate) fn event_log_write_lock(&self, session_id: &DaemonSessionId) -> Arc<Mutex<()>> {
        let mut locks = self
            .event_log_write_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(locks.entry(session_id.as_str().to_owned()).or_default())
    }

    /// 从连接池取用一条控制面连接。
    pub(crate) fn connection(&self) -> Result<PooledConnection<'_>, RuntimeStoreError> {
        self.control.connection()
    }

    /// 从连接池取用一条待消费队列连接。
    pub(crate) fn outbox_connection(&self) -> Result<PooledConnection<'_>, RuntimeStoreError> {
        self.outbox.connection()
    }

    /// 在共享（可写）连接池上执行一次查询。
    ///
    /// 只给需要写的事务与既有调用点用；**读路径请用 [`Self::with_snapshot_connection`]**，
    /// 那一层在只读池上跑，写语句会被 SQLite 当场拒绝。
    pub fn with_read_connection<T>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, RuntimeStoreError> {
        let connection = self.connection()?;
        f(&connection).map_err(|error| RuntimeStoreError::Storage(error.to_string()))
    }

    /// 在只读池上执行一次查询：连接带 `query_only`，写语句当场被拒；需要写的事务走
    /// [`Self::connection`]。
    pub fn with_snapshot_connection<T>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, RuntimeStoreError> {
        let connection = self.control.read_connection()?;
        f(&connection).map_err(|error| RuntimeStoreError::Storage(error.to_string()))
    }

    /// 取一条只读池连接，供需要多语句但全程只读的聚合路径复用（如健康汇总与会话列表）。
    /// 带 `query_only`，不占用单写者门，写中读不会被并发写事务排队。
    pub(crate) fn snapshot_connection(&self) -> Result<PooledConnection<'_>, RuntimeStoreError> {
        self.control.read_connection()
    }

    /// 在待消费队列库上执行一次只读查询。
    pub fn with_outbox_read_connection<T>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, RuntimeStoreError> {
        let connection = self.outbox_connection()?;
        f(&connection).map_err(|error| RuntimeStoreError::Storage(error.to_string()))
    }

    /// 从 Axon 根目录创建 Store。
    #[must_use]
    pub fn from_root(root: impl AsRef<Path>) -> Self {
        Self::new(root.as_ref().join(CONTROL_DATABASE_FILE_NAME))
    }

    /// 返回控制面库路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.control.path
    }

    /// 返回待消费队列库路径。
    #[must_use]
    pub fn outbox_path(&self) -> &Path {
        &self.outbox.path
    }

    /// 返回 Store 的两个库文件路径（控制面、待消费队列）。
    #[must_use]
    pub fn database_paths(&self) -> [&Path; 2] {
        [&self.control.path, &self.outbox.path]
    }

    /// 会话事件日志根目录。
    #[must_use]
    pub fn events_root(&self) -> &Path {
        &self.events_root
    }

    /// 打开某个会话的事件日志。
    #[must_use]
    pub fn event_log(&self, session_id: &DaemonSessionId) -> axon_eventlog::EventLog {
        axon_eventlog::EventLog::open(&self.events_root, session_id.as_str())
    }

    /// 读取会话累计指标；不存在时返回 `None`。
    pub fn session_metrics(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<Option<session_metrics_repository::SessionMetricsSnapshot>, RuntimeStoreError> {
        session_metrics_repository::read_metrics(self, session_id)
    }

    /// 由事件日志重放重建会话累计指标。
    ///
    /// 投影是可重建的派生数据：写入失败或怀疑漂移时调用一次，按日志里的
    /// `turn_metrics` 帧整体重放，删旧行后写回。
    pub fn rebuild_session_metrics(
        &self,
        session_id: &DaemonSessionId,
        now_ms: u64,
    ) -> Result<session_metrics_repository::SessionMetricsSnapshot, RuntimeStoreError> {
        session_metrics_repository::rebuild_metrics(self, session_id, now_ms)
    }

    /// 读取会话级上下文快照；没有记录时返回 `None`。
    ///
    /// 与 [`crate::ports::ContextSnapshotStore::context_snapshot`] 是同一份读：面板与网关
    /// 共用这一处投影，界面上的占用读数不再各算一份。
    pub fn context_snapshot(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<Option<crate::domain::ContextSnapshot>, RuntimeStoreError> {
        context_snapshot_repository::read_snapshot(self, session_id)
    }

    /// 回收仍标记为 running、但对应进程已经退出的 Host lease。
    ///
    /// 服务被 launchd/systemd 强制停止时，进程可能来不及执行持久化清理；
    /// 启动新 Host 前回收这些记录，避免等待完整 lease TTL。
    pub fn reap_dead_hosts(&self, now_ms: u64) -> Result<u32, RuntimeStoreError> {
        runtime_repository::reap_dead_hosts(self, now_ms)
    }

    /// 在空闲窗口把两个库的 WAL 回写主库。
    ///
    /// `PASSIVE` 不阻塞并发读写：能回写的帧立即回写，拿不到干净窗口就把剩余部分留给
    /// 下一次。没有这一步，持续写入会让 WAL 漂到与主库同量级（实测 708 MiB / 703 MiB），
    /// 随后一次全量回写独占写锁数十秒，所有写者按 `busy_timeout` 排队失败。
    pub fn checkpoint_wal(&self) -> Result<WalCheckpoint, RuntimeStoreError> {
        let control = self.control.checkpoint_wal()?;
        // 队列库的回写失败不影响控制面结论：它的体量有界，下一个维护周期会再试。
        let _ = self.outbox.checkpoint_wal();
        Ok(control)
    }

    /// 把两个库的 WAL 回写主库并截断 WAL 文件。
    ///
    /// 只给维护任务（brain cleanup）用：`TRUNCATE` 会等待现有读者，热路径用
    /// [`Self::checkpoint_wal`] 的非阻塞回写即可。`busy` 为真表示这一轮没等到干净
    /// 窗口，WAL 大小留待下一轮再压。
    pub fn checkpoint_wal_truncate(&self) -> Result<WalCheckpoint, RuntimeStoreError> {
        let control = self.control.checkpoint_truncate()?;
        // 队列库体量有界、下一轮还会再试，但失败必须留痕：静默丢掉一个库的截断，
        // 排查「WAL 为什么没缩」时只会看到控制面是干净的。
        if let Err(error) = self.outbox.checkpoint_truncate() {
            axon_logger::warning(&format!("待消费队列库 WAL 截断失败：{error}"));
        }
        Ok(control)
    }

    /// 事件正文归档根目录：`<库目录>/archive/session-events`。
    ///
    /// 与网关事件归档同处 `data/archive` 下，便于运维按一个目录做备份与清理。
    #[must_use]
    pub fn event_archive_root(&self) -> PathBuf {
        let parent = self.control.path.parent().unwrap_or(Path::new("."));
        parent
            .join(EVENT_ARCHIVE_DIR)
            .join(SESSION_EVENT_ARCHIVE_SUBDIR)
    }
}

/// 事件正文归档的目录层级：`data/archive/session-events`。
const EVENT_ARCHIVE_DIR: &str = "archive";
/// 事件正文归档在 `data/archive/` 下的子目录名；供清理任务排除，避免按文件保留期误删。
pub const SESSION_EVENT_ARCHIVE_SUBDIR: &str = "session-events";
/// 外置正文文件缺失时回放产出的占位事件类型：保持游标与分页完整，不拖垮整条车道。
pub const SESSION_EVENT_MISSING_ARCHIVE_TYPE: &str = "archive_missing";

/// 轮次事实侧车表的读写入口。
///
/// 侧车表是投影：写入失败不阻断主流程，读侧在缺行时回落尾窗读。
pub use event_body_tiering::{EventBodyTieringPlan, EventBodyTieringReport, EventLogRepackReport};
pub use thread_turn_facts_repository::ThreadTurnFacts;
pub use turn_activity_repository::TurnActivity;

impl SqliteRuntimeStore {
    /// 写入或更新一轮的标量事实。
    pub fn upsert_thread_turn_facts(
        &self,
        facts: &ThreadTurnFacts,
        now_ms: u64,
    ) -> Result<(), RuntimeStoreError> {
        thread_turn_facts_repository::upsert_turn_facts(self, facts, now_ms)
    }

    /// 补写某一轮的反思提示；行不存在时不做任何事。
    pub fn update_thread_turn_notice(
        &self,
        thread_id: &str,
        assistant_part_id: &str,
        notice: &str,
        now_ms: u64,
    ) -> Result<(), RuntimeStoreError> {
        thread_turn_facts_repository::update_turn_notice(
            self,
            thread_id,
            assistant_part_id,
            notice,
            now_ms,
        )
    }

    /// 读一条 thread 最新一轮的标量事实；没有这一行时为空。
    pub fn latest_thread_turn_facts(
        &self,
        thread_id: &str,
    ) -> Result<Option<ThreadTurnFacts>, RuntimeStoreError> {
        thread_turn_facts_repository::latest_turn_facts(self, thread_id)
    }

    /// 按 `(thread, 轮次)` 点查一轮的标量事实；没有这一行时为空。
    pub fn thread_turn_facts_for(
        &self,
        thread_id: &str,
        assistant_part_id: &str,
    ) -> Result<Option<ThreadTurnFacts>, RuntimeStoreError> {
        thread_turn_facts_repository::turn_facts(self, thread_id, assistant_part_id)
    }

    /// 删除一条 thread 的全部轮次事实；返回删除行数。
    ///
    /// 窗口重写会把已并入压缩快照的旧轮次移出 thread；侧车行必须一起消失，否则迟到的
    /// 治理回写会拿侧车行当存在性依据，把补丁写进已不存在的轮次。
    pub fn delete_thread_turn_facts(&self, thread_id: &str) -> Result<usize, RuntimeStoreError> {
        thread_turn_facts_repository::delete_thread(self, thread_id)
    }
}
#[cfg(test)]
#[path = "sqlite_runtime_store_contention_tests.rs"]
mod contention_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_context_snapshot_tests.rs"]
mod context_snapshot_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_metrics_tests.rs"]
mod metrics_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_perf_tests.rs"]
mod perf_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_read_pool_tests.rs"]
mod read_pool_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_turn_activity_tests.rs"]
mod turn_activity_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_turn_facts_tests.rs"]
mod turn_facts_tests;
