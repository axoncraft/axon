//! Axon 长期记忆内核（v2）：Markdown 卡片为唯一权威数据源，进程内倒排与向量缓存加速。
//!
//! 本 crate 不再包含 SQLite / Tantivy / HNSW 存储；会话线索（threads/commitments）属于会话运行态，不在长期记忆库内。

pub mod card;
pub mod embedding;
pub mod hub;
pub(crate) mod hub_workers;
/// 倒排索引与分词模块。
pub mod index {
    pub mod lexical;
    pub mod tokenize;
}
pub mod library;
pub(crate) mod library_auto_merge;
pub(crate) mod library_card_ops;
pub(crate) mod library_contradiction;
pub(crate) mod library_graph_evolution;
pub(crate) mod library_maintain;
pub mod library_query;
pub(crate) mod library_refresh;
mod library_similar;
pub(crate) mod library_sync;
pub(crate) mod library_table;
pub mod query;
pub mod read;
pub mod retrieval;
pub mod scope;
/// 原子文件存储、外部监听与统计模块。
pub mod storage {
    pub mod coactivation;
    pub mod fs_atomic;
    pub mod media_store;
    pub mod quality_log;
    pub mod secret_guard;
    pub mod stats_wal;
    pub mod stats_wal_io;
    pub mod watcher;
}

mod aging;

pub use aging::{
    CardAgingView, LessonFreshness, MAX_BASIS_POINTS, MEMORY_ARCHIVE_SCORE_THRESHOLD_BASIS_POINTS,
    MEMORY_DEFAULT_HALF_LIFE_DAYS, MEMORY_STRENGTH_MAX_DAYS, MEMORY_STRENGTH_MIN_DAYS,
    aging_score_basis_points, effective_strength_days, is_active_card, is_active_recallable,
    is_lesson_kind, lesson_freshness, should_archive,
};
pub use axon_domain::{
    MEMORY_CITATION_END_TAG, MEMORY_CITATION_START_TAG, MemoryCitation, MemoryCitationParseIssue,
    MemoryCitationParseReport, MemoryCitationParser, project_memory_citation_text,
};
pub use card::{
    AntiPatternConflict, CARD_BODY_MAX_CHARS, CARD_FILE_MAX_BYTES, CARD_FRONTMATTER_MAX_BYTES,
    CardDiagnostic, CardEmbeddingStatus, CardLiveStats, CardWriteDraft, CardWriteOutcome,
    MEMORY_ANTI_PATTERN_BLOCK_BASIS_POINTS, MEMORY_ANTI_PATTERN_MAX_CHARS,
    MEMORY_ANTI_PATTERN_MIN_SHARED_TOKENS, MEMORY_SIMILAR_BLOCK_BASIS_POINTS,
    MEMORY_SIMILAR_HINT_BASIS_POINTS, MEMORY_SUMMARY_MAX_TOKENS, MemoryCard, MemoryCardRecord,
    SimilarExistingCard, card_content_hash, estimate_l1_tokens, half_life_days_for_kind,
    is_personal_kind, memory_origin_code, normalize_anti_pattern, origin_for_kind,
};
pub use embedding::{
    MEMORY_EMBEDDING_ARK_MULTIMODAL_PATH, MEMORY_EMBEDDING_DASHSCOPE_PATH,
    MEMORY_EMBEDDING_OPENAI_PATH, MEMORY_EMBEDDING_PROVIDER_DASHSCOPE,
    MEMORY_EMBEDDING_PROVIDER_OPENAI, MEMORY_EMBEDDING_PROVIDER_OPENAI_CHAT,
    MEMORY_EMBEDDING_PROVIDER_VOLCENGINE_ARK_MULTIMODAL,
    MEMORY_EMBEDDING_REASON_RAW_RESPONSE_CLOSED, MEMORY_EMBEDDING_REASON_REMOTE_BODY_CLOSED,
    MEMORY_EMBEDDING_REASON_REQUEST_PLANNED, MemoryEmbeddingCredentialPlan,
    MemoryEmbeddingHttpHeader, MemoryEmbeddingMultimodalContent,
    MemoryEmbeddingMultimodalRequestInput, MemoryEmbeddingProviderRuntime,
    MemoryEmbeddingRequestInput, MemoryEmbeddingRequestPlan, MemoryEmbeddingResponseVectors,
};
pub use hub::hub_background::BackgroundMaintenanceReport;
pub(crate) use hub::hub_search;
pub use hub::{
    MEMORY_CONFIG_DEFAULT_EMBEDDING_DIMENSION, MemoryArchiveStatus, MemoryHub, MemoryKindCount,
    MemoryRetrievalMode, MemoryScopeFacet, MemoryTimelineCursor, MemoryVisibility,
    resolve_memory_axon_root, scope_refs_for_cwd,
};
pub use hub_search::TimelineQuery;
pub use hub_workers::drain_wal_queue;
pub use index::tokenize::{
    QueryIntent, detect_query_intent, extract_query_focus, informative_tokens, is_ascii_stopword,
};
pub use library::{CardLineage, LibraryRuntime};
pub use library_auto_merge::{AutoMergeCluster, AutoMergeReport};
pub use library_card_ops::read_palace_documents;
pub use library_contradiction::ContradictionConflict;
pub use library_graph_evolution::GraphEvolutionReport;
pub use library_query::{LibrarySummary, TimelineFilter};
pub use library_similar::compute_surprise_basis_points;
pub use query::{TimeRange, parse_temporal_hint};
pub use read::{
    MEMORY_QUERY_EMBEDDING_DISABLED, MEMORY_QUERY_EMBEDDING_FALLBACK,
    MEMORY_QUERY_EMBEDDING_GENERATED, MemoryTurnCitationReport, MemoryTurnContext, MemoryTurnHit,
    PersonalMemorySnapshot, PreparedMemoryEmbedding, PreparedMemoryQuery, QueryEmbeddingReport,
    WORKSPACE_MEMORY_SNAPSHOT_MAX_RECORDS, WorkspaceMemorySnapshot, cited_usage_events,
    hybrid_query_memory, hybrid_query_memory_with_embedding, hybrid_query_memory_with_images,
    injected_usage_events, load_personal_memory_snapshot, load_workspace_memory_snapshot,
    memory_embedding_dimension, memory_query_embedding, memory_query_embedding_with_images,
    memory_query_summary, memory_query_summary_for_scopes,
    memory_query_summary_for_scopes_filtered, memory_root, memory_turn_citation_report,
    memory_turn_citation_report_with_summaries, memory_turn_cited_usage_events,
    memory_write_embedding, parse_memory_citations, plan_memory_embedding,
    plan_memory_embedding_multimodal, prewarm_memory_embedding, recalled_usage_events,
    record_read_usage, record_read_usage_async,
};
pub use retrieval::{
    MEMORY_HYBRID_CANDIDATE_MULTIPLIER, MEMORY_HYBRID_GOVERNANCE_WEIGHT_BASIS_POINTS,
    MEMORY_HYBRID_TEXT_WEIGHT_BASIS_POINTS, MEMORY_HYBRID_VECTOR_WEIGHT_BASIS_POINTS,
    MatchedPalaceRoute, MemoryHybridExplain, MemoryHybridHit, MemoryHybridQuery, MemoryHybridScope,
    MemorySearchFilters, card_matches_palace_routes, match_palace_routes,
};
pub use scope::{
    AXON_HOME_MEMORY_NAMESPACE, MEMORY_GLOBAL_NAMESPACE_REF, MEMORY_PERSONAL_NAMESPACE_PREFIX,
    MemoryWriteScope, WorkspaceMemoryLocation, memory_scope_refs, memory_scope_refs_in_axon_root,
    memory_scope_refs_with_namespace, normalize_namespace_ref, personal_library_root,
    personal_memory_namespace, personal_memory_scope, registered_workspace_location_for_namespace,
    resolve_workspace_location, workspace_namespace_for_root,
};
pub use storage::coactivation::{
    coactivation_path_for, decay_and_prune_coactivations, load_coactivation_edges,
    record_coactivations,
};
pub use storage::quality_log::{
    MemoryRuntimeQualityObservation, MemoryRuntimeQualityReport, MemoryRuntimeQualityStore,
    append_jsonl_line,
};
pub use storage::secret_guard::contains_secret_material;
pub use storage::stats_wal::{
    MemoryUsageEvent, MemoryUsageKind, MemoryUsageStore, SignedStatsDelta, StatsWal,
    UsageEventKind, current_wal_offset, global_stats, merge_card_stats, parse_current_line,
    replay_wal_range,
};

/// 记忆库路径描述（供运行态质量存储与 CLI 展示读取 `memory_dir`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryConfigPaths {
    /// 用户 Axon 根目录。
    pub axon_root: std::path::PathBuf,
    /// Personal 卡片库根目录（`<axon_root>/memory`）。
    pub memory_dir: std::path::PathBuf,
    /// 兼容字段：指向 Personal 卡片库根目录（已不使用 SQLite 文件）。
    pub db_path: std::path::PathBuf,
}

/// 计算一条记忆视图记录在给定时间的衰减分数（供 HTTP / CLI / runtime 共用）。
#[must_use]
pub fn decayed_score_basis_points(record: &MemoryCardRecord, now_ms: u64) -> u16 {
    record.decayed_score_basis_points_for(now_ms)
}

/// 当前 UTC 毫秒时间戳。
#[must_use]
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn shared_vector_store() -> &'static crate::embedding::MemoryVectorStore {
    static STORE: std::sync::OnceLock<crate::embedding::MemoryVectorStore> =
        std::sync::OnceLock::new();
    STORE.get_or_init(crate::embedding::MemoryVectorStore::default)
}
