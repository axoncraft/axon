//! 质量感知双向图谱扩散（支持 Overlay 未压实新卡种子）与轻量软 MMR 多样性重排。

use std::collections::{HashSet, VecDeque};

use axon_memory_mmap::layout::FLAG_PALACE_ANCHOR;

use crate::card::types::{CardLiveStats, MemoryCard};
use crate::index::tokenize::informative_tokens;
use crate::library::CardTableSnapshot;
use crate::retrieval::pipeline_types::{OVERLAY_TAG, OverlayCard, RankedRef};
use crate::retrieval::sidecar_snapshot::IndexSnapshot;

fn edge_type_factor(edge_type: u8) -> f32 {
    match edge_type {
        0 => 1.00, // DependsOn
        3 => 0.95, // CausedBy
        5 => 0.90, // CoActivated (Hebbian)
        2 => 0.85, // DerivedFrom
        4 => 0.45, // SharedTag (仅限 1 跳)
        _ => 0.0,  // Supersedes 或未知边跳过
    }
}

fn target_quality_factor(card: &MemoryCard, stats: CardLiveStats, now_ms: u64) -> f32 {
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
    let decayed = crate::aging::decayed_score_basis_points_view(&view, now_ms) as f32 / 10_000.0;
    let disputed_mult = if !card.palace_anchor && eff_conf < 4_000 {
        0.35
    } else {
        1.0
    };
    (decayed * disputed_mult).clamp(0.10, 1.0)
}

/// 沿直接 `depends_on` 检测上游活跃卡是否处于争议态（`effective_confidence < 4000`）。
pub(crate) fn has_disputed_upstream<F>(
    card: &MemoryCard,
    table: &CardTableSnapshot,
    snap: &IndexSnapshot,
    stats_for_card: &F,
) -> bool
where
    F: Fn(Option<u32>, &MemoryCard) -> CardLiveStats,
{
    for dep_uri in &card.depends_on {
        let Some((dep_card, _)) = table.find_by_uri(dep_uri) else {
            continue;
        };
        if dep_card.archived || dep_card.palace_anchor || table.is_superseded(dep_card) {
            continue;
        }
        let row = snap.row_for_uri(dep_uri);
        let st = stats_for_card(row, dep_card);
        let eff_conf = (i32::from(dep_card.confidence_bp) + i32::from(st.confidence_offset_bp))
            .clamp(1_000, 10_000) as u16;
        if eff_conf < 4_000 {
            return true;
        }
    }
    false
}

/// 执行 1-2 跳质量感知双向图谱扩散（含 Overlay 未压实新卡种子与边类型权重分化）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn spread_graph_candidates<'a, FL, FV, FS>(
    ranked: &mut Vec<RankedRef<'a>>,
    snap: &IndexSnapshot,
    table: &'a CardTableSnapshot,
    overlay_active: &[&'a OverlayCard],
    mask_words: &[u64],
    now_ms: u64,
    lr_for: &FL,
    vr_for: &FV,
    stats_for_card: &FS,
) where
    FL: Fn(u32) -> Option<(usize, f32, bool, u16, f32)>,
    FV: Fn(u32) -> Option<(usize, f32)>,
    FS: Fn(Option<u32>, &MemoryCard) -> CardLiveStats,
{
    const MAX_SPREAD: usize = 8;
    let mut known_uris: HashSet<&'a str> = ranked.iter().map(|r| r.card.uri.as_str()).collect();
    let mut visited_uris: HashSet<&'a str> = known_uris.clone();
    let mut spread: Vec<RankedRef<'a>> = Vec::new();
    let mut frontier: VecDeque<(Option<u32>, &'a MemoryCard, f32, usize)> = VecDeque::new();
    for r in ranked.iter().take(5) {
        let row = if r.is_overlay {
            snap.row_for_uri(&r.card.uri)
        } else {
            Some(r.id)
        };
        frontier.push_back((row, r.card, r.fused, 1));
    }

    while let Some((row_opt, seed_card, seed_score, hop)) = frontier.pop_front() {
        if hop > 2 || spread.len() >= MAX_SPREAD {
            continue;
        }
        // 1. 侧车节点双向 CSR 扩散
        if let Some(seed_row) = row_opt {
            for edge in snap
                .edges_of(seed_row)
                .iter()
                .chain(snap.in_edges_of(seed_row).iter())
            {
                if spread.len() >= MAX_SPREAD {
                    break;
                }
                let ef = edge_type_factor(edge.edge_type);
                if ef <= 0.0 || (edge.edge_type == 4 && hop > 1) {
                    continue;
                }
                let word = mask_words
                    .get((edge.target >> 6) as usize)
                    .copied()
                    .unwrap_or(0);
                if (word & (1_u64 << (edge.target & 63))) == 0 {
                    continue;
                }
                let target_uri = snap.uri_of(edge.target);
                let Some((card_ref, _)) = table.find_by_uri(target_uri) else {
                    continue;
                };
                if !visited_uris.insert(card_ref.uri.as_str()) {
                    continue;
                }
                let st = stats_for_card(Some(edge.target), card_ref);
                let hop_mult = if hop == 1 { 0.72 } else { 0.50 };
                let q_mult = target_quality_factor(card_ref, st, now_ms);
                let spread_score =
                    (seed_score * hop_mult * ef * q_mult * (f32::from(edge.weight_q8) / 255.0))
                        .clamp(0.0, 0.99);
                let up_disp = has_disputed_upstream(card_ref, table, snap, stats_for_card);
                if known_uris.insert(card_ref.uri.as_str()) {
                    spread.push(RankedRef {
                        fused: if up_disp {
                            spread_score * 0.82
                        } else {
                            spread_score
                        },
                        id: edge.target,
                        ts: card_ref.updated_at_ms,
                        card: card_ref,
                        stat: st,
                        is_overlay: false,
                        l1_tokens: snap.l1_tokens_of_row(edge.target),
                        is_anchor: snap.hot_flags(edge.target) & FLAG_PALACE_ANCHOR != 0,
                        upstream_disputed: up_disp,
                        lr: lr_for(edge.target),
                        vr: vr_for(edge.target),
                    });
                }
                if edge.edge_type != 4 && hop < 2 {
                    frontier.push_back((Some(edge.target), card_ref, seed_score * 0.75, hop + 1));
                }
            }
        }
        // 2. Overlay / 卡片显式边扩散（刚写入未压实的新卡也可作为种子扩散）
        let mut try_push_uri = |target_uri: &str, ef: f32| {
            if spread.len() >= MAX_SPREAD {
                return;
            }
            let Some((card_ref, _)) = table.find_by_uri(target_uri) else {
                return;
            };
            if card_ref.archived
                || table.is_superseded(card_ref)
                || !visited_uris.insert(card_ref.uri.as_str())
            {
                return;
            }
            let t_row = snap.row_for_uri(target_uri);
            let st = stats_for_card(t_row, card_ref);
            let hop_mult = if hop == 1 { 0.72 } else { 0.50 };
            let q_mult = target_quality_factor(card_ref, st, now_ms);
            let spread_score = (seed_score * hop_mult * ef * q_mult * 0.85).clamp(0.0, 0.99);
            let up_disp = has_disputed_upstream(card_ref, table, snap, stats_for_card);
            if known_uris.insert(card_ref.uri.as_str()) {
                let (id, is_overlay, l1_tokens) = match t_row {
                    Some(r) => (r, false, snap.l1_tokens_of_row(r)),
                    None => (OVERLAY_TAG, true, 64),
                };
                spread.push(RankedRef {
                    fused: if up_disp {
                        spread_score * 0.82
                    } else {
                        spread_score
                    },
                    id,
                    ts: card_ref.updated_at_ms,
                    card: card_ref,
                    stat: st,
                    is_overlay,
                    l1_tokens,
                    is_anchor: card_ref.palace_anchor,
                    upstream_disputed: up_disp,
                    lr: t_row.and_then(lr_for),
                    vr: t_row.and_then(vr_for),
                });
            }
            if hop < 2 {
                frontier.push_back((t_row, card_ref, seed_score * 0.75, hop + 1));
            }
        };
        for u in &seed_card.depends_on {
            try_push_uri(u, 1.00);
        }
        for u in &seed_card.caused_by {
            try_push_uri(u, 0.95);
        }
        for u in &seed_card.derived_from {
            try_push_uri(u, 0.85);
        }
        for oc in overlay_active {
            if oc.card.depends_on.iter().any(|u| u == &seed_card.uri)
                || oc.card.caused_by.iter().any(|u| u == &seed_card.uri)
                || oc.card.derived_from.iter().any(|u| u == &seed_card.uri)
            {
                try_push_uri(&oc.card.uri, 0.90);
            }
        }
    }
    ranked.extend(spread);
}

/// 轻量软 MMR 多样性去重：仅对前 24 条候选检测同 kind 高度相似项（锚点豁免），降权 0.60 后重排。
pub(crate) fn diversify_ranked_candidates(ranked: &mut [RankedRef<'_>]) {
    let inspect_n = ranked.len().min(24);
    if inspect_n < 2 {
        return;
    }
    let token_sets: Vec<HashSet<String>> = ranked[..inspect_n]
        .iter()
        .map(|r| {
            let text = format!("{} {}", r.card.title, r.card.summary);
            informative_tokens(&text).into_iter().collect()
        })
        .collect();
    let mut kept_indices: Vec<usize> = Vec::with_capacity(inspect_n);
    for i in 0..inspect_n {
        if ranked[i].is_anchor || token_sets[i].is_empty() {
            kept_indices.push(i);
            continue;
        }
        let redundant = kept_indices.iter().any(|&k| {
            if ranked[k].card.kind != ranked[i].card.kind || token_sets[k].is_empty() {
                return false;
            }
            let shared = token_sets[i]
                .iter()
                .filter(|t| token_sets[k].contains(*t))
                .count();
            let union = token_sets[i].len() + token_sets[k].len() - shared;
            union > 0 && (shared as f32 / union as f32) >= 0.72
        });
        if redundant {
            ranked[i].fused *= 0.60;
        }
        kept_indices.push(i);
    }
    ranked.sort_by(|a, b| {
        b.fused
            .total_cmp(&a.fused)
            .then_with(|| b.ts.cmp(&a.ts))
            .then_with(|| a.id.cmp(&b.id))
    });
}
