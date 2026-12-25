//! 检索流水线的数据结构、作用域判定与融合打分辅助函数。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::card::types::{CardLiveStats, MemoryCard};
use crate::library::CardTableSnapshot;
use crate::retrieval::sidecar_build::user_ref_hash;
use crate::retrieval::{MemoryHybridExplain, MemoryHybridHit, MemoryHybridQuery};
use crate::scope::MEMORY_GLOBAL_NAMESPACE_REF;

pub(crate) const BM25_K1: f32 = 1.2;
pub(crate) const BM25_B: f32 = 0.75;
pub(crate) const OVERLAY_TAG: u32 = 0x8000_0000;
pub(crate) type LexRank = (usize, f32, bool);
pub(crate) type VecRank = (usize, f32);

/// Overlay 中的一条活跃未压实卡片（预计算词表、L1 token 数与文档长度，查询期零分词分配）。
#[derive(Debug, Clone)]
pub(crate) struct OverlayCard {
    /// 卡片完整内容。
    pub card: Arc<MemoryCard>,
    pub(crate) l1_tokens: u32,
    pub(crate) token_tf: HashMap<String, f32>,
    pub(crate) trig_tf: HashMap<String, f32>,
    pub(crate) doc_len: f32,
}

impl OverlayCard {
    pub(crate) fn from_arc(card: Arc<MemoryCard>) -> Self {
        let (token_tf, trig_tf, doc_len) = crate::retrieval::sidecar_build::card_token_maps(&card);
        let l1_tokens = crate::card::types::estimate_l1_tokens(
            &crate::retrieval::knapsack::render_card_l1_text(
                card.kind.as_str(),
                &card.title,
                &card.summary,
            ),
        );
        Self {
            card,
            l1_tokens,
            token_tf,
            trig_tf,
            doc_len,
        }
    }
}

/// 内存增量层：只保存「当前磁盘表」与「当前已挂载代际」的精确差集，天然幂等。
#[derive(Debug, Default)]
pub(crate) struct OverlayState {
    /// 新增或内容/状态变更的活跃卡片（key 为 `uri`）。
    pub upserts: HashMap<String, OverlayCard>,
    /// 已删除、遗忘或归档的卡片 URI（用于屏蔽旧代际残留行）。
    pub removed_uris: HashSet<String>,
    /// 单调递增变更序号。
    pub dirty_seq: u64,
}

pub(crate) fn active_now(card: &MemoryCard, table: &CardTableSnapshot) -> bool {
    !card.archived && !table.is_superseded(card)
}

pub(crate) fn scope_matches_str(
    ns: &str,
    is_personal: bool,
    user_hash: u32,
    query: &MemoryHybridQuery,
) -> bool {
    let Some(sc) = query.scope.as_ref() else {
        return true;
    };
    let target_ns = sc.namespace_ref.trim();
    if target_ns == MEMORY_GLOBAL_NAMESPACE_REF {
        if !is_personal {
            return false;
        }
    } else if !target_ns.is_empty() && target_ns != ns {
        return false;
    }
    if let Some(want_hash) = sc
        .user_ref
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(|u| user_ref_hash(Some(u)))
        && want_hash != user_hash
    {
        return false;
    }
    true
}

pub(crate) fn bm25_norm(tf: f32, doc_len: f32, avg_doc_len: f32) -> f32 {
    tf * (BM25_K1 + 1.0) / (tf + BM25_K1 * (1.0 - BM25_B + BM25_B * doc_len / avg_doc_len))
}

pub(crate) fn fused_score(
    text_part: f32,
    vec_part: f32,
    trig_bonus: f32,
    card: &MemoryCard,
    stats: CardLiveStats,
    now_ms: u64,
) -> f32 {
    let view = crate::aging::CardAgingView {
        kind: card.kind,
        updated_at_ms: card.updated_at_ms,
        last_active_at_ms: stats.last_active_ms.max(card.updated_at_ms),
        confidence_bp: card.confidence_bp,
        importance_bp: card.importance_bp,
        archived: false,
    };
    let decay_factor = crate::aging::decayed_score_basis_points_view(&view, now_ms) as f32
        / (card.confidence_bp.min(10_000) as f32 * card.importance_bp.min(10_000) as f32
            / 10_000.0)
            .max(1.0);
    (text_part + vec_part + trig_bonus) * (0.7 + 0.3 * decay_factor.clamp(0.4, 1.0))
}

pub(crate) fn build_hit(
    r: &RankedRef<'_>,
    table: &CardTableSnapshot,
    now_ms: u64,
) -> MemoryHybridHit {
    let superseding = table.superseding_card(r.card);
    let record = r.card.to_record(now_ms, superseding, r.stat);
    MemoryHybridHit {
        record,
        score_basis_points: (r.fused * 1_200.0).round().clamp(1.0, 10_000.0) as u16,
        text_score: r.lr.map(|(_, s, _)| s),
        vector_distance: r.vr.map(|(_, d)| d),
        text_rank: r.lr.map(|(rank, _, _)| rank),
        vector_rank: r.vr.map(|(rank, _)| rank),
        explain: MemoryHybridExplain {
            text_component_basis_points: r
                .lr
                .map_or(0, |(_, s, _)| (s * 500.0).clamp(0.0, 10_000.0) as u16),
            vector_component_basis_points: r.vr.map_or(0, |(_, d)| {
                ((1.0 - d) * 10_000.0).clamp(0.0, 10_000.0) as u16
            }),
            governance_component_basis_points: 1_000,
            weights: "bm25+vector+gentle_decay",
        },
    }
}

/// 内部融合排序行：在真正组装 `MemoryHybridHit` 前零字符串分配、零卡片克隆。
pub(crate) struct RankedRef<'a> {
    pub(crate) fused: f32,
    pub(crate) id: u32,
    pub(crate) ts: u64,
    pub(crate) card: &'a MemoryCard,
    pub(crate) stat: CardLiveStats,
    pub(crate) is_overlay: bool,
    pub(crate) l1_tokens: u32,
    pub(crate) is_anchor: bool,
    pub(crate) lr: Option<LexRank>,
    pub(crate) vr: Option<VecRank>,
}
