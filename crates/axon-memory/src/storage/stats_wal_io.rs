//! `telemetry/stats-wal.jsonl` 路径解析、旧路径自动迁移、`stats-snapshot.json` 基线落盘与 WAL 重放逻辑。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use axon_domain::AxonResult;
use serde::{Deserialize, Serialize};

use crate::card::types::CardLiveStats;
use crate::storage::fs_atomic::atomic_write_bytes;
use crate::storage::stats_wal::SignedStatsDelta;

/// 单卡在 `telemetry/stats-snapshot.json` 中的可持久化统计快照。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsSnapshotEntry {
    /// 卡片内容哈希（用于重建时核验统计继承）。
    pub content_xxh3: u64,
    /// 最近有效活跃时间（毫秒）。
    pub last_active_ms: u64,
    /// 累计曝光/召回次数。
    pub recall_count: u32,
    /// 正向采纳次数。
    pub success_count: u32,
    /// 负向踩坑次数。
    pub fail_count: u32,
    /// 被显式引用次数。
    pub cited_count: u32,
    /// 自治反馈置信度偏移（basis points）。
    #[serde(default)]
    pub confidence_offset_bp: i16,
    /// 自治反馈重要度偏移（basis points）。
    #[serde(default)]
    pub importance_offset_bp: i16,
    /// 连续曝光未被引用计数。
    #[serde(default)]
    pub unreferenced_streak: u16,
}

/// `telemetry/stats-wal.jsonl` 的权威路径。
#[must_use]
pub fn wal_path_for(library_root: &Path) -> PathBuf {
    library_root.join("telemetry").join("stats-wal.jsonl")
}

/// 旧版 `.index/stats-wal.jsonl` 兼容路径。
#[must_use]
pub fn legacy_wal_path_for(library_root: &Path) -> PathBuf {
    library_root.join(".index").join("stats-wal.jsonl")
}

/// `telemetry/stats-snapshot.json` 权威基线快照路径（删除 `.index/` 后可据此无损重建）。
#[must_use]
pub fn snapshot_path_for(library_root: &Path) -> PathBuf {
    library_root.join("telemetry").join("stats-snapshot.json")
}

/// 若新路径尚不存在但旧路径存在，则把旧 `.index/stats-wal.jsonl` 无损复制到 `telemetry/stats-wal.jsonl`。
pub fn ensure_wal_migrated(library_root: &Path) {
    let target = wal_path_for(library_root);
    if target.exists() {
        return;
    }
    let legacy = legacy_wal_path_for(library_root);
    if !legacy.is_file() {
        return;
    }
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::copy(&legacy, &target);
}

/// `telemetry/stats-snapshot.json` 文件结构（附带已合并到的 WAL 水位，避免删 `.index/` 后重复重放）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsSnapshotFile {
    /// 已包含在本快照中的 `stats-wal.jsonl` 字节水位。
    pub wal_offset: u64,
    /// 各卡片的统计快照。
    pub entries: BTreeMap<u64, StatsSnapshotEntry>,
}

/// 原子写入 `telemetry/stats-snapshot.json`。
pub fn save_stats_snapshot(
    library_root: &Path,
    wal_offset: u64,
    entries: &BTreeMap<u64, StatsSnapshotEntry>,
) -> AxonResult<()> {
    let payload = StatsSnapshotFile {
        wal_offset,
        entries: entries.clone(),
    };
    let bytes = serde_json::to_vec(&payload).map_err(|e| {
        axon_domain::AxonError::memory_persistence(format!("序列化 stats-snapshot 失败: {e}"))
    })?;
    atomic_write_bytes(&snapshot_path_for(library_root), &bytes)
}

/// 读取 `telemetry/stats-snapshot.json`（兼容旧版裸 map，缺失或损坏时返回空表）。
#[must_use]
pub fn load_stats_snapshot(library_root: &Path) -> StatsSnapshotFile {
    let Ok(raw) = fs::read(snapshot_path_for(library_root)) else {
        return StatsSnapshotFile::default();
    };
    if let Ok(file) = serde_json::from_slice::<StatsSnapshotFile>(&raw) {
        return file;
    }
    let entries =
        serde_json::from_slice::<BTreeMap<u64, StatsSnapshotEntry>>(&raw).unwrap_or_default();
    StatsSnapshotFile {
        wal_offset: 0,
        entries,
    }
}

/// 把快照条目转为 `CardLiveStats`。
#[must_use]
pub fn snapshot_entry_to_live(entry: &StatsSnapshotEntry) -> CardLiveStats {
    CardLiveStats {
        last_active_ms: entry.last_active_ms,
        recall_count: entry.recall_count,
        success_count: entry.success_count,
        fail_count: entry.fail_count,
        cited_count: entry.cited_count,
        confidence_offset_bp: entry.confidence_offset_bp,
        importance_offset_bp: entry.importance_offset_bp,
        unreferenced_streak: entry.unreferenced_streak,
    }
}

/// 解析 WAL JSONL 文本到带符号增量映射。
pub(crate) fn apply_wal_text(text: &str, map: &mut HashMap<u64, SignedStatsDelta>) {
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
            let cd = value
                .get("confidence_delta_bp")
                .and_then(|v| v.as_i64())
                .unwrap_or(0) as i32;
            let id = value
                .get("importance_delta_bp")
                .and_then(|v| v.as_i64())
                .unwrap_or(0) as i32;
            entry.success_delta += s;
            entry.fail_delta += f;
            entry.confidence_delta_bp = entry.confidence_delta_bp.saturating_add(cd);
            entry.importance_delta_bp = entry.importance_delta_bp.saturating_add(id);
            if s > 0 {
                entry.reset_unreferenced = true;
                entry.unreferenced_delta = 0;
                if let Some(ts) = value.get("last_active_ms").and_then(|v| v.as_u64()) {
                    entry.last_active_ms = entry.last_active_ms.max(ts);
                }
            }
        } else {
            let recall = value
                .get("delta_recall")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let s = value
                .get("delta_success")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let f = value
                .get("delta_fail")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let c = value
                .get("delta_cited")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            entry.recall_delta += recall;
            entry.success_delta += s;
            entry.fail_delta += f;
            entry.cited_delta += c;
            if c > 0
                || s > 0
                || value.get("reset_unreferenced").and_then(|v| v.as_bool()) == Some(true)
            {
                entry.reset_unreferenced = true;
                entry.unreferenced_delta = 0;
                if let Some(ts) = value.get("last_active_ms").and_then(|v| v.as_u64()) {
                    entry.last_active_ms = entry.last_active_ms.max(ts);
                }
            } else if recall > 0 {
                let ud = value
                    .get("unreferenced_delta")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(recall) as i32;
                entry.unreferenced_delta = entry.unreferenced_delta.saturating_add(ud);
            }
        }
    }
}

/// 合并带符号增量映射。
pub(crate) fn merge_delta_map(
    target: &mut HashMap<u64, SignedStatsDelta>,
    more: &HashMap<u64, SignedStatsDelta>,
) {
    for (&cid, delta) in more {
        let e = target.entry(cid).or_default();
        e.recall_delta += delta.recall_delta;
        e.success_delta += delta.success_delta;
        e.fail_delta += delta.fail_delta;
        e.cited_delta += delta.cited_delta;
        e.confidence_delta_bp = e
            .confidence_delta_bp
            .saturating_add(delta.confidence_delta_bp);
        e.importance_delta_bp = e
            .importance_delta_bp
            .saturating_add(delta.importance_delta_bp);
        if delta.reset_unreferenced {
            e.reset_unreferenced = true;
            e.unreferenced_delta = delta.unreferenced_delta;
        } else {
            e.unreferenced_delta = e
                .unreferenced_delta
                .saturating_add(delta.unreferenced_delta);
        }
        e.last_active_ms = e.last_active_ms.max(delta.last_active_ms);
    }
}

/// 重放指定字节区间 `[from_offset, to_offset)` 内的 WAL 记录为带符号增量映射。
#[must_use]
pub fn replay_wal_range_io(
    library_root: &Path,
    from_offset: u64,
    to_offset: u64,
) -> HashMap<u64, SignedStatsDelta> {
    let mut map = HashMap::new();
    ensure_wal_migrated(library_root);
    let wal_path = wal_path_for(library_root);
    let Ok(mut file) = fs::File::open(&wal_path) else {
        return map;
    };
    let file_len = file.metadata().map_or(0, |m| m.len());
    let effective_from = if from_offset > file_len {
        0
    } else {
        from_offset
    };
    let end = to_offset.min(file_len);
    let start = effective_from.min(end);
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
