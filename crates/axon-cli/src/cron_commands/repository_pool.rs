//! Cron SQLite 连接池与一次性引导缓存。

use std::{
    collections::HashMap,
    fs,
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use rusqlite::Connection;

const CRON_POOL_MAX_PER_PATH: usize = 16;
/// 进程内 cron 写入代数：每次归还有实际行变更的连接都递增，供活跃任务读缓存精确失效。
pub(super) static CRON_WRITE_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// 进程内复用的 cron 连接：只在自动提交状态下归还，避免把未提交事务带给下一个调用者。
pub(in crate::cron_commands) struct CronPooledConnection {
    pub(super) path: PathBuf,
    pub(super) created: Option<std::time::SystemTime>,
    pub(super) inner: Option<Connection>,
    pub(super) initial_changes: u64,
}

impl Deref for CronPooledConnection {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("cron SQLite 连接有效")
    }
}

impl DerefMut for CronPooledConnection {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("cron SQLite 连接有效")
    }
}

impl Drop for CronPooledConnection {
    fn drop(&mut self) {
        let Some(connection) = self.inner.take() else {
            return;
        };
        let (Some(created), true) = (self.created, connection.is_autocommit()) else {
            return;
        };
        if connection.total_changes() != self.initial_changes {
            CRON_WRITE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
        let pool = CRON_POOL.get_or_init(|| Mutex::new(HashMap::new()));
        let mut slots = pool.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = slots.entry(self.path.clone()).or_default();
        if entry.len() < CRON_POOL_MAX_PER_PATH {
            entry.push((created, connection));
        }
    }
}

pub(super) type CronPoolEntry = (std::time::SystemTime, Connection);
pub(super) type CronPool = HashMap<PathBuf, Vec<CronPoolEntry>>;

pub(super) static CRON_POOL: OnceLock<Mutex<CronPool>> = OnceLock::new();
pub(super) static CRON_INITIALIZED: OnceLock<Mutex<HashMap<PathBuf, std::time::SystemTime>>> =
    OnceLock::new();

pub(super) fn is_cron_initialized(path: &Path, created: Option<std::time::SystemTime>) -> bool {
    let Some(created) = created else {
        return false;
    };
    let cache = CRON_INITIALIZED.get_or_init(|| Mutex::new(HashMap::new()));
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(path)
        .is_some_and(|stored| *stored == created)
}

pub(super) fn mark_cron_initialized(path: &Path, created: Option<std::time::SystemTime>) {
    let Some(created) = created else {
        return;
    };
    let cache = CRON_INITIALIZED.get_or_init(|| Mutex::new(HashMap::new()));
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(path.to_path_buf(), created);
}

pub(super) fn created_at(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path)
        .and_then(|metadata| metadata.created())
        .ok()
}

pub(super) fn configure_connection(connection: &Connection) -> Result<(), String> {
    connection
        .execute_batch("PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")
        .map_err(super::db_error("配置 cron SQLite"))
}
