//! Workspace 级 L0 锚点记忆快照：会话启动或换窗时加载一次并冻结，保住 Prompt Cache 命中率。

use std::path::Path;

use axon_config::AxonConfig;
use sha2::{Digest, Sha256};

use crate::card::types::MemoryCard;
use crate::hub::MemoryHub;
use crate::library::LibraryRuntime;
use crate::scope::resolve_workspace_location;

/// Workspace L0 锚点快照最大卡片数。
pub const WORKSPACE_MEMORY_SNAPSHOT_MAX_RECORDS: usize = 32;

/// Workspace 级稳定锚点记忆快照（在同一会话窗口内冻结，不随每轮对话抖动）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceMemorySnapshot {
    /// 稳定快照 ID。
    pub id: String,
    /// 内容修订号（由可见内容哈希派生）。
    pub revision: u64,
    /// 模型可见的稳定锚点事实行（按 `created_at_ms ASC, card_id ASC` 追加稳定排序）。
    pub context: Vec<String>,
}

/// 从当前 Workspace 的 `palace/` 与强锚点卡片（非归档、未被替代、非争议）生成确定性快照。
pub fn load_workspace_memory_snapshot(
    config_path: &Path,
    config: &AxonConfig,
    workspace_root: &Path,
) -> Result<WorkspaceMemorySnapshot, String> {
    let hub = MemoryHub::shared_for_config(config_path, config)?;
    let context = match resolve_workspace_location(workspace_root, &hub.axon_root) {
        Ok(location) => hub
            .workspace_libraries_for_namespace(&location.namespace_ref)
            .into_iter()
            .next()
            .map(|lib| {
                workspace_snapshot_lines_from_library(&lib, WORKSPACE_MEMORY_SNAPSHOT_MAX_RECORDS)
            })
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let revision = snapshot_revision(&context);
    Ok(WorkspaceMemorySnapshot {
        id: format!("wmem-{revision:016x}"),
        revision,
        context,
    })
}

fn workspace_snapshot_lines_from_library(lib: &LibraryRuntime, max_records: usize) -> Vec<String> {
    let mut lines = lib.palace_documents();
    let snap = lib.read_snapshot();
    let mut cards: Vec<&MemoryCard> = snap
        .cards_by_path
        .values()
        .map(|entry| &entry.0)
        .filter(|card| {
            !card.archived
                && card.confidence_bp >= 4_000
                && !snap.is_superseded(card)
                && (card.palace_anchor || !card.palace_loci.is_empty())
        })
        .collect();
    cards.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then_with(|| a.card_id.cmp(&b.card_id))
    });
    for card in cards.into_iter().take(max_records) {
        let summary = card.summary.trim();
        if summary.is_empty() {
            continue;
        }
        let title = card.title.trim();
        let line = if title.is_empty() || title == summary {
            summary.to_owned()
        } else {
            format!("{title}：{summary}")
        };
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    lines
}

fn snapshot_revision(context: &[String]) -> u64 {
    let mut digest = Sha256::new();
    for summary in context {
        digest.update(summary.len().to_le_bytes());
        digest.update(summary.as_bytes());
    }
    let bytes = digest.finalize();
    u64::from_le_bytes(bytes[..8].try_into().unwrap_or([1; 8])) | 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_revision_is_deterministic_and_nonzero() {
        let lines = vec![
            "架构：使用 JSON 日志".to_owned(),
            "规范：单文件上限 700 行".to_owned(),
        ];
        let rev_a = snapshot_revision(&lines);
        let rev_b = snapshot_revision(&lines);
        assert_eq!(rev_a, rev_b);
        assert_ne!(rev_a, 0);
    }
}
