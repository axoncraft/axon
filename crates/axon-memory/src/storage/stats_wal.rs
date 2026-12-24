//! 高频访问统计 WAL 与聚合（不频繁改写卡片 `.md`）。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use axon_domain::{AxonError, AxonResult};
use serde::{Deserialize, Serialize};

use crate::card::types::CardLiveStats;

/// 统计事件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageEventKind {
    /// 被检索召回。
    Recalled,
    /// 被注入上下文。
    Injected,
    /// 被模型 citation 显式引用。
    Cited,
    /// 命中过期/低质信号。
    Stale,
}

/// 兼容旧接口的事件枚举别名。
pub use UsageEventKind as MemoryUsageKind;

/// 单条使用事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryUsageEvent {
    /// 卡片 ID。
    pub memory_id: axon_domain::MemoryId,
    /// 事件类型。
    pub kind: MemoryUsageKind,
    /// 发生时间毫秒。
    pub occurred_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WalRecord {
    card_id: u64,
    delta_success: u32,
    delta_fail: u32,
    delta_cited: u32,
    last_active_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SignedFeedbackRecord {
    kind: String,
    card_id: u64,
    success_delta: i32,
    fail_delta: i32,
    last_active_ms: u64,
}

/// 统计累加器：内存哈希表 + 按库追加写 `stats-wal.jsonl`。
#[derive(Debug, Default)]
pub struct StatsWal {
    inner: Mutex<HashMap<PathBuf, HashMap<u64, CardLiveStats>>>,
}

static GLOBAL_STATS: OnceLock<StatsWal> = OnceLock::new();

/// 进程内全局统计表（跨 Personal 与各 Workspace 库共享同一查询入口）。
#[must_use]
pub fn global_stats() -> &'static StatsWal {
    GLOBAL_STATS.get_or_init(StatsWal::default)
}

impl StatsWal {
    /// 读取某卡当前统计。
    #[must_use]
    pub fn get(&self, library_root: &Path, card_id: u64) -> CardLiveStats {
        let _ = self.load_library(library_root);
        self.inner
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .get(library_root)
                    .and_then(|map| map.get(&card_id))
                    .copied()
            })
            .unwrap_or_default()
    }

    /// 对一批卡片 ID 应用使用事件并落 WAL。
    pub fn record_events(
        &self,
        library_root: &Path,
        events: &[MemoryUsageEvent],
    ) -> AxonResult<()> {
        if events.is_empty() {
            return Ok(());
        }
        self.load_library(library_root)?;
        let wal_path = library_root.join(".index").join("stats-wal.jsonl");
        if let Some(parent) = wal_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&wal_path)
            .map_err(|error| {
                AxonError::memory_persistence(format!("打开 stats WAL 失败: {error}"))
            })?;

        let mut guard = self
            .inner
            .lock()
            .map_err(|_| AxonError::memory_persistence("stats lock poisoned"))?;
        let map = guard.entry(library_root.to_path_buf()).or_default();
        for event in events {
            if event.memory_id.0 == 0 {
                continue;
            }
            let entry = map
                .entry(event.memory_id.0)
                .or_insert_with(CardLiveStats::default);
            let mut rec = WalRecord {
                card_id: event.memory_id.0,
                delta_success: 0,
                delta_fail: 0,
                delta_cited: 0,
                last_active_ms: event.occurred_at_ms,
            };
            match event.kind {
                UsageEventKind::Cited => {
                    entry.cited_count = entry.cited_count.saturating_add(1);
                    entry.success_count = entry.success_count.saturating_add(1);
                    rec.delta_cited = 1;
                    rec.delta_success = 1;
                    entry.last_active_ms = entry.last_active_ms.max(event.occurred_at_ms);
                }
                UsageEventKind::Stale => {
                    entry.fail_count = entry.fail_count.saturating_add(1);
                    rec.delta_fail = 1;
                }
                UsageEventKind::Recalled | UsageEventKind::Injected => {
                    entry.last_active_ms = entry.last_active_ms.max(event.occurred_at_ms);
                }
            }
            if let Ok(line) = serde_json::to_string(&rec) {
                let _ = writeln!(file, "{line}");
            }
        }
        Ok(())
    }

    /// 合并应用自治反馈统计（增减样本数并刷新活跃时间）。
    pub fn apply_feedback_delta(
        &self,
        library_root: &Path,
        card_id: u64,
        success_delta: i32,
        fail_delta: i32,
        now_ms: u64,
    ) -> AxonResult<()> {
        self.load_library(library_root)?;
        let wal_path = library_root.join(".index").join("stats-wal.jsonl");
        if let Some(parent) = wal_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&wal_path)
            .map_err(|error| {
                AxonError::memory_persistence(format!("打开 stats WAL 失败: {error}"))
            })?;
        let signed_rec = SignedFeedbackRecord {
            kind: "feedback".to_owned(),
            card_id,
            success_delta,
            fail_delta,
            last_active_ms: now_ms,
        };
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| AxonError::memory_persistence("stats lock poisoned"))?;
        let entry = guard
            .entry(library_root.to_path_buf())
            .or_default()
            .entry(card_id)
            .or_insert_with(CardLiveStats::default);
        if success_delta >= 0 {
            entry.success_count = entry.success_count.saturating_add(success_delta as u32);
        } else {
            entry.success_count = entry.success_count.saturating_sub((-success_delta) as u32);
        }
        if fail_delta >= 0 {
            entry.fail_count = entry.fail_count.saturating_add(fail_delta as u32);
        } else {
            entry.fail_count = entry.fail_count.saturating_sub((-fail_delta) as u32);
        }
        entry.last_active_ms = entry.last_active_ms.max(now_ms);
        drop(guard);
        if let Ok(line) = serde_json::to_string(&signed_rec) {
            let _ = writeln!(file, "{line}");
        }
        Ok(())
    }

    fn load_library(&self, library_root: &Path) -> AxonResult<()> {
        {
            let guard = self
                .inner
                .lock()
                .map_err(|_| AxonError::memory_persistence("stats lock poisoned"))?;
            if guard.contains_key(library_root) {
                return Ok(());
            }
        }
        let mut loaded: HashMap<u64, CardLiveStats> = HashMap::new();
        let wal_path = library_root.join(".index").join("stats-wal.jsonl");
        if let Ok(content) = fs::read_to_string(&wal_path) {
            for line in content.lines() {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
                    let card_id = value.get("card_id").and_then(|v| v.as_u64()).unwrap_or(0);
                    if card_id == 0 {
                        continue;
                    }
                    let entry = loaded.entry(card_id).or_default();
                    if value.get("kind").and_then(|v| v.as_str()) == Some("feedback") {
                        let s = value
                            .get("success_delta")
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0);
                        let f = value
                            .get("fail_delta")
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0);
                        entry.success_count = (i64::from(entry.success_count) + s).max(0) as u32;
                        entry.fail_count = (i64::from(entry.fail_count) + f).max(0) as u32;
                    } else {
                        let s = value
                            .get("delta_success")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0) as u32;
                        let f = value
                            .get("delta_fail")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0) as u32;
                        let c = value
                            .get("delta_cited")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0) as u32;
                        entry.success_count = entry.success_count.saturating_add(s);
                        entry.fail_count = entry.fail_count.saturating_add(f);
                        entry.cited_count = entry.cited_count.saturating_add(c);
                    }
                    if let Some(ts) = value.get("last_active_ms").and_then(|v| v.as_u64()) {
                        entry.last_active_ms = entry.last_active_ms.max(ts);
                    }
                }
            }
        }
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| AxonError::memory_persistence("stats lock poisoned"))?;
        guard.entry(library_root.to_path_buf()).or_insert(loaded);
        Ok(())
    }

    /// 清空指定库的统计缓存（供测试隔离使用）。
    pub fn reset_library(&self, library_root: &Path) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.remove(library_root);
        }
    }
}

/// 兼容 usage 事件的包装 store（不再写 SQLite，转发到全局 StatsWal）。
#[derive(Debug, Clone)]
pub struct MemoryUsageStore {
    library_root: PathBuf,
}

impl MemoryUsageStore {
    /// 绑定库根目录。
    #[must_use]
    pub fn for_library(library_root: impl Into<PathBuf>) -> Self {
        Self {
            library_root: library_root.into(),
        }
    }

    /// 记录事件。
    pub fn record_events(&self, events: &[MemoryUsageEvent]) -> AxonResult<()> {
        global_stats().record_events(&self.library_root, events)
    }
}
