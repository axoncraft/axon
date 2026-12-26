//! Hebbian 共现遥测层：持久化于 `telemetry/coactivation.json`（与 `.index/` 解耦，不改 `.md` Prompt Cache）。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use axon_domain::AxonResult;
use serde::{Deserialize, Serialize};

use crate::storage::fs_atomic::{FileWriteLock, atomic_write_bytes};

const MAX_COACTIVATION_PAIRS: usize = 4_096;
const MAX_COACTIVATION_CARDS_PER_TURN: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CoactivationEntry {
    pub(crate) a: u64,
    pub(crate) b: u64,
    pub(crate) count: u32,
    pub(crate) last_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CoactivationFile {
    #[serde(default)]
    pairs: Vec<CoactivationEntry>,
}

/// `telemetry/coactivation.json` 的权威路径。
#[must_use]
pub fn coactivation_path_for(library_root: &Path) -> PathBuf {
    library_root.join("telemetry").join("coactivation.json")
}

fn load_file(library_root: &Path) -> CoactivationFile {
    let Ok(bytes) = fs::read(coactivation_path_for(library_root)) else {
        return CoactivationFile::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn save_file(library_root: &Path, mut file: CoactivationFile) -> AxonResult<()> {
    if file.pairs.len() > MAX_COACTIVATION_PAIRS {
        file.pairs.sort_unstable_by(|x, y| {
            y.count
                .cmp(&x.count)
                .then_with(|| y.last_ms.cmp(&x.last_ms))
        });
        file.pairs.truncate(MAX_COACTIVATION_PAIRS);
    }
    let bytes = serde_json::to_vec(&file).map_err(|e| {
        axon_domain::AxonError::memory_persistence(format!("序列化 coactivation 失败: {e}"))
    })?;
    atomic_write_bytes(&coactivation_path_for(library_root), &bytes)
}

/// 记录本轮同时被采纳的同库卡片共现关系（规范化 `a < b`，上限每轮前 8 张两两加 1）。
pub fn record_coactivations(
    library_root: &Path,
    card_ids: &[u64],
    now_ms: u64,
) -> AxonResult<usize> {
    let mut ids: Vec<u64> = card_ids.iter().copied().filter(|id| *id > 0).collect();
    ids.sort_unstable();
    ids.dedup();
    ids.truncate(MAX_COACTIVATION_CARDS_PER_TURN);
    if ids.len() < 2 {
        return Ok(0);
    }
    let _guard = FileWriteLock::acquire(&library_root.join(".index"), "coact")?;
    let mut file = load_file(library_root);
    let mut index: HashMap<(u64, u64), usize> = file
        .pairs
        .iter()
        .enumerate()
        .map(|(i, e)| ((e.a, e.b), i))
        .collect();
    let mut recorded = 0_usize;
    for i in 0..ids.len() {
        for j in (i + 1)..ids.len() {
            let key = (ids[i], ids[j]);
            if let Some(&pos) = index.get(&key) {
                let entry = &mut file.pairs[pos];
                entry.count = entry.count.saturating_add(1);
                entry.last_ms = entry.last_ms.max(now_ms);
            } else {
                index.insert(key, file.pairs.len());
                file.pairs.push(CoactivationEntry {
                    a: key.0,
                    b: key.1,
                    count: 1,
                    last_ms: now_ms,
                });
            }
            recorded += 1;
        }
    }
    save_file(library_root, file)?;
    Ok(recorded)
}

/// 读取达到最小共现次数的 `(a, b, count)` 关系列表。
#[must_use]
pub fn load_coactivation_edges(library_root: &Path, min_count: u32) -> Vec<(u64, u64, u32)> {
    load_file(library_root)
        .pairs
        .into_iter()
        .filter(|e| e.count >= min_count)
        .map(|e| (e.a, e.b, e.count))
        .collect()
}

/// 清理超过 `max_idle_ms` 未共现且 `count < 3` 的冷共现边。
pub fn decay_and_prune_coactivations(
    library_root: &Path,
    now_ms: u64,
    max_idle_ms: u64,
) -> AxonResult<usize> {
    let _guard = FileWriteLock::acquire(&library_root.join(".index"), "coact")?;
    let mut file = load_file(library_root);
    let before = file.pairs.len();
    file.pairs
        .retain(|e| e.count >= 3 || now_ms.saturating_sub(e.last_ms) <= max_idle_ms);
    let pruned = before.saturating_sub(file.pairs.len());
    if pruned > 0 {
        save_file(library_root, file)?;
    }
    Ok(pruned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_loads_and_prunes_coactivations() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let now = 1_800_000_000_000_u64;
        assert_eq!(record_coactivations(root, &[10, 2, 10], now).unwrap(), 1);
        assert_eq!(record_coactivations(root, &[2, 10], now + 10).unwrap(), 1);
        assert_eq!(load_coactivation_edges(root, 2), vec![(2, 10, 2)]);
        assert!(load_coactivation_edges(root, 3).is_empty());

        let pruned =
            decay_and_prune_coactivations(root, now + 40 * 86_400_000, 30 * 86_400_000).unwrap();
        assert_eq!(pruned, 1);
        assert!(load_coactivation_edges(root, 1).is_empty());
    }
}
