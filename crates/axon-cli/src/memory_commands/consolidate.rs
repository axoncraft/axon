use axon_agent_runtime::{MemoryConsolidationInput, MemoryConsolidationRuntime};
use clap::Args;
use serde_json::json;

use crate::{CliRunResult, OutputFormat, management_commands::cli_error};

use super::render::render_value;
use super::{MEMORY_STATUS_READY, MemoryCliContext, display_path, now_ms};

/// `axon memory consolidate` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemoryConsolidateCommand {
    /// 只预览，不修改卡片。
    #[arg(long)]
    pub dry_run: bool,
    /// 输出语义相似（cosine > 0.88）的合并建议簇（仅建议，不自动改写）。
    #[arg(long)]
    pub propose: bool,
}

pub(super) fn run_memory_consolidate(
    format: OutputFormat,
    context: &MemoryCliContext,
    command: &MemoryConsolidateCommand,
) -> CliRunResult {
    let runtime = MemoryConsolidationRuntime;
    let input = MemoryConsolidationInput {
        orchestrator: &context.orchestrator,
        now_ms: now_ms(),
    };
    let result = if command.dry_run {
        runtime.preview(&input)
    } else {
        runtime.consolidate(&input)
    };
    let sidecars_compacted = if command.dry_run {
        0
    } else {
        context.orchestrator.compact_all_libraries()
    };
    let merge_proposals = if command.propose {
        propose_similar_clusters(&context.orchestrator)
    } else {
        Vec::new()
    };
    match result {
        Ok(report) => render_value(
            format,
            &json!({
                "status": if command.dry_run { "memory_consolidation_dry_run" } else { MEMORY_STATUS_READY },
                "memoryDir": display_path(&context.orchestrator.config().memory_dir),
                "generatedAtMs": now_ms(),
                "ttlCleaned": report.ttl_cleaned,
                "sidecarsCompacted": sidecars_compacted,
                "lowActivityArchived": report.low_activity_archived,
                "autoMergedClusters": report.auto_merged_clusters,
                "autoMergedCards": report.auto_merged_cards,
                "graphLinksAdded": report.graph_links_added,
                "graphLinksRepointed": report.graph_links_repointed,
                "graphDanglingPruned": report.graph_dangling_pruned,
                "coactivationPromoted": report.coactivation_promoted,
                "activeRecords": report.active_records,
                "refOnly": report.ref_only,
                "remoteWriteAllowed": report.remote_write_allowed,
                "mergeProposals": merge_proposals,
                "explanations": report.explanations.iter().map(|e| json!({
                    "action": e.action,
                    "affectedRecords": e.affected_records,
                    "summary": e.summary,
                })).collect::<Vec<_>>(),
            }),
        ),
        Err(error) => cli_error(error.to_string()),
    }
}

fn propose_similar_clusters(hub: &axon_memory::MemoryHub) -> Vec<serde_json::Value> {
    let mut clusters = Vec::new();
    let vs = hub.vector_store();
    for lib in hub.all_libraries_including_registered() {
        let snap = lib.snapshot();
        let active: Vec<_> = snap
            .cards_by_path
            .values()
            .map(|e| &e.0)
            .filter(|c| !c.archived && !snap.is_superseded(c))
            .filter_map(|c| lib.vector_for_card(c, vs).map(|v| (c, v)))
            .collect();
        let mut used = vec![false; active.len()];
        for i in 0..active.len() {
            if used[i] {
                continue;
            }
            let mut group = vec![i];
            for j in (i + 1)..active.len() {
                if used[j] || active[i].1.len() != active[j].1.len() {
                    continue;
                }
                let dist = axon_memory::embedding::cosine_distance(&active[i].1, &active[j].1);
                if (1.0 - dist) > 0.88 {
                    group.push(j);
                    used[j] = true;
                }
            }
            if group.len() > 1 {
                used[i] = true;
                clusters.push(json!({
                    "cards": group.iter().map(|&idx| json!({
                        "memoryId": active[idx].0.card_id.to_string(),
                        "uri": active[idx].0.uri,
                        "summary": active[idx].0.summary,
                    })).collect::<Vec<_>>(),
                }));
            }
        }
    }
    clusters
}
