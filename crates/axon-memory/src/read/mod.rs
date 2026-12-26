//! 读路径门面：作用域感知的检索、embedding 计划/查询、Personal 快照与 citation 解析（合并原 axon-memory-read）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axon_config::AxonConfig;
use axon_domain::MemorySourceOrigin;

use crate::hub::{MEMORY_CONFIG_DEFAULT_EMBEDDING_DIMENSION, MemoryHub};
use crate::retrieval::{MemoryHybridHit, MemoryHybridScope};

pub use crate::embedding::{
    MEMORY_QUERY_EMBEDDING_DISABLED, MEMORY_QUERY_EMBEDDING_FALLBACK,
    MEMORY_QUERY_EMBEDDING_GENERATED,
    MemoryEmbeddingRequestInput as MemoryReadEmbeddingRequestInput,
    MemoryEmbeddingRequestPlan as MemoryReadEmbeddingRequestPlan, QueryEmbeddingReport,
    memory_query_embedding_with_images, parse_memory_embedding_response, plan_memory_embedding,
    plan_memory_embedding_multimodal, prewarm_memory_embedding,
};
pub use crate::scope::MEMORY_GLOBAL_NAMESPACE_REF;
pub use axon_domain::{
    MEMORY_CITATION_END_TAG, MEMORY_CITATION_START_TAG, MemoryCitation, MemoryCitationParseIssue,
    MemoryCitationParseReport, MemoryCitationParser, project_memory_citation_text,
};

/// 已准备的 Memory 查询。
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedMemoryQuery {
    /// 命中列表。
    pub hits: Vec<MemoryHybridHit>,
    /// embedding 状态。
    pub embedding_status: &'static str,
    /// 降级原因。
    pub reason: Option<String>,
}

/// 写入记忆时复用的 embedding 结果。
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedMemoryEmbedding {
    /// 向量。
    pub embedding: Option<Vec<f32>>,
    /// 模型引用。
    pub model_ref: Option<String>,
    /// 状态。
    pub status: &'static str,
    /// 降级原因。
    pub reason: Option<String>,
}

/// Personal 快照最大卡片数。
pub const PERSONAL_MEMORY_SNAPSHOT_MAX_RECORDS: usize = 64;

/// Coding Agent 会话启动时注入一次并整 session 冻结的 Personal 记忆快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalMemorySnapshot {
    /// 稳定快照 ID。
    pub id: String,
    /// 内容修订号（由可见内容哈希派生）。
    pub revision: u64,
    /// 模型可见的稳定事实行。
    pub context: Vec<String>,
}

/// 从 `palace/` + Personal `profile`/`preference` 卡片生成确定性快照。
pub fn load_personal_memory_snapshot(
    config_path: &Path,
    _config: &AxonConfig,
    _user_ref: &str,
    _now_ms: u64,
) -> Result<PersonalMemorySnapshot, String> {
    let hub = MemoryHub::shared_for_config(config_path, _config)?;
    let context = hub.personal_snapshot_lines(PERSONAL_MEMORY_SNAPSHOT_MAX_RECORDS);
    let revision = snapshot_revision(&context);
    Ok(PersonalMemorySnapshot {
        id: format!("pmem-{revision:016x}"),
        revision,
        context,
    })
}

fn snapshot_revision(context: &[String]) -> u64 {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for summary in context {
        digest.update(summary.len().to_le_bytes());
        digest.update(summary.as_bytes());
    }
    let bytes = digest.finalize();
    u64::from_le_bytes(bytes[..8].try_into().unwrap_or([1; 8])) | 1
}

/// Personal 卡片根目录（新布局：`<axon_root>/memory`，不再使用 `data/memory`）。
#[must_use]
pub fn memory_root(axon_root: impl AsRef<Path>) -> PathBuf {
    crate::scope::personal_library_root(axon_root.as_ref())
}

/// 有效 embedding 维度：启用时取模型目录的 `embedding_dimension`，否则回落到侧车默认维度。
#[must_use]
pub fn memory_embedding_dimension(config: &AxonConfig) -> usize {
    let dimension = config.memory_embedding_dimension();
    if dimension > 0 {
        dimension
    } else {
        MEMORY_CONFIG_DEFAULT_EMBEDDING_DIMENSION
    }
}

/// 为给定查询生成 embedding（带 LRU 缓存）。
#[must_use]
pub fn memory_query_embedding(
    config: &AxonConfig,
    prompt: &str,
    timeout: Duration,
) -> QueryEmbeddingReport {
    memory_query_embedding_with_images(config, prompt, &[], timeout)
}

/// 执行文本 + 向量 hybrid 查询。
#[must_use]
pub fn hybrid_query_memory(
    config: &AxonConfig,
    hub: &MemoryHub,
    prompt: &str,
    limit: usize,
    now_ms: u64,
    timeout: Duration,
    scope: Option<MemoryHybridScope>,
    time_range: Option<(i64, i64)>,
) -> PreparedMemoryQuery {
    hybrid_query_memory_with_images(
        config,
        hub,
        prompt,
        &[],
        limit,
        now_ms,
        timeout,
        scope,
        time_range,
    )
}

/// 带图片的多模态 hybrid 查询。
#[must_use]
pub fn hybrid_query_memory_with_images(
    config: &AxonConfig,
    hub: &MemoryHub,
    prompt: &str,
    image_urls: &[String],
    limit: usize,
    now_ms: u64,
    timeout: Duration,
    scope: Option<MemoryHybridScope>,
    time_range: Option<(i64, i64)>,
) -> PreparedMemoryQuery {
    let embedding = memory_query_embedding_with_images(config, prompt, image_urls, timeout);
    hybrid_query_memory_with_embedding(hub, prompt, &embedding, limit, now_ms, scope, time_range)
}

/// 用已预计算的 query embedding 执行 hybrid 检索（避免多作用域重复请求远端）。
#[must_use]
pub fn hybrid_query_memory_with_embedding(
    hub: &MemoryHub,
    prompt: &str,
    embedding: &QueryEmbeddingReport,
    limit: usize,
    now_ms: u64,
    scope: Option<MemoryHybridScope>,
    time_range: Option<(i64, i64)>,
) -> PreparedMemoryQuery {
    let scopes: Vec<MemoryHybridScope> = match scope.clone() {
        Some(sc) => vec![sc],
        None => vec![MemoryHybridScope {
            user_ref: None,
            namespace_ref: MEMORY_GLOBAL_NAMESPACE_REF.to_owned(),
        }],
    };
    // 复用 hub 的合并逻辑；若传入预计算向量则直接对每个库调用 search 后按分数合并，尊重调用方给的 embedding。
    let mut all_hits = Vec::new();
    for sc in &scopes {
        for lib in libraries_matching_scope(hub, sc) {
            all_hits.extend(lib.search(
                &crate::retrieval::MemoryHybridQuery {
                    query_text: prompt.to_owned(),
                    query_embedding: embedding.embedding.clone(),
                    limit: limit.max(10),
                    now_ms,
                    scope: Some(sc.clone()),
                    kinds: None,
                    time_range,
                    max_tokens: None,
                    modality: None,
                },
                embedding.embedding.as_deref(),
                hub.vector_store(),
            ));
        }
    }
    all_hits.sort_by(|a, b| {
        b.score_basis_points
            .cmp(&a.score_basis_points)
            .then_with(|| b.record.updated_at_ms.cmp(&a.record.updated_at_ms))
    });
    all_hits.dedup_by_key(|h| h.record.record.id.0);
    all_hits.truncate(limit);
    PreparedMemoryQuery {
        hits: all_hits,
        embedding_status: embedding.status,
        reason: embedding.reason.clone(),
    }
}

fn libraries_matching_scope(
    hub: &MemoryHub,
    sc: &MemoryHybridScope,
) -> Vec<Arc<crate::library::LibraryRuntime>> {
    let ns = sc.namespace_ref.trim();
    if ns.starts_with("personal:") || ns == MEMORY_GLOBAL_NAMESPACE_REF || ns.is_empty() {
        return hub.personal_library().ok().into_iter().collect();
    }
    // 严格限定目标 namespace 对应的库：查不到该 workspace 库时返回空，绝不退化为全工作区扫描串桶。
    hub.workspace_libraries_for_namespace(ns)
}

/// 为写入生成 embedding。
pub fn memory_write_embedding(
    config: &AxonConfig,
    prompt: &str,
    timeout: Duration,
) -> PreparedMemoryEmbedding {
    let report = memory_query_embedding(config, prompt, timeout);
    let model_ref = report.embedding.as_ref().and_then(|_| {
        config
            .memory
            .embedding
            .model
            .trim()
            .is_empty()
            .then(String::new)
            .or_else(|| Some(format!("embedding:{}", config.memory.embedding.model)))
    });
    PreparedMemoryEmbedding {
        embedding: report.embedding,
        model_ref,
        status: report.status,
        reason: report.reason,
    }
}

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
    if prompt.trim().is_empty() {
        return Err("memory_search query 不能为空".to_owned());
    }
    if limit == 0 {
        return Err("memory_search limit 必须为正整数".to_owned());
    }
    let hub = MemoryHub::shared_for_config(config_path, config)?;
    let (hits_vec, embedding_status, embedding_reason) = hub.search_scopes_with_budget(
        config,
        prompt,
        &[],
        limit,
        now_ms,
        timeout,
        scopes,
        None,
        time_range,
        max_tokens.filter(|budget| *budget >= 64),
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

/// 单轮模型调用中的 Memory hit 投影。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryTurnHit {
    /// Memory ID。
    pub memory_id: u64,
    /// 模型可见内容引用。
    pub content_ref: String,
}

/// 单轮模型调用的 Memory 读闭环上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryTurnContext {
    /// 调用入口。
    pub surface: String,
    /// 被召回的 Memory。
    pub recalled_hits: Vec<MemoryTurnHit>,
    /// 已注入上下文的 Memory。
    pub injected_hits: Vec<MemoryTurnHit>,
}

impl MemoryTurnContext {
    /// 从已注入 hits 构造上下文。
    #[must_use]
    pub fn from_injected_hits(surface: impl Into<String>, hits: &[MemoryHybridHit]) -> Self {
        let turn_hits = memory_turn_hits(hits);
        Self {
            surface: surface.into(),
            recalled_hits: turn_hits.clone(),
            injected_hits: turn_hits,
        }
    }

    /// 允许的 citation ID。
    #[must_use]
    pub fn allowed_citation_ids(&self) -> Vec<u64> {
        self.injected_hits.iter().map(|hit| hit.memory_id).collect()
    }

    /// ID -> ref 映射。
    #[must_use]
    pub fn hit_ref_pairs(&self) -> Vec<(u64, String)> {
        self.injected_hits
            .iter()
            .map(|hit| (hit.memory_id, hit.content_ref.clone()))
            .collect()
    }
}

/// 模型输出 citation 的采纳报告。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryTurnCitationReport {
    /// 严格 citation 采纳的 refs。
    pub cited_hit_refs: Vec<String>,
    /// 合并扫描后采纳的 refs。
    pub adopted_hit_refs: Vec<String>,
    /// 采纳的 memory_id。
    pub cited_memory_ids: Vec<u64>,
    /// citation 解析问题数。
    pub issue_count: usize,
}

/// 解析 citation。
#[must_use]
pub fn parse_memory_citations(text: &str) -> MemoryCitationParseReport {
    MemoryCitationParser::parse(text)
}

/// 解析模型输出中的有效 citation（只采纳已注入集内的 ID）。
#[must_use]
pub fn memory_turn_citation_report(
    context: &MemoryTurnContext,
    output_text: &str,
    scanned_text: &str,
) -> MemoryTurnCitationReport {
    let mut report = parse_memory_citations(output_text);
    let allowed: std::collections::BTreeSet<u64> =
        context.allowed_citation_ids().into_iter().collect();
    report
        .citations
        .retain(|citation| allowed.contains(&citation.memory_id.0));

    let mut cited_memory_ids: Vec<u64> = report.citations.iter().map(|c| c.memory_id.0).collect();
    cited_memory_ids.sort_unstable();
    cited_memory_ids.dedup();

    let pairs = context.hit_ref_pairs();
    let mut cited_hit_refs: Vec<String> = report
        .citations
        .iter()
        .filter_map(|citation| {
            pairs
                .iter()
                .find(|(id, _)| *id == citation.memory_id.0)
                .map(|(_, r)| r.clone())
        })
        .collect();
    cited_hit_refs.sort();
    cited_hit_refs.dedup();

    let mut adopted_hit_refs = cited_hit_refs.clone();
    adopted_hit_refs.extend(
        pairs
            .iter()
            .filter(|(_, r)| scanned_text.contains(r.as_str()))
            .map(|(_, r)| r.clone()),
    );
    adopted_hit_refs.sort();
    adopted_hit_refs.dedup();

    MemoryTurnCitationReport {
        cited_hit_refs,
        adopted_hit_refs,
        cited_memory_ids,
        issue_count: report.issues.len(),
    }
}

/// 把 usage 事件追加写入 Personal 库 `stats-wal.jsonl`（不写 SQLite，不持有长锁）。
pub fn record_read_usage(
    hub: &MemoryHub,
    events: &[crate::storage::stats_wal::MemoryUsageEvent],
) -> axon_domain::AxonResult<()> {
    for (root, group) in group_usage_events_by_library(hub, events) {
        crate::storage::stats_wal::global_stats().record_events(&root, &group)?;
    }
    Ok(())
}

/// 异步记录 usage（投递至独立 `axon-mem-wal-worker` 队列，与 HTTP embedding 解耦）。
pub fn record_read_usage_async(
    hub: Arc<MemoryHub>,
    events: Vec<crate::storage::stats_wal::MemoryUsageEvent>,
) -> Result<(), String> {
    if events.is_empty() {
        return Ok(());
    }
    let hub_for_worker = Arc::clone(&hub);
    hub.enqueue_wal_task(move || {
        let mut grouped: std::collections::BTreeMap<
            PathBuf,
            Vec<crate::storage::stats_wal::MemoryUsageEvent>,
        > = std::collections::BTreeMap::new();
        for event in events {
            let root = hub_for_worker
                .find_library_root_for_card_fast(event.memory_id.0)
                .or_else(|| {
                    hub_for_worker
                        .personal_library()
                        .ok()
                        .map(|lib| lib.library_root.clone())
                });
            if let Some(root) = root {
                grouped.entry(root).or_default().push(event);
            }
        }
        for (root, group) in grouped {
            let _ = crate::storage::stats_wal::global_stats().record_events(&root, &group);
        }
    });
    Ok(())
}

fn group_usage_events_by_library(
    hub: &MemoryHub,
    events: &[crate::storage::stats_wal::MemoryUsageEvent],
) -> Vec<(PathBuf, Vec<crate::storage::stats_wal::MemoryUsageEvent>)> {
    let mut grouped: std::collections::BTreeMap<
        PathBuf,
        Vec<crate::storage::stats_wal::MemoryUsageEvent>,
    > = std::collections::BTreeMap::new();
    for event in events {
        let root = hub
            .find_card_anywhere(event.memory_id.0, event.occurred_at_ms)
            .map(|(lib, _)| lib.library_root.clone())
            .or_else(|| {
                hub.personal_library()
                    .ok()
                    .map(|lib| lib.library_root.clone())
            });
        if let Some(root) = root {
            grouped.entry(root).or_default().push(*event);
        }
    }
    grouped.into_iter().collect()
}

/// 将 hit 转换为 recalled usage 事件。
#[must_use]
pub fn recalled_usage_events(
    hits: &[MemoryHybridHit],
    now_ms: u64,
) -> Vec<crate::storage::stats_wal::MemoryUsageEvent> {
    usage_events_of(
        hits,
        crate::storage::stats_wal::UsageEventKind::Recalled,
        now_ms,
    )
}

/// 将 hit 转换为 injected usage 事件。
#[must_use]
pub fn injected_usage_events(
    hits: &[MemoryHybridHit],
    now_ms: u64,
) -> Vec<crate::storage::stats_wal::MemoryUsageEvent> {
    usage_events_of(
        hits,
        crate::storage::stats_wal::UsageEventKind::Injected,
        now_ms,
    )
}

/// 将 citation 转为 cited usage 事件。
#[must_use]
pub fn cited_usage_events(
    citations: &[MemoryCitation],
    now_ms: u64,
) -> Vec<crate::storage::stats_wal::MemoryUsageEvent> {
    citations
        .iter()
        .map(|c| crate::storage::stats_wal::MemoryUsageEvent {
            memory_id: c.memory_id,
            kind: crate::storage::stats_wal::UsageEventKind::Cited,
            occurred_at_ms: now_ms,
        })
        .collect()
}

/// 统计单轮输出中有效 citation 的 usage 事件。
#[must_use]
pub fn memory_turn_cited_usage_events(
    context: &MemoryTurnContext,
    output_text: &str,
    now_ms: u64,
) -> Vec<crate::storage::stats_wal::MemoryUsageEvent> {
    let mut report = parse_memory_citations(output_text);
    let allowed: std::collections::BTreeSet<u64> =
        context.allowed_citation_ids().into_iter().collect();
    report
        .citations
        .retain(|citation| allowed.contains(&citation.memory_id.0));
    cited_usage_events(&report.citations, now_ms)
}

fn usage_events_of(
    hits: &[MemoryHybridHit],
    kind: crate::storage::stats_wal::UsageEventKind,
    now_ms: u64,
) -> Vec<crate::storage::stats_wal::MemoryUsageEvent> {
    hits.iter()
        .map(|hit| crate::storage::stats_wal::MemoryUsageEvent {
            memory_id: hit.record.record.id,
            kind,
            occurred_at_ms: now_ms,
        })
        .collect()
}

fn memory_turn_hits(hits: &[MemoryHybridHit]) -> Vec<MemoryTurnHit> {
    hits.iter()
        .filter_map(|hit| {
            let content_ref = hit.record.record.content_ref.as_deref()?.trim();
            (!content_ref.is_empty()).then(|| MemoryTurnHit {
                memory_id: hit.record.record.id.0,
                content_ref: content_ref.to_owned(),
            })
        })
        .collect()
}

/// 按 origin 给模型提示的工具使用建议（供外部快速查询）。
#[must_use]
pub fn guidance_origin_hint(origin: MemorySourceOrigin) -> bool {
    origin == MemorySourceOrigin::AgentProcedure
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_config::AxonConfig;

    #[test]
    fn memory_embedding_dimension_defaults_to_1024_when_unconfigured() {
        let config = AxonConfig::default();
        assert_eq!(memory_embedding_dimension(&config), 1024);
    }
}
