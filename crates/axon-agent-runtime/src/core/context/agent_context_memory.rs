//! AgentContext Memory recall 摘要。

use axon_memory::MemoryHybridHit;

use crate::agent_context_memory_layers::{
    classify_long_term_origin, code_symbol_layer, memory_recall_layer_label,
};
use crate::{MemoryCodeSymbolHit, MemoryCodeSymbolKind, agent_context::MemoryWorkingRecallItem};

/// 将已排序的长期记忆命中投影为 provider 可见的有界摘要。
pub fn memory_recall_summary(hits: &[MemoryHybridHit]) -> Option<String> {
    memory_recall_summary_from_parts(&[], hits, &[])
}

pub(super) fn memory_recall_summary_from_parts(
    working: &[MemoryWorkingRecallItem],
    hits: &[MemoryHybridHit],
    code_symbol_hits: &[MemoryCodeSymbolHit],
) -> Option<String> {
    let mut lines = working_memory_recall_lines(working);
    lines.extend(hits.iter().filter_map(memory_recall_line));
    lines.extend(code_symbol_hits.iter().filter_map(code_symbol_recall_line));
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn working_memory_recall_lines(working: &[MemoryWorkingRecallItem]) -> Vec<String> {
    working
        .iter()
        .map(|item| {
            format!(
                "layer={} label={} source_ref={} token_estimate={} persisted=false",
                memory_recall_layer_label(
                    crate::agent_context_memory_layers::MemoryRecallLayer::Working
                ),
                item.label,
                item.source_ref,
                item.token_estimate
            )
        })
        .collect()
}

fn memory_recall_line(hit: &MemoryHybridHit) -> Option<String> {
    let content_ref = hit.record.record.content_ref.as_deref()?.trim();
    if content_ref.is_empty() {
        return None;
    }

    let source_trace = hit.record.record.source_trace.as_ref();
    let layer = classify_long_term_origin(source_trace.map(|trace| trace.origin));
    let memory_summary = source_trace
        .map(|trace| trace.summary.trim())
        .filter(|summary| !summary.is_empty())
        .unwrap_or("none");
    let title = hit
        .record
        .title
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let title_part = title.map_or_else(String::new, |value| format!(" title={value}"));
    let cue_part = hit
        .record
        .trigger_cue
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map_or_else(String::new, |value| format!(" cue={value}"));
    let anti_part = hit
        .record
        .anti_pattern
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map_or_else(String::new, |value| format!(" anti_pattern={value}"));
    let disputed_part = if hit.record.disputed {
        " disputed=true"
    } else {
        ""
    };
    let upstream_disputed_part = if hit.record.upstream_disputed {
        " upstream_disputed=true"
    } else {
        ""
    };
    let edges_part = if hit.record.graph_edge_count > 0 {
        format!(" related_edges={}", hit.record.graph_edge_count)
    } else {
        String::new()
    };

    Some(format!(
        "layer={} memory_id={} uri={} kind={} content_ref={}{title_part}{cue_part}{anti_part}{disputed_part}{upstream_disputed_part}{edges_part} summary={}",
        memory_recall_layer_label(layer),
        hit.record.record.id.0,
        hit.record.uri,
        hit.record.memory_kind.as_str(),
        content_ref,
        memory_summary
    ))
}

fn code_symbol_recall_line(hit: &MemoryCodeSymbolHit) -> Option<String> {
    if !hit.ref_only {
        return None;
    }
    let symbol_ref = trimmed_or_none(&hit.symbol_ref)?;
    let symbol_name = trimmed_or_none(&hit.symbol_name)?;
    let path_ref = trimmed_or_none(&hit.path_ref)?;
    let source_hash = trimmed_or_none(&hit.source_summary_hash)?;
    Some(format!(
        "layer={} code_symbol_ref={} symbol_name={} kind={} path_ref={} source_hash={} score_bp={} ref_only=true",
        memory_recall_layer_label(code_symbol_layer(hit)),
        symbol_ref,
        symbol_name,
        code_symbol_kind_label(hit.kind),
        path_ref,
        source_hash,
        hit.score_basis_points
    ))
}

fn trimmed_or_none(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

const fn code_symbol_kind_label(kind: MemoryCodeSymbolKind) -> &'static str {
    match kind {
        MemoryCodeSymbolKind::Function => "function",
        MemoryCodeSymbolKind::Type => "type",
        MemoryCodeSymbolKind::Module => "module",
        MemoryCodeSymbolKind::EntryPoint => "entry_point",
    }
}
