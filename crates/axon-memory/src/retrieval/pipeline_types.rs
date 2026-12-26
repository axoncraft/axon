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

/// 统一尺度混合打分（消除单卡 `vec_dist.is_none()` 切换权重导致的排序倒挂）。
pub(crate) fn fused_score(
    text_part: f32,
    vec_dist: Option<f32>,
    trig_hit: bool,
    card: &MemoryCard,
    stats: CardLiveStats,
    now_ms: u64,
) -> f32 {
    fused_score_with_ranks(
        text_part,
        None,
        vec_dist,
        None,
        vec_dist.is_some(),
        trig_hit,
        false,
        card,
        stats,
        now_ms,
    )
}

/// 带排名、精确命中与宫殿路线标识的统一 RRF + 校准相似度融合打分。
#[allow(clippy::too_many_arguments)]
pub(crate) fn fused_score_with_ranks(
    text_part: f32,
    lex_rank: Option<usize>,
    vec_dist: Option<f32>,
    vec_rank: Option<usize>,
    has_query_embedding: bool,
    exact_hit: bool,
    route_hit: bool,
    card: &MemoryCard,
    stats: CardLiveStats,
    now_ms: u64,
) -> f32 {
    let eff_conf = (i32::from(card.confidence_bp) + i32::from(stats.confidence_offset_bp))
        .clamp(1_000, 10_000) as u16;
    let eff_imp = (i32::from(card.importance_bp) + i32::from(stats.importance_offset_bp))
        .clamp(1_000, 10_000) as u16;
    let view = crate::aging::CardAgingView {
        kind: card.kind,
        updated_at_ms: card.updated_at_ms,
        last_active_at_ms: stats.last_active_ms.max(card.updated_at_ms),
        confidence_bp: eff_conf,
        importance_bp: eff_imp,
        archived: false,
        palace_anchor: card.palace_anchor,
        success_count: stats.success_count,
        fail_count: stats.fail_count,
    };
    let text_norm = if text_part > 0.0 {
        text_part / (text_part + 4.0)
    } else {
        0.0
    };
    let lex_rrf = lex_rank.map_or(0.0, |r| 41.0 / (40.0 + r as f32));
    let lex_cal = if lex_rank.is_some() {
        (0.6 * text_norm + 0.4 * lex_rrf).min(1.0)
    } else {
        text_norm
    };
    let exact_bonus = if exact_hit { 0.12 } else { 0.0 };
    let base_rel = if has_query_embedding {
        let vec_cal = vec_dist.map_or(0.0, |d| {
            let s = (1.0 - d).clamp(0.0, 1.0);
            let rrf = vec_rank.map_or(0.0, |r| 41.0 / (40.0 + r as f32));
            if vec_rank.is_some() {
                (0.65 * s + 0.35 * rrf).min(1.0)
            } else {
                s
            }
        });
        (0.48 * lex_cal + 0.52 * vec_cal + exact_bonus).min(0.92)
    } else {
        (lex_cal + exact_bonus).min(0.92)
    };
    let rel = (base_rel + if route_hit { 0.08 } else { 0.0 }).min(1.0);
    let gov_base = crate::aging::decayed_score_basis_points_view(&view, now_ms) as f32 / 10_000.0;
    let exposure_penalty = if stats.unreferenced_streak >= 10 && stats.cited_count == 0 {
        0.85
    } else {
        1.0
    };
    let disputed_mult = if !card.palace_anchor && eff_conf < 4_000 {
        0.35
    } else {
        1.0
    };
    let feedback_mult = (1.0
        + 0.06 * (stats.success_count.min(10) as f32)
        + 0.04 * (stats.cited_count.min(10) as f32)
        - 0.14 * (stats.fail_count.min(6) as f32))
        .clamp(0.45, 1.35)
        * exposure_penalty
        * disputed_mult;
    let gov_score = (gov_base * feedback_mult).clamp(0.0, 1.0);
    let floor = if card.palace_anchor
        || matches!(
            card.kind,
            axon_domain::MemoryKind::Profile
                | axon_domain::MemoryKind::Preference
                | axon_domain::MemoryKind::Knowledge
                | axon_domain::MemoryKind::Procedure
        ) {
        0.80
    } else {
        0.55
    };
    (rel * (floor + (1.0 - floor) * gov_score)).clamp(0.0, 1.0)
}

pub(crate) fn build_hit(
    r: &RankedRef<'_>,
    table: &CardTableSnapshot,
    now_ms: u64,
) -> MemoryHybridHit {
    let superseding = table.superseding_card(r.card);
    let record = r.card.to_record(now_ms, superseding, r.stat);
    let eff_conf = (i32::from(r.card.confidence_bp) + i32::from(r.stat.confidence_offset_bp))
        .clamp(1_000, 10_000) as u16;
    let eff_imp = (i32::from(r.card.importance_bp) + i32::from(r.stat.importance_offset_bp))
        .clamp(1_000, 10_000) as u16;
    let gov_bp = crate::aging::decayed_score_basis_points_view(
        &crate::aging::CardAgingView {
            kind: r.card.kind,
            updated_at_ms: r.card.updated_at_ms,
            last_active_at_ms: r.stat.last_active_ms.max(r.card.updated_at_ms),
            confidence_bp: eff_conf,
            importance_bp: eff_imp,
            archived: false,
            palace_anchor: r.card.palace_anchor,
            success_count: r.stat.success_count,
            fail_count: r.stat.fail_count,
        },
        now_ms,
    );
    let weights = if r.vr.is_some() {
        "rrf+cal(0.48*lex+0.52*vec)*gov"
    } else {
        "rrf+cal(lex)*gov"
    };
    MemoryHybridHit {
        record,
        score_basis_points: (r.fused * 10_000.0).round().clamp(1.0, 10_000.0) as u16,
        text_score: r.lr.map(|(_, s, _)| s),
        vector_distance: r.vr.map(|(_, d)| d),
        text_rank: r.lr.map(|(rank, _, _)| rank),
        vector_rank: r.vr.map(|(rank, _)| rank),
        explain: MemoryHybridExplain {
            text_component_basis_points: r.lr.map_or(0, |(_, s, _)| {
                (s / (s + 4.0) * 10_000.0).clamp(0.0, 10_000.0) as u16
            }),
            vector_component_basis_points: r.vr.map_or(0, |(_, d)| {
                ((1.0 - d) * 10_000.0).clamp(0.0, 10_000.0) as u16
            }),
            governance_component_basis_points: gov_bp,
            weights,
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
