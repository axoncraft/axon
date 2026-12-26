//! 混合检索类型与打分融合。

pub(crate) mod fallback_search;
pub mod knapsack;
pub mod palace_routes;
pub mod pipeline;
mod pipeline_graph;
mod pipeline_overlay;
pub(crate) mod pipeline_types;
pub mod sidecar_build;
pub(crate) mod sidecar_build_parts;
pub(crate) mod sidecar_publish;
pub mod sidecar_snapshot;
mod sidecar_snapshot_loader;
mod sidecar_snapshot_lookup;
pub mod types;

pub use knapsack::{
    compact_recall_summary, pack_records_by_token_budget, pack_scored_hits_by_token_budget,
    render_card_l1_text,
};
pub use palace_routes::{MatchedPalaceRoute, card_matches_palace_routes, match_palace_routes};
pub use types::{
    MEMORY_HYBRID_CANDIDATE_MULTIPLIER, MEMORY_HYBRID_GOVERNANCE_WEIGHT_BASIS_POINTS,
    MEMORY_HYBRID_TEXT_WEIGHT_BASIS_POINTS, MEMORY_HYBRID_VECTOR_WEIGHT_BASIS_POINTS,
    MemoryHybridExplain, MemoryHybridHit, MemoryHybridQuery, MemoryHybridScope,
    MemorySearchFilters,
};
