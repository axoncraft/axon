use axon_memory::MemoryCardRecord;
use serde_json::{Value, json};

pub(super) fn record_json(record: &MemoryCardRecord) -> Value {
    let summary = record
        .record
        .source_trace
        .as_ref()
        .map(|trace| trace.summary.trim())
        .filter(|s| !s.is_empty());
    json!({
        "memoryId": record.record.id.0.to_string(),
        "memoryKind": record.memory_kind.as_str(),
        "state": if record.superseded {
            "superseded"
        } else if record.archived_at_ms.is_some() {
            "archived"
        } else {
            "active"
        },
        "scope": record.scope,
        "namespaceRef": record.namespace_ref,
        "uri": record.uri,
        "contentRef": record.record.content_ref,
        "title": record.title,
        "triggerCue": record.trigger_cue,
        "antiPattern": record.anti_pattern,
        "tags": record.tags,
        "memorySummary": summary,
        "evidence": record.evidence.chars().take(500).collect::<String>(),
        "createdAtMs": record.created_at_ms,
        "updatedAtMs": record.updated_at_ms,
        "lastActiveAtMs": record.last_active_at_ms,
        "archivedAtMs": record.archived_at_ms,
        "confidenceBasisPoints": record.confidence_basis_points,
        "importanceBasisPoints": record.importance_basis_points,
        "decayedScoreBasisPoints": record.decayed_score_basis_points,
        "halfLifeDays": record.half_life_days,
        "supersededBy": record.superseded_by_id.map(|id| id.to_string()),
        "relativePath": record.relative_path,
    })
}
