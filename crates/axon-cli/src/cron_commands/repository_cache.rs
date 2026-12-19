//! 活跃 Cron 任务列表的读缓存（进程内写代数即时失效，外部进程 10ms 兜底）。

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use rusqlite::Connection;

use super::{
    CRON_BUSY_TIMEOUT_MS, CronJob, CronJobStatus, CronRepository, db_error, decode_job_row,
    pool::{CRON_WRITE_GENERATION, created_at},
};

const CRON_EXTERNAL_CHECK_INTERVAL: Duration = Duration::from_millis(10);

struct CronJobsCacheState {
    observer: Connection,
    created: Option<std::time::SystemTime>,
    data_version: i64,
    generation: u64,
    last_external_check: Instant,
    active_jobs: Vec<CronJob>,
}

static CRON_JOBS_CACHE: OnceLock<Mutex<HashMap<std::path::PathBuf, CronJobsCacheState>>> =
    OnceLock::new();

impl CronRepository {
    pub(super) fn jobs_uncached(&self, include_removed: bool) -> Result<Vec<CronJob>, String> {
        let connection = self.connection()?;
        let sql = if include_removed {
            "SELECT payload_json FROM cron_jobs ORDER BY created_at_ms, job_id"
        } else {
            "SELECT payload_json FROM cron_jobs WHERE status <> ?1 ORDER BY created_at_ms, job_id"
        };
        let mut statement = connection
            .prepare(sql)
            .map_err(db_error("读取 cron jobs"))?;
        let rows = if include_removed {
            statement.query_map([], decode_job_row)
        } else {
            statement.query_map([CronJobStatus::Removed.as_str()], decode_job_row)
        }
        .map_err(db_error("查询 cron jobs"))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error("解析 cron jobs"))
    }

    pub(super) fn cached_active_jobs(&self) -> Option<Vec<CronJob>> {
        let generation = CRON_WRITE_GENERATION.load(std::sync::atomic::Ordering::Acquire);
        let states = CRON_JOBS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = match guard.entry(self.path().to_path_buf()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let observer = Connection::open(self.path()).ok()?;
                let _ = observer.busy_timeout(Duration::from_millis(CRON_BUSY_TIMEOUT_MS));
                entry.insert(CronJobsCacheState {
                    observer,
                    created: created_at(self.path()),
                    data_version: -1,
                    generation: u64::MAX,
                    last_external_check: Instant::now()
                        .checked_sub(CRON_EXTERNAL_CHECK_INTERVAL)
                        .unwrap_or_else(Instant::now),
                    active_jobs: Vec::new(),
                })
            }
        };
        if state.generation != generation {
            state.generation = generation;
            state.active_jobs.clear();
        }
        if state.last_external_check.elapsed() >= CRON_EXTERNAL_CHECK_INTERVAL {
            let created = created_at(self.path());
            let version = state
                .observer
                .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
                .ok()?;
            state.last_external_check = Instant::now();
            if state.created != created || state.data_version != version {
                state.created = created;
                state.data_version = version;
                state.active_jobs.clear();
            }
        }
        if !state.active_jobs.is_empty() {
            return Some(state.active_jobs.clone());
        }
        drop(guard);
        let jobs = self.jobs_uncached(false).ok()?;
        let mut guard = states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = guard.get_mut(self.path()) {
            state.generation = CRON_WRITE_GENERATION.load(std::sync::atomic::Ordering::Acquire);
            state.active_jobs = jobs.clone();
        }
        Some(jobs)
    }
}
