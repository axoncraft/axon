//! 高频访问统计增量与 append-only `stats-wal.jsonl`（不修改卡片 `.md`，也不重写 WAL 历史字节）。
//!
//! 一致性模型：
//! - `stats.bin`（不可变代际内）存基线统计；`CURRENT` 指针文件记录 `wal_offset`，表示 `stats.bin` 已合并到的字节水位。
//! - 运行期新事件向 WAL 尾部追加并刷新文件缓冲；进程内 `deltas` 缓存 `[已合并水位..当前]` 的增量映射。
//! - 检索热路径通过 `with_live_deltas` 读取：仅当 WAL 文件长度较上次重放增长时重放新增后缀（O(增量)），
//!   并维护 `merged_watermark`（代际水位）+ `tail_deltas`（本进程已写但可能高于外部压水位的事件）防止外部压实推进 `CURRENT` 时重复计数或丢计数。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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
    #[serde(default)]
    delta_recall: u32,
    #[serde(default)]
    delta_success: u32,
    #[serde(default)]
    delta_fail: u32,
    #[serde(default)]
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

#[derive(Debug, Clone, Default)]
struct LibraryWalState {
    /// 当前内存 `deltas` 对应的代际水位。
    base_watermark: u64,
    /// 上次读取 WAL 文件尾部字节长度（用于增量追加新写入行）。
    replayed_file_len: u64,
    /// 上次跨进程 WAL 尾部长度探测时间（毫秒）。
    last_probe_ms: u64,
    loaded: bool,
    deltas: HashMap<u64, CardLiveStats>,
}

/// 统计累加器：内存增量表 + 按库追加写 `stats-wal.jsonl`。
#[derive(Debug, Default)]
pub struct StatsWal {
    inner: Mutex<HashMap<PathBuf, Arc<Mutex<LibraryWalState>>>>,
}

impl StatsWal {
    fn state_handle(&self, library_root: &Path) -> Arc<Mutex<LibraryWalState>> {
        let mut outer = match self.inner.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(existing) = outer.get(library_root) {
            return Arc::clone(existing);
        }
        let created = Arc::new(Mutex::new(LibraryWalState::default()));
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

/// 把 `CardStats` 基线与 `CardLiveStats` 增量合并为完整的卡片实时统计。
#[must_use]
pub fn merge_card_stats(
    base: Option<axon_memory_mmap::layout::CardStats>,
    delta: CardLiveStats,
    updated_at_ms: u64,
) -> CardLiveStats {
    let mut out = CardLiveStats {
        last_active_ms: updated_at_ms.max(delta.last_active_ms),
        recall_count: delta.recall_count,
        success_count: delta.success_count,
        fail_count: delta.fail_count,
        cited_count: delta.cited_count,
    };
    if let Some(b) = base {
        out.last_active_ms = out.last_active_ms.max(b.last_active_ms);
        out.recall_count = out.recall_count.saturating_add(b.access_count);
        out.cited_count = out.cited_count.saturating_add(b.cited_count);
        out.success_count = out.success_count.saturating_add(b.useful_count);
        out.fail_count = out.fail_count.saturating_add(b.fail_count);
    }
    out
}

fn wal_file_len(library_root: &Path) -> u64 {
    fs::metadata(wal_path_for(library_root))
        .map(|m| m.len())
        .unwrap_or(0)
}

/// 重放指定字节区间 `[from_offset, to_offset)` 内的 WAL 记录为卡片增量映射。
#[must_use]
pub fn replay_wal_range(
    library_root: &Path,
    from_offset: u64,
    to_offset: u64,
) -> HashMap<u64, CardLiveStats> {
    let mut map = HashMap::new();
    let wal_path = wal_path_for(library_root);
    let Ok(mut file) = fs::File::open(&wal_path) else {
        return map;
    };
    let file_len = file.metadata().map_or(0, |m| m.len());
    let end = to_offset.min(file_len);
    let start = from_offset.min(end);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return map;
    }
    let mut buf = vec![0_u8; (end - start) as usize];
    if file.read_exact(&mut buf).is_err() {
        return map;
    }
    let Ok(text) = std::str::from_utf8(&buf) else {
        return map;
    };
    apply_wal_text(text, &mut map);
    map
}

fn apply_wal_text(text: &str, map: &mut HashMap<u64, CardLiveStats>) {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let Some(card_id) = value.get("card_id").and_then(|v| v.as_u64()) else {
            continue;
        };
        let entry = map.entry(card_id).or_default();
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
            let recall = value
                .get("delta_recall")
                .and_then(|v| v.as_u64())
                .unwrap_or_else(|| {
                    if value
                        .get("delta_cited")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0)
                        > 0
                    {
                        1
                    } else {
                        0
                    }
                }) as u32;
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
            entry.recall_count = entry.recall_count.saturating_add(recall);
            entry.success_count = entry.success_count.saturating_add(s);
            entry.fail_count = entry.fail_count.saturating_add(f);
            entry.cited_count = entry.cited_count.saturating_add(c);
        }
        if let Some(ts) = value.get("last_active_ms").and_then(|v| v.as_u64()) {
            entry.last_active_ms = entry.last_active_ms.max(ts);
        }
    }
}

impl StatsWal {
    /// 以 `base_watermark` 为代际基线对齐内存增量表：仅重放 `[start..EOF]` 的新增字节后缀（O(增量)）。
    fn sync_state_locked(
        &self,
        state: &mut LibraryWalState,
        library_root: &Path,
        base_watermark: u64,
    ) {
        let now = crate::now_unix_ms();
        // 只有未加载、代际基线水位变化（压实推进）或距上次跨进程尾部探测超过 2s 时才触碰文件元数据；
        // 热路径查询在其余时间 0 syscall。
        if !state.loaded
            || state.base_watermark != base_watermark
            || now.saturating_sub(state.last_probe_ms) >= 2_000
        {
            let file_len = wal_file_len(library_root);
            if !state.loaded
                || state.base_watermark != base_watermark
                || state.replayed_file_len > file_len
            {
                state.deltas = replay_wal_range(library_root, base_watermark, file_len);
                state.base_watermark = base_watermark;
                state.replayed_file_len = file_len;
            } else if file_len > state.replayed_file_len {
                let more = replay_wal_range(library_root, state.replayed_file_len, file_len);
                merge_delta_map(&mut state.deltas, &more);
                state.replayed_file_len = file_len;
            }
            state.last_probe_ms = now;
            state.loaded = true;
        }
    }

    /// 检索打分路径专用：传入当前挂载代际的 `wal_offset`（`stats.bin` 已合并到的水位），零 HashMap 克隆直接借用引用。
    pub(crate) fn with_live_deltas<R>(
        &self,
        library_root: &Path,
        base_watermark: u64,
        f: impl FnOnce(&HashMap<u64, CardLiveStats>) -> R,
    ) -> R {
        let handle = self.state_handle(library_root);
        if let Ok(mut state) = handle.lock() {
            self.sync_state_locked(&mut state, library_root, base_watermark);
            return f(&state.deltas);
        }
        f(&HashMap::new())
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

    pub(crate) fn delta_only(&self, library_root: &Path, card_id: u64) -> CardLiveStats {
        self.with_live_deltas(library_root, current_wal_offset(library_root), |m| {
            m.get(&card_id).copied().unwrap_or_default()
        })
    }

    /// 一次性读取当前增量快照（非热路径管理接口使用）。
    pub fn delta_snapshot(&self, library_root: &Path) -> HashMap<u64, CardLiveStats> {
        self.with_live_deltas(library_root, current_wal_offset(library_root), |m| {
            m.clone()
        })
    }

    /// 对一批卡片 ID 应用使用事件并落 WAL（WAL 写入与内存增量在同一互斥锁内完成）。
    pub fn record_events(
        &self,
        library_root: &Path,
        events: &[MemoryUsageEvent],
    ) -> AxonResult<()> {
        if events.is_empty() {
            return Ok(());
        }
        let wal_path = wal_path_for(library_root);
        let handle = self.state_handle(library_root);
        let mut state = handle
            .lock()
            .map_err(|_| AxonError::memory_persistence("stats lock poisoned"))?;
        let base = current_wal_offset(library_root);
        self.sync_state_locked(&mut state, library_root, base);
        let mut file = open_wal_append(&wal_path)?;
        let mut written_bytes = 0_u64;
        let state = &mut *state;
        for event in events {
            if event.memory_id.0 == 0 {
                continue;
            }
            let entry = state.deltas.entry(event.memory_id.0).or_default();
            let mut rec = WalRecord {
                card_id: event.memory_id.0,
                delta_recall: 0,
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
                    entry.recall_count = entry.recall_count.saturating_add(1);
                    rec.delta_recall = 1;
                    entry.last_active_ms = entry.last_active_ms.max(event.occurred_at_ms);
                }
            }
            if let Ok(line) = serde_json::to_string(&rec) {
                written_bytes += line.len() as u64 + 1;
                let _ = writeln!(file, "{line}");
            }
        }
        file.flush().map_err(|error| {
            AxonError::memory_persistence(format!("flush stats WAL 失败: {error}"))
        })?;
        state.replayed_file_len = state.replayed_file_len.saturating_add(written_bytes);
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
        let wal_path = wal_path_for(library_root);
        let handle = self.state_handle(library_root);
        let mut state = handle
            .lock()
            .map_err(|_| AxonError::memory_persistence("stats lock poisoned"))?;
        let base = current_wal_offset(library_root);
        self.sync_state_locked(&mut state, library_root, base);
        let mut file = open_wal_append(&wal_path)?;
        let signed_rec = SignedFeedbackRecord {
            kind: "feedback".to_owned(),
            card_id,
            success_delta,
            fail_delta,
            last_active_ms: now_ms,
        };
        let mut written = 0_u64;
        if let Ok(line) = serde_json::to_string(&signed_rec) {
            written = line.len() as u64 + 1;
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
        let state = &mut *state;
        state.replayed_file_len = state.replayed_file_len.saturating_add(written);
        let entry = state.deltas.entry(card_id).or_default();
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
        Ok(())
    }

    /// 清空指定库的统计缓存（下次读取按当前 `CURRENT` 水位线重新加载）。
    pub fn reset_library(&self, library_root: &Path) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.remove(library_root);
        }
    }
}

fn merge_delta_map(target: &mut HashMap<u64, CardLiveStats>, more: &HashMap<u64, CardLiveStats>) {
    for (&cid, delta) in more {
        let e = target.entry(cid).or_default();
        e.recall_count = e.recall_count.saturating_add(delta.recall_count);
        e.success_count = e.success_count.saturating_add(delta.success_count);
        e.fail_count = e.fail_count.saturating_add(delta.fail_count);
        e.cited_count = e.cited_count.saturating_add(delta.cited_count);
        e.last_active_ms = e.last_active_ms.max(delta.last_active_ms);
    }
}

fn wal_path_for(library_root: &Path) -> PathBuf {
    library_root.join(".index").join("stats-wal.jsonl")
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

/// 兼容 usage 事件的包装 store（不写 SQLite，转发到全局 `StatsWal`）。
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
