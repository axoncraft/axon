//! 混合检索查询与命中类型（对外字段与既有 runtime/UI 保持一致）。

use axon_domain::MemoryKind;

use crate::card::types::MemoryCardRecord;

/// Hybrid 检索候选扩展倍数。
pub const MEMORY_HYBRID_CANDIDATE_MULTIPLIER: usize = 4;
/// 文本 rank 融合权重，单位 basis point。
pub const MEMORY_HYBRID_TEXT_WEIGHT_BASIS_POINTS: u32 = 4_500;
/// 向量 rank 融合权重，单位 basis point。
pub const MEMORY_HYBRID_VECTOR_WEIGHT_BASIS_POINTS: u32 = 4_500;
/// 治理权重。
pub const MEMORY_HYBRID_GOVERNANCE_WEIGHT_BASIS_POINTS: u32 = 1_000;

/// 混合检索查询。
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryHybridQuery {
    /// 查询文本。
    pub query_text: String,
    /// 可选预计算查询向量。
    pub query_embedding: Option<Vec<f32>>,
    /// 返回条数上限。
    pub limit: usize,
    /// 当前时间毫秒。
    pub now_ms: u64,
    /// 作用域过滤（Personal / Workspace namespace）。
    pub scope: Option<MemoryHybridScope>,
    /// 记忆类型过滤。
    pub kinds: Option<Vec<MemoryKind>>,
    /// 更新时间闭区间毫秒 `[start, end]`。
    pub time_range: Option<(i64, i64)>,
    /// 可选 Token 预算（传入时启用贪心背包装箱 + Palace 强锚点保底）。
    pub max_tokens: Option<usize>,
    /// 可选模态过滤（`text` / `image` / `audio` / `video` / `document`）。
    pub modality: Option<String>,
}

/// 跨作用域合并检索的可选过滤与预算条件。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MemorySearchFilters {
    /// 记忆类型过滤。
    pub kinds: Option<Vec<MemoryKind>>,
    /// 更新时间闭区间毫秒 `[start, end]`。
    pub time_range: Option<(i64, i64)>,
    /// 可选 Token 预算（传入时启用贪心背包装箱 + Palace 强锚点保底）。
    pub max_tokens: Option<usize>,
    /// 可选模态过滤（`text` / `image` / `audio` / `video` / `document`）。
    pub modality: Option<String>,
}

/// 检索作用域过滤。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryHybridScope {
    /// owner 标识（Personal 精确匹配 `user_ref`）。
    pub user_ref: Option<String>,
    /// namespace 引用（精确匹配卡片的 `namespace_ref`）。
    pub namespace_ref: String,
}

/// 混合检索命中。
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryHybridHit {
    /// 卡片视图记录。
    pub record: MemoryCardRecord,
    /// 融合后分数 basis points。
    pub score_basis_points: u16,
    /// BM25 原始分。
    pub text_score: Option<f32>,
    /// 向量余弦距离（0 最相似）。
    pub vector_distance: Option<f32>,
    /// 文本名次（1 起）。
    pub text_rank: Option<usize>,
    /// 向量名次（1 起）。
    pub vector_rank: Option<usize>,
    /// 解释分量。
    pub explain: MemoryHybridExplain,
}

/// 混合检索解释。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryHybridExplain {
    /// 文本分量 basis points。
    pub text_component_basis_points: u16,
    /// 向量分量 basis points。
    pub vector_component_basis_points: u16,
    /// 治理分量 basis points。
    pub governance_component_basis_points: u16,
    /// 权重说明。
    pub weights: &'static str,
}
