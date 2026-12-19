//! Memory SQLite 连接引导与 schema 生命周期。
//!
//! 建库、WAL 配置、版本号与旧 schema 归档都收敛在这里；读写模块只消费已经初始化好的连接。

use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime};

use axon_domain::{AxonError, AxonResult};
use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::{
    LEGACY_MEMORY_RECORD_TABLE_PREFIX, MEMORY_SQLITE_BUSY_TIMEOUT_MS, MEMORY_SQLITE_SCHEMA_VERSION,
    REQUIRED_MEMORY_RECORD_COLUMNS,
};

const MEMORY_SQLITE_WAL_INIT_RETRIES: usize = 5;
const MEMORY_SQLITE_WAL_INIT_BACKOFF_MS: u64 = 20;
/// schema 初始化的有界重试：并发首次初始化时 `BEGIN IMMEDIATE` 会排队等写锁，
/// busy_timeout 在慢盘（尤其 CI 的 Windows/macOS 共享 runner）上可能不够用。
/// DDL 全部 `IF NOT EXISTS`，事务回滚后重试幂等。
const MEMORY_SQLITE_SCHEMA_INIT_RETRIES: usize = 8;
const MEMORY_SQLITE_SCHEMA_INIT_BACKOFF_MS: u64 = 150;
const MEMORY_SQLITE_POOL_MAX_PER_PATH: usize = 16;

/// 进程内复用的 SQLite 连接。Drop 时仅在自动提交状态下归还连接池；
/// 未提交事务的连接直接关闭，避免把脏事务状态带给下一个使用者。
pub(crate) struct PooledConnection {
    path: PathBuf,
    created: Option<SystemTime>,
    inner: Option<Connection>,
}

impl PooledConnection {
    /// 包装不参与池化的连接（如单元测试的内存库）。
    #[cfg(test)]
    pub(crate) fn unpooled(connection: Connection) -> Self {
        Self {
            path: PathBuf::new(),
            created: None,
            inner: Some(connection),
        }
    }
}

impl Deref for PooledConnection {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("Memory SQLite 连接有效")
    }
}

impl Drop for PooledConnection {
    fn drop(&mut self) {
        let Some(connection) = self.inner.take() else {
            return;
        };
        let (Some(created), true) = (self.created, connection.is_autocommit()) else {
            return;
        };
        let pool = CONNECTION_POOL.get_or_init(|| Mutex::new(HashMap::new()));
        let mut slots = pool.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = slots.entry(self.path.clone()).or_default();
        if entry.len() < MEMORY_SQLITE_POOL_MAX_PER_PATH {
            entry.push((created, connection));
        }
    }
}
/// 初始化 schema 与 WAL。
///
/// 同进程内先串行化：多个线程同时首次打开同一个库，本质是同一进程在自相争抢写锁；
/// 串行后每个线程都在前一个提交之后进入，不会互相拖垮。跨进程竞争仍交给有界重试，
/// 并且每次等待之后先确认对方是否已经建完，建完就直接复用，不再抢写锁。
pub(super) fn initialize_schema(connection: &Connection) -> AxonResult<()> {
    static SCHEMA_INIT_LOCK: Mutex<()> = Mutex::new(());
    let _guard = SCHEMA_INIT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut attempt = 0;
    loop {
        match initialize_schema_once(connection) {
            Ok(()) => return Ok(()),
            Err(error) => {
                // AxonError 未实现 Display，用 Debug 取底层 SQLite 报错文本。
                let busy = format!("{error:?}").contains("database is locked");
                if !busy || attempt >= MEMORY_SQLITE_SCHEMA_INIT_RETRIES {
                    return Err(error);
                }
                attempt += 1;
                thread::sleep(Duration::from_millis(
                    MEMORY_SQLITE_SCHEMA_INIT_BACKOFF_MS * attempt as u64,
                ));
                if schema_is_current(connection) {
                    return Ok(());
                }
            }
        }
    }
}

/// 判断 schema 是否已由别的连接建好。
///
/// 只在撞锁等待之后使用：此刻对方多半已经提交，读一眼 `user_version` 与必需列即可复用，
/// 避免在 Windows 上反复抢写锁（那里的 `BEGIN IMMEDIATE` 撞锁有时走不到 busy_timeout
/// 就直接返回 `database is locked`，重试再多也只是空转）。
fn schema_is_current(connection: &Connection) -> bool {
    let version_ready = connection
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .is_ok_and(|version| version == MEMORY_SQLITE_SCHEMA_VERSION);
    if !version_ready {
        return false;
    }
    record_table_columns(connection).is_ok_and(|columns| {
        REQUIRED_MEMORY_RECORD_COLUMNS
            .iter()
            .all(|column| columns.contains(*column))
    })
}

/// 单次初始化尝试；撞锁重试由 [`initialize_schema`] 负责。
fn initialize_schema_once(connection: &Connection) -> AxonResult<()> {
    archive_incompatible_record_schema(connection)?;
    // 建表与建索引必须整体落在**一个 IMMEDIATE 事务**里：
    //
    // 1. 多个进程/线程同时打开同一个 Memory 库都会跑这段 DDL。自动提交模式下每条语句先
    //    取读快照再升级写锁，一旦别的连接在此期间提交了 schema 变更，SQLite 直接返回
    //    `SQLITE_BUSY_SNAPSHOT`，该错误**不进 busy handler**（无法等待，只能回滚重来），
    //    并发初始化就会随机报「schema 初始化失败」。`BEGIN IMMEDIATE` 一开始就取写锁，
    //    不存在读→写升级路径，等待由 busy_timeout 统一负责。
    // 2. 一次性提交让「表 + 索引 + 版本号」对其它进程原子可见，不会看到半成品 schema。
    let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)
        .map_err(|error| {
            AxonError::memory_persistence(format!("Memory SQLite schema 事务开启失败: {error}"))
        })?;
    transaction
        .execute_batch(
            r"
                CREATE TABLE IF NOT EXISTS memory_records (
                    memory_id INTEGER PRIMARY KEY NOT NULL,
                    candidate_id INTEGER NOT NULL,
                    memory_kind TEXT NOT NULL,
                    state TEXT NOT NULL,
                    content_ref TEXT,
                    source_origin TEXT,
                    source_session_id INTEGER,
                    source_cell_id INTEGER,
                    memory_summary TEXT,
                    evidence_ref TEXT,
                    tombstone_blocked_ref TEXT,
                    tombstone_reason TEXT,
                    namespace_ref TEXT,
                    repo_ref TEXT,
                    user_ref TEXT,
                    vector_id INTEGER UNIQUE,
                    created_at_ms INTEGER NOT NULL,
                    updated_at_ms INTEGER NOT NULL,
                    last_active_at_ms INTEGER NOT NULL,
                    ttl_expires_at_ms INTEGER,
                    confidence_basis_points INTEGER NOT NULL,
                    importance_basis_points INTEGER NOT NULL,
                    success_count INTEGER NOT NULL DEFAULT 0,
                    fail_count INTEGER NOT NULL DEFAULT 0,
                    archived_at_ms INTEGER,
                    prompt_text_persisted INTEGER NOT NULL DEFAULT 0,
                    raw_payload_persisted INTEGER NOT NULL DEFAULT 0,
                    remote_write_allowed INTEGER NOT NULL DEFAULT 0
                );
                ",
        )
        .map_err(|error| {
            AxonError::memory_persistence(format!("Memory SQLite schema 初始化失败: {error}"))
        })?;
    transaction
        .execute_batch(
            r"
                CREATE INDEX IF NOT EXISTS idx_memory_records_active_score
                    ON memory_records(archived_at_ms, last_active_at_ms, confidence_basis_points);
                CREATE INDEX IF NOT EXISTS idx_memory_records_ttl
                    ON memory_records(ttl_expires_at_ms);
                CREATE INDEX IF NOT EXISTS idx_memory_records_scope
                    ON memory_records(repo_ref, namespace_ref, archived_at_ms);
                CREATE INDEX IF NOT EXISTS idx_memory_records_personal_scope
                    ON memory_records(user_ref, namespace_ref, state, archived_at_ms, ttl_expires_at_ms, updated_at_ms, memory_id);
                CREATE INDEX IF NOT EXISTS idx_memory_records_active_content_ref
                    ON memory_records(TRIM(content_ref), archived_at_ms);
                CREATE INDEX IF NOT EXISTS idx_memory_records_recallable_probe
                    ON memory_records(state, archived_at_ms, ttl_expires_at_ms, updated_at_ms, memory_id);
                CREATE INDEX IF NOT EXISTS idx_memory_records_kind_timeline
                    ON memory_records(memory_kind, updated_at_ms DESC, memory_id ASC);
                CREATE INDEX IF NOT EXISTS idx_memory_records_scope_kind_timeline
                    ON memory_records(namespace_ref, memory_kind, updated_at_ms DESC, memory_id ASC);
                ",
        )
        .map_err(|error| {
            AxonError::memory_persistence(format!("Memory SQLite 索引初始化失败: {error}"))
        })?;
    ensure_record_sample_columns(&transaction)?;
    crate::store_supersession::initialize_supersession_schema(&transaction)?;
    crate::store_thread::initialize_thread_schema(&transaction)?;
    transaction
        .pragma_update(None, "user_version", MEMORY_SQLITE_SCHEMA_VERSION)
        .map_err(|error| {
            AxonError::memory_persistence(format!("Memory SQLite schema 版本写入失败: {error}"))
        })?;
    transaction.commit().map_err(|error| {
        AxonError::memory_persistence(format!("Memory SQLite schema 提交失败: {error}"))
    })
}

/// 归档缺少必需列的旧 `memory_records`，返回归档表名。
///
/// 旧库没有可信 `memory_kind` 来源，不能猜测填充；但既有记录属于用户数据，
/// 升级只重命名旧表并释放其索引名，绝不删除任何一行。
fn archive_incompatible_record_schema(connection: &Connection) -> AxonResult<Option<String>> {
    let columns = record_table_columns(connection)?;
    if columns.is_empty()
        || REQUIRED_MEMORY_RECORD_COLUMNS
            .iter()
            .all(|column| columns.contains(*column))
    {
        return Ok(None);
    }
    let legacy_table = format!("{LEGACY_MEMORY_RECORD_TABLE_PREFIX}{}", archiving_now_ms());
    connection
        .execute_batch(&format!(
            "ALTER TABLE memory_records RENAME TO \"{legacy_table}\""
        ))
        .map_err(|_| AxonError::memory_persistence("Memory SQLite 旧 schema 归档失败"))?;
    for index in table_index_names(connection, &legacy_table)? {
        connection
            .execute_batch(&format!("DROP INDEX IF EXISTS \"{index}\""))
            .map_err(|_| AxonError::memory_persistence("Memory SQLite 旧索引释放失败"))?;
    }
    Ok(Some(legacy_table))
}

pub(super) fn record_table_columns(connection: &Connection) -> AxonResult<BTreeSet<String>> {
    let mut statement = connection
        .prepare("PRAGMA table_info(memory_records)")
        .map_err(|_| AxonError::memory_persistence("Memory SQLite schema 探测失败"))?;
    statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|_| AxonError::memory_persistence("Memory SQLite schema 探测失败"))?
        .collect::<Result<BTreeSet<_>, _>>()
        .map_err(|_| AxonError::memory_persistence("Memory SQLite schema 探测失败"))
}

pub(super) fn table_index_names(connection: &Connection, table: &str) -> AxonResult<Vec<String>> {
    let mut statement = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = ?1")
        .map_err(|_| AxonError::memory_persistence("Memory SQLite 索引探测失败"))?;
    statement
        .query_map([table], |row| row.get::<_, String>(0))
        .map_err(|_| AxonError::memory_persistence("Memory SQLite 索引探测失败"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| AxonError::memory_persistence("Memory SQLite 索引探测失败"))
}

/// 列出升级时归档的旧记录表，用于向运维与界面显式提示。
pub(super) fn legacy_record_tables(connection: &Connection) -> AxonResult<Vec<String>> {
    let mut statement = connection
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE ?1 ORDER BY name ASC",
        )
        .map_err(|_| AxonError::memory_persistence("Memory SQLite 归档表探测失败"))?;
    statement
        .query_map([format!("{LEGACY_MEMORY_RECORD_TABLE_PREFIX}%")], |row| {
            row.get::<_, String>(0)
        })
        .map_err(|_| AxonError::memory_persistence("Memory SQLite 归档表探测失败"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| AxonError::memory_persistence("Memory SQLite 归档表探测失败"))
}

/// 归档表名使用的时间戳，单位毫秒；仅用于命名，不参与业务判定。
fn archiving_now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

pub(crate) fn open_connection(path: &Path) -> AxonResult<PooledConnection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|_| AxonError::memory_persistence("无法创建 Memory SQLite 目录"))?;
    }
    let created = fs::metadata(path)
        .and_then(|metadata| metadata.created())
        .ok();
    let pool = CONNECTION_POOL.get_or_init(|| Mutex::new(HashMap::new()));
    let reusable = created.and_then(|created| {
        pool.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(path)
            .and_then(|slots| {
                slots
                    .iter()
                    .position(|(stored, _)| *stored == created)
                    .map(|index| slots.swap_remove(index).1)
            })
    });
    let (connection, reused) = match reusable {
        Some(connection) => (connection, true),
        None => (
            Connection::open(path)
                .map_err(|_| AxonError::memory_persistence("无法打开 Memory SQLite 数据库"))?,
            false,
        ),
    };
    if !reused {
        // 连接级 PRAGMA 只在新建连接时设置一次；池化复用时全部跳过。
        connection
            .busy_timeout(Duration::from_millis(MEMORY_SQLITE_BUSY_TIMEOUT_MS))
            .map_err(|_| AxonError::memory_persistence("Memory SQLite busy timeout 配置失败"))?;
        // WAL 是数据库头部的持久属性：同一文件在进程内只需设置一次。
        // 每次连接都执行 `PRAGMA journal_mode=WAL` 会拿写锁，读路径也因此互相阻塞。
        if !is_wal_initialized(path) {
            let mut wal_ready = false;
            for attempt in 0..=MEMORY_SQLITE_WAL_INIT_RETRIES {
                if connection
                    .pragma_update(None, "journal_mode", "WAL")
                    .is_ok()
                    || connection
                        .pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))
                        .is_ok_and(|mode| mode.eq_ignore_ascii_case("wal"))
                {
                    wal_ready = true;
                    break;
                }
                if attempt < MEMORY_SQLITE_WAL_INIT_RETRIES {
                    thread::sleep(Duration::from_millis(MEMORY_SQLITE_WAL_INIT_BACKOFF_MS));
                }
            }
            if !wal_ready {
                return Err(AxonError::memory_persistence("Memory SQLite WAL 配置失败"));
            }
            mark_wal_initialized(path);
        }
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(|_| AxonError::memory_persistence("Memory SQLite 外键配置失败"))?;
        // WAL + NORMAL：进程崩溃时已提交事务不丢，省掉每次提交 fsync。
        // 需要断电级零丢失时设置 AXON_MEMORY_SQLITE_SYNC=FULL。
        let sync_mode = if env::var("AXON_MEMORY_SQLITE_SYNC").as_deref() == Ok("FULL") {
            "FULL"
        } else {
            "NORMAL"
        };
        connection
            .pragma_update(None, "synchronous", sync_mode)
            .map_err(|_| AxonError::memory_persistence("Memory SQLite synchronous 配置失败"))?;
    }
    Ok(PooledConnection {
        path: path.to_path_buf(),
        created,
        inner: Some(connection),
    })
}

type PooledConnectionSlot = (SystemTime, Connection);
type ConnectionPool = HashMap<PathBuf, Vec<PooledConnectionSlot>>;

static CONNECTION_POOL: OnceLock<Mutex<ConnectionPool>> = OnceLock::new();
static WAL_INITIALIZED: OnceLock<Mutex<HashMap<PathBuf, SystemTime>>> = OnceLock::new();

fn is_wal_initialized(path: &Path) -> bool {
    let Ok(created) = fs::metadata(path).and_then(|metadata| metadata.created()) else {
        return false;
    };
    let cache = WAL_INITIALIZED.get_or_init(|| Mutex::new(HashMap::new()));
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(path)
        .is_some_and(|stored| *stored == created)
}

fn mark_wal_initialized(path: &Path) {
    let Ok(created) = fs::metadata(path).and_then(|metadata| metadata.created()) else {
        return;
    };
    let cache = WAL_INITIALIZED.get_or_init(|| Mutex::new(HashMap::new()));
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(path.to_path_buf(), created);
}

/// 旧库补列：样本量计数属于后加字段，缺列时原地 ALTER，不重建表、不归档用户数据。
///
/// 这两列刻意不进 `REQUIRED_MEMORY_RECORD_COLUMNS`：那里缺失会触发整表归档重建，
/// 而计数对旧记录没有可信来源，只能补 0，用 ALTER 补列即可。
fn ensure_record_sample_columns(transaction: &Transaction<'_>) -> AxonResult<()> {
    let columns = record_table_columns(transaction)?;
    for column in ["success_count", "fail_count"] {
        if columns.contains(column) {
            continue;
        }
        transaction
            .execute_batch(&format!(
                "ALTER TABLE memory_records ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0"
            ))
            .map_err(|error| {
                AxonError::memory_persistence(format!("Memory SQLite 样本计数列迁移失败: {error}"))
            })?;
    }
    Ok(())
}
