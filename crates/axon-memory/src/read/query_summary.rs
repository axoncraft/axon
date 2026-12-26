//! 多作用域查询 JSON 摘要输出（支持 `kinds` / `modality` / `max_tokens` 过滤）。

use std::path::Path;
use std::time::Duration;

use axon_config::AxonConfig;
use axon_domain::MemoryKind;

use crate::hub::MemoryHub;
use crate::retrieval::{MemoryHybridScope, MemorySearchFilters};
use crate::scope::MEMORY_GLOBAL_NAMESPACE_REF;

/// 生成单作用域查询的 JSON 摘要（供旧工具/脚本接口使用）。
pub fn memory_query_summary(
    config_path: &Path,
    config: &AxonConfig,
    prompt: &str,
    limit: usize,
    now_ms: u64,
    timeout: Duration,
    scope: Option<MemoryHybridScope>,
    time_range: Option<(i64, i64)>,
) -> Result<String, String> {
    let scopes = scope.map(|sc| vec![sc]).unwrap_or_else(|| {
        vec![MemoryHybridScope {
            user_ref: None,
            namespace_ref: MEMORY_GLOBAL_NAMESPACE_REF.to_owned(),
        }]
    });
    memory_query_summary_for_scopes(
        config_path,
        config,
        prompt,
        limit,
        now_ms,
        timeout,
        &scopes,
        time_range,
        None,
    )
}

/// 跨多个作用域共享一次 query embedding 执行合并检索，并按可选 `max_tokens` 预算裁剪。
pub fn memory_query_summary_for_scopes(
    config_path: &Path,
    config: &AxonConfig,
    prompt: &str,
    limit: usize,
    now_ms: u64,
    timeout: Duration,
    scopes: &[MemoryHybridScope],
    time_range: Option<(i64, i64)>,
    max_tokens: Option<usize>,
) -> Result<String, String> {
    memory_query_summary_for_scopes_filtered(
        config_path,
        config,
        prompt,
        limit,
        now_ms,
        timeout,
        scopes,
        time_range,
        max_tokens,
        None,
        None,
    )
}

/// 跨多个作用域执行合并检索，支持可选 `kinds`、`modality` 与 `max_tokens` 过滤。
pub fn memory_query_summary_for_scopes_filtered(
    config_path: &Path,
    config: &AxonConfig,
    prompt: &str,
    limit: usize,
    now_ms: u64,
    timeout: Duration,
    scopes: &[MemoryHybridScope],
    time_range: Option<(i64, i64)>,
    max_tokens: Option<usize>,
    kinds: Option<Vec<MemoryKind>>,
    modality: Option<String>,
) -> Result<String, String> {
    if prompt.trim().is_empty() {
        return Err("memory_search query 不能为空".to_owned());
    }
    if limit == 0 {
        return Err("memory_search limit 必须为正整数".to_owned());
    }
    let hub = MemoryHub::shared_for_config(config_path, config)?;
    let (hits_vec, embedding_status, embedding_reason) = hub.search_scopes_with_filters(
        config,
        prompt,
        &[],
        limit,
        now_ms,
        timeout,
        scopes,
        MemorySearchFilters {
            kinds,
            time_range,
            max_tokens: max_tokens.filter(|budget| *budget >= 64),
            modality,
        },
    );
    let mut hits = Vec::with_capacity(hits_vec.len());
    for hit in &hits_vec {
        let summary_text = hit
            .record
            .record
            .source_trace
            .as_ref()
            .map(|source| source.summary.trim())
            .unwrap_or("");
        hits.push(serde_json::json!({
            "memoryId": hit.record.record.id.0.to_string(),
            "uri": hit.record.uri,
            "scoreBasisPoints": hit.score_basis_points,
            "textRank": hit.text_rank,
            "vectorRank": hit.vector_rank,
            "memoryKind": hit.record.memory_kind.as_str(),
            "scope": hit.record.scope,
            "title": hit.record.title,
            "triggerCue": hit.record.trigger_cue,
            "antiPattern": hit.record.anti_pattern,
            "palaceAnchor": hit.record.palace_anchor,
            "disputed": hit.record.disputed,
            "upstreamDisputed": hit.record.upstream_disputed,
            "graphEdgeCount": hit.record.graph_edge_count,
            "modality": hit.record.modality,
            "palaceLoci": hit.record.palace_loci,
            "summary": summary_text,
            "contentRef": hit.record.record.content_ref,
        }));
    }
    let truncated = max_tokens.is_some() && hits_vec.len() >= limit;
    let scoped = !(scopes.len() == 1 && scopes[0].namespace_ref == MEMORY_GLOBAL_NAMESPACE_REF);
    Ok(serde_json::json!({
        "scope": if scoped { "scoped" } else { "all" },
        "query": prompt,
        "hits": hits,
        "embeddingStatus": embedding_status,
        "embeddingReason": embedding_reason,
        "truncated": truncated,
    })
    .to_string())
}
