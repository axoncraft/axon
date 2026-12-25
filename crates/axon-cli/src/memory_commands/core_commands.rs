use axon_config::AxonConfig;
use axon_memory::{MEMORY_DEFAULT_HALF_LIFE_DAYS, MemoryArchiveStatus, MemoryVisibility};
use clap::Args;
use serde_json::{Value, json};

use crate::{CliRunResult, management_commands::cli_error};

use super::render::{render_search_text, render_value};
use super::{
    MEMORY_STATUS_READY, MemoryCliContext, MemoryKindFilter, MemoryTypeFilter, OutputFormat,
    bounded_limit, display_path, now_ms, records_json,
};
use axon_memory::TimelineQuery;

/// `axon memory list` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemoryListCommand {
    /// 状态过滤（默认 active）。
    #[arg(long, value_enum)]
    pub kind: Option<MemoryKindFilter>,
    /// 稳定记忆类型过滤。
    #[arg(long = "memory-kind", value_enum)]
    pub memory_kind: Option<MemoryTypeFilter>,
    /// namespace 过滤。
    #[arg(long)]
    pub namespace: Option<String>,
    /// 返回数量上限。
    #[arg(long)]
    pub limit: Option<usize>,
}

/// `axon memory doctor` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemoryDoctorCommand {
    /// 是否执行后台维护（清理超期 `.trash/`）。
    #[arg(long)]
    pub repair: bool,
    /// 最大探测卡片数。
    #[arg(long)]
    pub max_probe_records: Option<usize>,
}

/// `axon memory search` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemorySearchCommand {
    /// 查询文本。
    pub query: String,
    /// 返回数量上限。
    #[arg(long)]
    pub limit: Option<usize>,
    /// 可选记忆类型过滤（逗号分隔）。
    #[arg(long = "memory-kind")]
    pub memory_kind: Option<String>,
    /// 可选 namespace 过滤。
    #[arg(long)]
    pub namespace: Option<String>,
    /// 可选图片：https URL、data:image base64 或本地图片路径。
    #[arg(long = "image", value_name = "URL_OR_PATH")]
    pub images: Vec<String>,
}

pub(super) fn run_memory_stats(format: OutputFormat, context: &MemoryCliContext) -> CliRunResult {
    let summary = context.orchestrator.aggregate_summary(
        MemoryArchiveStatus::All,
        None,
        MemoryVisibility::All,
    );
    let kind_counts: Vec<Value> = [
        axon_domain::MemoryKind::Profile,
        axon_domain::MemoryKind::Preference,
        axon_domain::MemoryKind::Experience,
        axon_domain::MemoryKind::Knowledge,
        axon_domain::MemoryKind::Procedure,
    ]
    .into_iter()
    .map(|kind| {
        let active = context
            .orchestrator
            .list_timeline_filtered(TimelineQuery {
                kind: Some(kind),
                status: MemoryArchiveStatus::Active,
                namespace_ref: None,
                visibility: MemoryVisibility::All,
                cursor: None,
                limit: 50_000,
                query_text: None,
            })
            .len();
        json!({ "memoryKind": kind.as_str(), "count": active })
    })
    .collect();
    let scopes = context.orchestrator.scope_facets("local");
    let diagnostics = context.orchestrator.all_diagnostics();
    render_value(
        format,
        &json!({
            "status": MEMORY_STATUS_READY,
            "memoryDir": display_path(&context.orchestrator.config().memory_dir),
            "retrievalMode": if context.orchestrator.embedding_enabled { "hybrid" } else { "text_fallback" },
            "halfLifeDaysDefault": MEMORY_DEFAULT_HALF_LIFE_DAYS,
            "totalRecords": summary.total,
            "activeRecords": summary.active,
            "archivedRecords": summary.archived,
            "supersededRecords": summary.superseded,
            "memoryKindCounts": kind_counts,
            "scopeCount": scopes.len(),
            "diagnosticsCount": diagnostics.len(),
            "needsRepair": false,
        }),
    )
}

pub(super) fn run_memory_doctor(
    format: OutputFormat,
    context: &MemoryCliContext,
    command: &MemoryDoctorCommand,
) -> CliRunResult {
    let diagnostics = context.orchestrator.all_diagnostics();
    let (mut sidecars_checked, mut sidecars_broken) = context.orchestrator.verify_sidecars();
    let (maintenance, repaired_sidecars) = if command.repair {
        let cleaned = context.orchestrator.run_background_maintenance(now_ms()).0;
        context.orchestrator.repair_all_indexes();
        let (checked, broken) = context.orchestrator.verify_sidecars();
        sidecars_checked = checked;
        sidecars_broken = broken;
        (cleaned, 0)
    } else {
        (0, 0)
    };
    render_value(
        format,
        &json!({
            "status": if diagnostics.is_empty() && sidecars_broken == 0 { "memory_doctor_ready" } else { "memory_doctor_has_diagnostics" },
            "memoryDir": display_path(&context.orchestrator.config().memory_dir),
            "generatedAtMs": now_ms(),
            "diagnosticsCount": diagnostics.len(),
            "diagnostics": diagnostics.iter().map(|d| json!({
                "relativePath": d.relative_path,
                "message": d.message,
            })).collect::<Vec<_>>(),
            "trashCleaned": maintenance,
            "checked": true,
            "needsRepair": !command.repair && (sidecars_broken > 0 || !diagnostics.is_empty()),
            "sidecarsChecked": sidecars_checked,
            "sidecarsBroken": sidecars_broken,
            "sidecarsRepaired": repaired_sidecars,
        }),
    )
}

pub(super) fn run_memory_list(
    format: OutputFormat,
    context: &MemoryCliContext,
    command: &MemoryListCommand,
) -> CliRunResult {
    let limit = match bounded_limit(command.limit) {
        Ok(limit) => limit,
        Err(error) => return cli_error(error),
    };
    let kind = command.memory_kind.map(MemoryTypeFilter::kind);
    let status = command
        .kind
        .unwrap_or(MemoryKindFilter::Active)
        .archive_status();
    let records = context.orchestrator.list_timeline(
        kind,
        status,
        command.namespace.as_deref(),
        MemoryVisibility::All,
        None,
        limit,
        None,
    );
    render_value(
        format,
        &json!({
            "status": MEMORY_STATUS_READY,
            "count": records.len(),
            "records": records_json(&records),
        }),
    )
}

pub(super) fn run_memory_search(
    format: OutputFormat,
    context: &MemoryCliContext,
    command: &MemorySearchCommand,
    config: &AxonConfig,
) -> CliRunResult {
    let limit = match bounded_limit(command.limit) {
        Ok(limit) => limit,
        Err(error) => return cli_error(error),
    };
    let kinds = command.memory_kind.as_deref().and_then(|raw| {
        let parsed: Vec<axon_domain::MemoryKind> = raw
            .split(',')
            .filter_map(|part| axon_domain::MemoryKind::from_code(part.trim()))
            .collect();
        (!parsed.is_empty()).then_some(parsed)
    });
    let scopes = match command
        .namespace
        .as_deref()
        .map(str::trim)
        .filter(|ns| !ns.is_empty())
    {
        Some(ns) => vec![axon_memory::MemoryHybridScope {
            user_ref: None,
            namespace_ref: axon_memory::normalize_namespace_ref(ns),
        }],
        None => vec![axon_memory::MemoryHybridScope {
            user_ref: None,
            namespace_ref: axon_memory::MEMORY_GLOBAL_NAMESPACE_REF.to_owned(),
        }],
    };
    let image_refs: Vec<String> = command
        .images
        .iter()
        .filter_map(|raw| crate::memory_image_ref::memory_image_ref(raw).ok())
        .collect();
    let (hits, embedding_status, embedding_reason) = context.orchestrator.search_scopes(
        config,
        &command.query,
        &image_refs,
        limit,
        now_ms(),
        std::time::Duration::from_secs(5),
        &scopes,
        kinds.clone(),
        None,
    );
    if command.namespace.is_none() {
        // 默认检索覆盖所有已打开 Personal 与 Workspace 库（不设 namespace 过滤）。
        let mut all_hits = Vec::new();
        for lib in context.orchestrator.all_libraries_including_registered() {
            all_hits.extend(lib.search(
                &axon_memory::MemoryHybridQuery {
                    query_text: command.query.clone(),
                    query_embedding: None,
                    limit,
                    now_ms: now_ms(),
                    scope: None,
                    kinds: kinds.clone(),
                    time_range: None,
                    max_tokens: None,
                },
                None,
                context.orchestrator.vector_store(),
            ));
        }
        all_hits.sort_by_key(|hit| std::cmp::Reverse(hit.score_basis_points));
        all_hits.truncate(limit);
        let items: Vec<Value> = all_hits
            .iter()
            .map(|hit| {
                json!({
                    "memoryId": hit.record.record.id.0.to_string(),
                    "uri": hit.record.uri,
                    "scope": hit.record.scope,
                    "memoryKind": hit.record.memory_kind.as_str(),
                    "scoreBasisPoints": hit.score_basis_points,
                    "summary": hit.record.record.source_trace.as_ref().map(|t| t.summary.as_str()),
                    "title": hit.record.title,
                })
            })
            .collect();
        return match format {
            OutputFormat::Json => render_value(
                format,
                &json!({
                    "status": MEMORY_STATUS_READY,
                    "query": command.query,
                    "embeddingStatus": embedding_status,
                    "embeddingReason": embedding_reason,
                    "hits": items,
                }),
            ),
            OutputFormat::Text => CliRunResult {
                exit_code: 0,
                stdout: render_search_text(&items),
                stderr: String::new(),
            },
        };
    }
    let items: Vec<Value> = hits
        .iter()
        .map(|hit| {
            json!({
                "memoryId": hit.record.record.id.0.to_string(),
                "uri": hit.record.uri,
                "scope": hit.record.scope,
                "memoryKind": hit.record.memory_kind.as_str(),
                "scoreBasisPoints": hit.score_basis_points,
                "summary": hit.record.record.source_trace.as_ref().map(|t| t.summary.as_str()),
                "title": hit.record.title,
            })
        })
        .collect();
    render_value(
        format,
        &json!({
            "status": MEMORY_STATUS_READY,
            "query": command.query,
            "embeddingStatus": embedding_status,
            "embeddingReason": embedding_reason,
            "hits": items,
        }),
    )
}
