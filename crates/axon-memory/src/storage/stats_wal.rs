//! 高频访问统计增量与 append-only `telemetry/stats-wal.jsonl`（与 `.index/` 解耦，不修改卡片 `.md`）。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use arc_swap::ArcSwap;
use axon_domain::{AxonError, AxonResult};
use serde::{Deserialize, Serialize};

use crate::card::types::CardLiveStats;
use crate::storage::fs_atomic::{FileWriteLock, atomic_write_bytes};
use crate::storage::stats_wal_io::{
    apply_wal_text, ensure_wal_migrated, merge_delta_map, replay_wal_range_io, wal_path_for,
};

/// 统计事件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageEventKind {
    /// 被检索召回（仅计曝光，不刷新活跃时间）。
    Recalled,
    /// 被注入上下文（仅计曝光，不刷新活跃时间）。
    Injected,
    /// 被模型 citation 显式引用（刷新活跃时间并清零未引用连击）。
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

/// 带符号增量统计（避免负向反馈在合并基线前被提前截断为 0）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SignedStatsDelta {
    /// 曝光/召回增量。
    pub recall_delta: i64,
    /// 正向采纳增量。
    pub success_delta: i64,
    /// 负向踩坑增量。
    pub fail_delta: i64,
    /// 被引用增量。
    pub cited_delta: i64,
    /// 置信度偏移增量（basis points）。
    pub confidence_delta_bp: i32,
    /// 重要度偏移增量（basis points）。
    pub importance_delta_bp: i32,
    /// 连续未引用曝光增量。
    pub unreferenced_delta: i32,
    /// 若本窗口内发生过 cited 或正反馈，则清零基线上的 `unreferenced_streak`。
    pub reset_unreferenced: bool,
    /// 最近有效活跃时间（仅 cited / 正反馈写入）。
    pub last_active_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WalRecord {
    card_id: u64,
    #[serde(default)]
    delta_recall: u32,
    #[serde(default)]
    delta_success: u32,
    #[serde(default)]
    delta_fail: u32,
    #[serde(default)]
    delta_cited: u32,
    #[serde(default)]
    unreferenced_delta: i32,
    #[serde(default)]
    reset_unreferenced: bool,
    last_active_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SignedFeedbackRecord {
    kind: String,
    card_id: u64,
    success_delta: i32,
    fail_delta: i32,
    #[serde(default)]
    confidence_delta_bp: i32,
    #[serde(default)]
    importance_delta_bp: i32,
    last_active_ms: u64,
}

#[derive(Debug, Clone, Default)]
struct LiveWalSnapshot {
    base_watermark: u64,
    replayed_file_len: u64,
    last_probe_ms: u64,
    loaded: bool,
    deltas: HashMap<u64, SignedStatsDelta>,
}

#[derive(Debug)]
struct LibraryWalHandle {
    snapshot: ArcSwap<LiveWalSnapshot>,
    sync_lock: Mutex<()>,
}

impl Default for LibraryWalHandle {
    fn default() -> Self {
        Self {
            snapshot: ArcSwap::from_pointee(LiveWalSnapshot::default()),
            sync_lock: Mutex::new(()),
        }
    }
}

/// 统计累加器：内存无锁快照表 + 按库追加写 `telemetry/stats-wal.jsonl`。
#[derive(Debug, Default)]
pub struct StatsWal {
    inner: RwLock<HashMap<PathBuf, Arc<LibraryWalHandle>>>,
}

impl StatsWal {
    fn state_handle(&self, library_root: &Path) -> Arc<LibraryWalHandle> {
        if let Ok(outer) = self.inner.read()
            && let Some(existing) = outer.get(library_root)
        {
            return Arc::clone(existing);
        }
        let mut outer = match self.inner.write() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(existing) = outer.get(library_root) {
            return Arc::clone(existing);
        }
        let created = Arc::new(LibraryWalHandle::default());
        outer.insert(library_root.to_path_buf(), Arc::clone(&created));
        created
    }
}

static GLOBAL_STATS: OnceLock<StatsWal> = OnceLock::new();

/// 进程内全局统计表（跨 Personal 与各 Workspace 库共享同一查询入口）。
#[must_use]
pub fn global_stats() -> &'static StatsWal {
    GLOBAL_STATS.get_or_init(StatsWal::default)
}

/// 读取 `CURRENT` 记录的 `wal_offset`（若尚无代际则为 0）。
#[must_use]
pub fn current_wal_offset(library_root: &Path) -> u64 {
    let Ok(raw) = fs::read_to_string(library_root.join(".index").join("CURRENT")) else {
        return 0;
    };
    parse_current_line(&raw).map_or(0, |(_, offset)| offset)
}

/// 解析 `CURRENT` 内容：支持 `"gen-xxx\n"` 与 `"gen-xxx <wal_offset>\n"`。
#[must_use]
pub fn parse_current_line(raw: &str) -> Option<(String, u64)> {
    let mut parts = raw.split_whitespace();
    let gen_name = parts.next()?.to_owned();
    if !gen_name.starts_with("gen-") || gen_name.contains('/') || gen_name.contains('\\') {
        return None;
    }
    let offset = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    Some((gen_name, offset))
}

/// 把 `CardStats` 基线与带符号 `SignedStatsDelta` 增量合并为完整的卡片实时统计。
#[must_use]
pub fn merge_card_stats(
    base: Option<axon_memory_mmap::layout::CardStats>,
    delta: SignedStatsDelta,
    updated_at_ms: u64,
) -> CardLiveStats {
    let b = base.unwrap_or_default();
    let recall = (i64::from(b.access_count) + delta.recall_delta).max(0) as u32;
    let success = (i64::from(b.useful_count) + delta.success_delta).max(0) as u32;
    let fail = (i64::from(b.fail_count) + delta.fail_delta).max(0) as u32;
    let cited = (i64::from(b.cited_count) + delta.cited_delta).max(0) as u32;
    let conf_off = (i32::from(b.confidence_offset_bp) + delta.confidence_delta_bp)
        .clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let imp_off = (i32::from(b.importance_offset_bp) + delta.importance_delta_bp)
        .clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let base_streak = if delta.reset_unreferenced {
        0
    } else {
        i32::from(b.unreferenced_streak)
    };
    let unreferenced_streak =
        (base_streak + delta.unreferenced_delta).clamp(0, i32::from(u16::MAX)) as u16;
    CardLiveStats {
        last_active_ms: updated_at_ms
            .max(b.last_active_ms)
            .max(delta.last_active_ms),
        recall_count: recall,
        success_count: success,
        fail_count: fail,
        cited_count: cited,
        confidence_offset_bp: conf_off,
        importance_offset_bp: imp_off,
        unreferenced_streak,
    }
}

fn wal_file_len(library_root: &Path) -> u64 {
    ensure_wal_migrated(library_root);
    fs::metadata(wal_path_for(library_root))
        .map(|m| m.len())
        .unwrap_or(0)
}

/// 重放指定字节区间 `[from_offset, to_offset)` 内的 WAL 记录为带符号增量映射。
#[must_use]
pub fn replay_wal_range(
    library_root: &Path,
    from_offset: u64,
    to_offset: u64,
) -> HashMap<u64, SignedStatsDelta> {
    replay_wal_range_io(library_root, from_offset, to_offset)
}

impl StatsWal {
    fn sync_state_locked(
        &self,
        handle: &LibraryWalHandle,
        library_root: &Path,
        base_watermark: u64,
        force_probe: bool,
    ) -> LiveWalSnapshot {
        let now = crate::now_unix_ms();
        let current = handle.snapshot.load_full();
        if !force_probe
            && current.loaded
            && current.base_watermark == base_watermark
            && now.saturating_sub(current.last_probe_ms) < 2_000
        {
            return (*current).clone();
        }
        let file_len = wal_file_len(library_root);
        let effective_base = if base_watermark > file_len {
            0
        } else {
            base_watermark
        };
        let next = if !current.loaded
            || current.base_watermark != effective_base
            || current.replayed_file_len > file_len
        {
            LiveWalSnapshot {
                base_watermark: effective_base,
                replayed_file_len: file_len,
                last_probe_ms: now,
                loaded: true,
                deltas: replay_wal_range(library_root, effective_base, file_len),
            }
        } else if file_len > current.replayed_file_len {
            let more = replay_wal_range(library_root, current.replayed_file_len, file_len);
            let mut deltas = current.deltas.clone();
            merge_delta_map(&mut deltas, &more);
            LiveWalSnapshot {
                base_watermark: effective_base,
                replayed_file_len: file_len,
                last_probe_ms: now,
                loaded: true,
                deltas,
            }
        } else {
            let mut updated = (*current).clone();
            updated.last_probe_ms = now;
            updated
        };
        handle.snapshot.store(Arc::new(next.clone()));
        next
    }

    /// 检索打分路径专用：无锁读取 `ArcSwap` 快照，热路径 0 锁 0 syscall。
    pub(crate) fn with_live_deltas<R>(
        &self,
        library_root: &Path,
        base_watermark: u64,
        f: impl FnOnce(&HashMap<u64, SignedStatsDelta>) -> R,
    ) -> R {
        let handle = self.state_handle(library_root);
        let now = crate::now_unix_ms();
        let fast = handle.snapshot.load_full();
        if fast.loaded
            && fast.base_watermark == base_watermark
            && now.saturating_sub(fast.last_probe_ms) < 2_000
        {
            return f(&fast.deltas);
        }
        if let Ok(_guard) = handle.sync_lock.lock() {
            let _ = self.sync_state_locked(&handle, library_root, base_watermark, false);
        }
        let fresh = handle.snapshot.load_full();
        f(&fresh.deltas)
    }

    /// 读取某卡在 `wal_offset` 之后的增量统计（完整统计请用 `merged`）。
    #[must_use]
    pub fn get(&self, library_root: &Path, card_id: u64) -> CardLiveStats {
        self.merged(library_root, card_id, None)
    }

    /// 读取合并基线后的完整统计（若调用方未传基线则返回增量）。
    #[must_use]
    pub fn merged(
        &self,
        library_root: &Path,
        card_id: u64,
        base: Option<axon_memory_mmap::layout::CardStats>,
    ) -> CardLiveStats {
        let delta = self.delta_only(library_root, card_id);
        merge_card_stats(base, delta, 0)
    }

    pub(crate) fn delta_only(&self, library_root: &Path, card_id: u64) -> SignedStatsDelta {
        self.with_live_deltas(library_root, current_wal_offset(library_root), |m| {
            m.get(&card_id).copied().unwrap_or_default()
        })
    }

    /// 一次性读取当前增量快照（非热路径管理接口使用）。
    pub fn delta_snapshot(&self, library_root: &Path) -> HashMap<u64, SignedStatsDelta> {
        self.with_live_deltas(library_root, current_wal_offset(library_root), |m| {
            m.clone()
        })
    }

    /// 对一批卡片 ID 应用使用事件并落 WAL（曝光不刷新 `last_active_ms`）。
    pub fn record_events(
        &self,
        library_root: &Path,
        events: &[MemoryUsageEvent],
    ) -> AxonResult<()> {
        if events.is_empty() {
            return Ok(());
        }
        ensure_wal_migrated(library_root);
        let wal_path = wal_path_for(library_root);
        let handle = self.state_handle(library_root);
        let _sync_guard = handle
            .sync_lock
            .lock()
            .map_err(|_| AxonError::memory_persistence("stats lock poisoned"))?;
        let _file_lock = FileWriteLock::acquire(&library_root.join(".index"), "stats-wal")?;
        let base = current_wal_offset(library_root);
        let mut next = self.sync_state_locked(&handle, library_root, base, true);
        let mut file = open_wal_append(&wal_path)?;
        for event in events {
            if event.memory_id.0 == 0 {
                continue;
            }
            let entry = next.deltas.entry(event.memory_id.0).or_default();
            let mut rec = WalRecord {
                card_id: event.memory_id.0,
                delta_recall: 0,
                delta_success: 0,
                delta_fail: 0,
                delta_cited: 0,
                unreferenced_delta: 0,
                reset_unreferenced: false,
                last_active_ms: 0,
            };
            match event.kind {
                UsageEventKind::Cited => {
                    entry.cited_delta += 1;
                    entry.reset_unreferenced = true;
                    entry.unreferenced_delta = 0;
                    entry.last_active_ms = entry.last_active_ms.max(event.occurred_at_ms);
                    rec.delta_cited = 1;
                    rec.reset_unreferenced = true;
                    rec.last_active_ms = event.occurred_at_ms;
                }
                UsageEventKind::Stale => {
                    entry.fail_delta += 1;
                    rec.delta_fail = 1;
                }
                UsageEventKind::Recalled | UsageEventKind::Injected => {
                    entry.recall_delta += 1;
                    entry.unreferenced_delta = entry.unreferenced_delta.saturating_add(1);
                    rec.delta_recall = 1;
                    rec.unreferenced_delta = 1;
                }
            }
            if let Ok(line) = serde_json::to_string(&rec) {
                let _ = writeln!(file, "{line}");
            }
        }
        file.flush().map_err(|error| {
            AxonError::memory_persistence(format!("flush stats WAL 失败: {error}"))
        })?;
        next.replayed_file_len = file
            .metadata()
            .map(|m| m.len())
            .unwrap_or(next.replayed_file_len);
        next.last_probe_ms = crate::now_unix_ms();
        handle.snapshot.store(Arc::new(next));
        Ok(())
    }

    /// 合并应用自治反馈统计（含置信度/重要度偏移 delta）。
    pub fn apply_feedback_delta(
        &self,
        library_root: &Path,
        card_id: u64,
        success_delta: i32,
        fail_delta: i32,
        now_ms: u64,
    ) -> AxonResult<()> {
        self.apply_feedback_delta_with_scores(
            library_root,
            card_id,
            success_delta,
            fail_delta,
            0,
            0,
            now_ms,
        )
    }

    /// 完整自治反馈落账（同时持久化 success/fail 与 confidence/importance 偏移）。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_feedback_delta_with_scores(
        &self,
        library_root: &Path,
        card_id: u64,
        success_delta: i32,
        fail_delta: i32,
        confidence_delta_bp: i32,
        importance_delta_bp: i32,
        now_ms: u64,
    ) -> AxonResult<()> {
        ensure_wal_migrated(library_root);
        let wal_path = wal_path_for(library_root);
        let handle = self.state_handle(library_root);
        let _sync_guard = handle
            .sync_lock
            .lock()
            .map_err(|_| AxonError::memory_persistence("stats lock poisoned"))?;
        let _file_lock = FileWriteLock::acquire(&library_root.join(".index"), "stats-wal")?;
        let base = current_wal_offset(library_root);
        let mut next = self.sync_state_locked(&handle, library_root, base, true);
        let mut file = open_wal_append(&wal_path)?;
        let signed_rec = SignedFeedbackRecord {
            kind: "feedback".to_owned(),
            card_id,
            success_delta,
            fail_delta,
            confidence_delta_bp,
            importance_delta_bp,
            last_active_ms: if success_delta > 0 { now_ms } else { 0 },
        };
        if let Ok(line) = serde_json::to_string(&signed_rec) {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
        next.replayed_file_len = file
            .metadata()
            .map(|m| m.len())
            .unwrap_or(next.replayed_file_len);
        next.last_probe_ms = crate::now_unix_ms();
        let entry = next.deltas.entry(card_id).or_default();
        entry.success_delta += i64::from(success_delta);
        entry.fail_delta += i64::from(fail_delta);
        entry.confidence_delta_bp = entry
            .confidence_delta_bp
            .saturating_add(confidence_delta_bp);
        entry.importance_delta_bp = entry
            .importance_delta_bp
            .saturating_add(importance_delta_bp);
        if success_delta > 0 {
            entry.reset_unreferenced = true;
            entry.unreferenced_delta = 0;
            entry.last_active_ms = entry.last_active_ms.max(now_ms);
        }
        handle.snapshot.store(Arc::new(next));
        Ok(())
    }

    pub(crate) fn truncate_consumed_wal_after_publish(
        &self,
        library_root: &Path,
        gen_id: &str,
        consumed_offset: u64,
    ) -> AxonResult<u64> {
        ensure_wal_migrated(library_root);
        let wal_path = wal_path_for(library_root);
        let index_dir = library_root.join(".index");
        let handle = self.state_handle(library_root);
        let _sync_guard = handle
            .sync_lock
            .lock()
            .map_err(|_| AxonError::memory_persistence("stats lock poisoned"))?;
        let _file_lock = FileWriteLock::acquire(&index_dir, "stats-wal")?;
        let tail = if let Ok(mut f) = fs::File::open(&wal_path) {
            let file_len = f.metadata().map_or(0, |m| m.len());
            let start = consumed_offset.min(file_len);
            let mut buf = vec![0_u8; (file_len - start) as usize];
            if !buf.is_empty() && f.seek(SeekFrom::Start(start)).is_ok() {
                let _ = f.read_exact(&mut buf);
            }
            buf
        } else {
            Vec::new()
        };
        if tail.len() as u64 >= consumed_offset && consumed_offset > 0 {
            return Ok(consumed_offset);
        }
        let mut truncated = false;
        for attempt in 0..8_u32 {
            match atomic_write_bytes(&wal_path, &tail) {
                Ok(()) => {
                    truncated = true;
                    break;
                }
                Err(err) if attempt < 7 => {
                    let msg = err.to_string();
                    if msg.contains("Permission denied")
                        || msg.contains("os error 32")
                        || msg.contains("os error 5")
                        || msg.contains("being used by another process")
                    {
                        std::thread::sleep(std::time::Duration::from_millis(15));
                        continue;
                    }
                    return Ok(consumed_offset);
                }
                Err(_) => return Ok(consumed_offset),
            }
        }
        if !truncated {
            return Ok(consumed_offset);
        }
        atomic_write_bytes(
            &index_dir.join("CURRENT"),
            format!("gen-{gen_id} 0\n").as_bytes(),
        )?;
        let mut deltas = HashMap::new();
        if let Ok(text) = std::str::from_utf8(&tail) {
            apply_wal_text(text, &mut deltas);
        }
        handle.snapshot.store(Arc::new(LiveWalSnapshot {
            base_watermark: 0,
            replayed_file_len: tail.len() as u64,
            last_probe_ms: crate::now_unix_ms(),
            loaded: true,
            deltas,
        }));
        Ok(0)
    }

    /// 清空指定库的统计缓存。
    pub fn reset_library(&self, library_root: &Path) {
        if let Ok(mut guard) = self.inner.write() {
            guard.remove(library_root);
        }
    }
}

fn open_wal_append(wal_path: &Path) -> AxonResult<fs::File> {
    if let Some(parent) = wal_path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            AxonError::memory_persistence(format!("创建 WAL 目录失败: {error}"))
        })?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(wal_path)
        .map_err(|error| AxonError::memory_persistence(format!("打开 stats WAL 失败: {error}")))
}

/// 兼容 usage 事件的包装 store（转发到全局 `StatsWal`）。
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
