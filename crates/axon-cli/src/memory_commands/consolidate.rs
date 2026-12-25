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
                "activeRecords": report.active_records,
                "refOnly": report.ref_only,
                "remoteWriteAllowed": report.remote_write_allowed,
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
