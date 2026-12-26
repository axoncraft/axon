//! 七步无锁混合检索流水线：不可变侧车快照 + `ArcSwap` Overlay 双结构合并视图（热路径零全表扫描重建）。

use crate::retrieval::pipeline_types::{
    LexRank, OVERLAY_TAG, OverlayCard, RankedRef, VecRank, active_now, bm25_norm, build_hit,
    scope_matches_str,
};
use axon_memory_mmap::layout::FLAG_PALACE_ANCHOR;
use axon_memory_simd::quantize_sym_i8;
use std::sync::Arc;

use crate::card::types::{CardLiveStats, MemoryCard};
use crate::embedding::{MemoryVectorStore, cosine_distance};
use crate::index::tokenize::tokenize_text;
use crate::library::{CardTableSnapshot, LibraryRuntime};
use crate::retrieval::knapsack::{TOKEN_BUDGET_CANDIDATE_POOL, select_budget_candidates};
use crate::retrieval::sidecar_build::{kind_to_u8, user_ref_hash};
use crate::retrieval::sidecar_snapshot::IndexSnapshot;
use crate::retrieval::{MemoryHybridHit, MemoryHybridQuery};
use crate::scope::MEMORY_GLOBAL_NAMESPACE_REF;
use crate::storage::stats_wal::{global_stats, merge_card_stats};

/// 侧车 + Overlay 七步混合检索入口（热路径零文件系统调用、零全表克隆、零卡片正文深拷贝）。
pub fn search_sidecar(
    lib: &LibraryRuntime,
    snap: &IndexSnapshot,
    table: &Arc<CardTableSnapshot>,
    query: &MemoryHybridQuery,
    query_embedding: Option<&[f32]>,
    vector_store: &MemoryVectorStore,
) -> Vec<MemoryHybridHit> {
    // 1. 位字预过滤 + Overlay 差集扣除（全程按 u64 字运算，避免 RoaringBitmap 克隆与逐行迭代分配）
    let word_len = snap.record_count().div_ceil(64);
    let hot_masks = snap.hot_word_masks();
    let mut mask_words = hot_masks.recallable_words.clone();
    mask_words.resize(word_len, 0);
    if let Some(kinds) = query.kinds.as_ref() {
        if kinds.is_empty() {
            return Vec::new();
        }
        for (wi, dst) in mask_words.iter_mut().enumerate() {
            let mut kw = 0_u64;
            for k in kinds {
                let ki = usize::from(kind_to_u8(*k));
                if let Some(w) = hot_masks.kind_words.get(ki).and_then(|v| v.get(wi)) {
                    kw |= *w;
                }
            }
            *dst &= kw;
        }
    }
    if let Some(mod_filter) = query
        .modality
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match snap.modality_words(mod_filter) {
            Some(mw) => {
                for (dst, src) in mask_words.iter_mut().zip(mw.iter()) {
                    *dst &= *src;
                }
            }
            None => mask_words.fill(0),
        }
    }

    let ov = lib.overlay.load_full();
    if !ov.removed_uris.is_empty() || !ov.upserts.is_empty() {
        for uri in ov.removed_uris.iter().chain(ov.upserts.keys()) {
            if let Some(row) = snap.row_for_uri(uri) {
                let wi = (row >> 6) as usize;
                if let Some(dst) = mask_words.get_mut(wi) {
                    *dst &= !(1_u64 << (row & 63));
                }
            }
        }
    }

    let need_row_filter = query.scope.is_some() || query.time_range.is_some();
    if need_row_filter {
        let want_hash = query.scope.as_ref().and_then(|sc| {
            sc.user_ref
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(|u| user_ref_hash(Some(u)))
        });
        let scope_only_ns = query
            .scope
            .as_ref()
            .map(|sc| sc.namespace_ref.trim())
            .filter(|ns| !ns.is_empty() && *ns != MEMORY_GLOBAL_NAMESPACE_REF);
        let only_personal = query
            .scope
            .as_ref()
            .is_some_and(|sc| sc.namespace_ref.trim() == MEMORY_GLOBAL_NAMESPACE_REF);
        if only_personal {
            for (dst, src) in mask_words.iter_mut().zip(hot_masks.personal_words.iter()) {
                *dst &= *src;
            }
        } else if let Some(want) = scope_only_ns {
            match snap.ns_words(want) {
                Some(ns_words) => {
                    for (dst, src) in mask_words.iter_mut().zip(ns_words.iter()) {
                        *dst &= *src;
                    }
                }
                None => mask_words.fill(0),
            }
        }
        if let Some(h) = want_hash {
            match snap.user_words(h) {
                Some(u_words) => {
                    for (dst, src) in mask_words.iter_mut().zip(u_words.iter()) {
                        *dst &= *src;
                    }
                }
                None => mask_words.fill(0),
            }
        }
        if let Some((s, e)) = query.time_range {
            let updated_ats = snap.updated_ats();
            for (wi, dst) in mask_words.iter_mut().enumerate() {
                let mut w = *dst;
                while w != 0 {
                    let bit = w.trailing_zeros() as usize;
                    w &= w - 1;
                    let row = (wi << 6) + bit;
                    if row >= snap.record_count() {
                        break;
                    }
                    let ts = updated_ats.get(row).copied().unwrap_or(0) as i64;
                    if ts < s || ts > e {
                        *dst &= !(1_u64 << bit);
                    }
                }
            }
        }
    }

    let overlay_active: Vec<&OverlayCard> = ov
        .upserts
        .values()
        .filter(|oc| {
            active_now(&oc.card, table)
                && query
                    .kinds
                    .as_ref()
                    .is_none_or(|ks| ks.contains(&oc.card.kind))
                && query
                    .modality
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_none_or(|m| oc.card.modality.eq_ignore_ascii_case(m))
                && query.time_range.is_none_or(|(s, e)| {
                    let ts = oc.card.updated_at_ms as i64;
                    ts >= s && ts <= e
                })
                && scope_matches_str(
                    &oc.card.namespace_ref,
                    oc.card.is_personal(),
                    user_ref_hash(oc.card.user_ref.as_deref()),
                    query,
                )
        })
        .collect();
    let base_len: usize = mask_words.iter().map(|w| w.count_ones() as usize).sum();
    if base_len == 0 && overlay_active.is_empty() {
        return Vec::new();
    }

    let eff_limit = if query.max_tokens.is_some() {
        query.limit.max(TOKEN_BUDGET_CANDIDATE_POOL)
    } else {
        query.limit
    };
    let candidate_limit = (eff_limit * 4).clamp(64, 128);

    // 平均文档长度沿用可召回基线口径的 O(1) 近似
    let (_, base_recallable_sum) = snap.doc_len_sums();
    let recallable_cnt = snap.recallable_bits.len().max(1) as f32;
    let base_avg_len = (base_recallable_sum as f32 / recallable_cnt).max(1.0);
    let overlay_len_sum: f32 = overlay_active.iter().map(|oc| oc.doc_len).sum();
    let total_docs = (base_len + overlay_active.len()).max(1) as f32;
    let avg_doc_len = ((base_avg_len * base_len as f32 + overlay_len_sum) / total_docs).max(1.0);

    // 2. 关键词路（排序去重替代 HashSet 分配；base 与 overlay 按 (score desc, id asc) 归并）
    let mut query_tokens = tokenize_text(&query.query_text);
    query_tokens.sort_unstable();
    query_tokens.dedup();
    let mut df_overlay = vec![0_usize; query_tokens.len()];
    for oc in &overlay_active {
        for (ti, token) in query_tokens.iter().enumerate() {
            if oc.token_tf.get(token.as_str()).is_some_and(|tf| *tf > 0.0) {
                df_overlay[ti] += 1;
            }
        }
    }
    let mut df_base = vec![0_usize; query_tokens.len()];
    let mut base_lex: Vec<(u32, f32, bool, u16, f32)> = Vec::with_capacity(candidate_limit);
    let mut query_idf_total = 0.0_f32;
    let all_rows_active = base_len == snap.record_count();
    let qv_opt = query_embedding.filter(|v| !v.is_empty());
    let mut base_vec: Vec<(u32, f32)> = Vec::new();
    if let Some(qv) = qv_opt
        && base_len >= 4_096
        && snap.dim() == qv.len()
    {
        let q_norm = qv.iter().map(|x| x * x).sum::<f32>().sqrt();
        let q_sq8 = quantize_sym_i8(qv);
        rayon::join(
            || {
                snap.score_bm25_topk(
                    &query_tokens,
                    &mask_words,
                    all_rows_active,
                    &mut df_base,
                    &df_overlay,
                    total_docs,
                    avg_doc_len,
                    candidate_limit,
                    &mut query_idf_total,
                    &mut base_lex,
                );
            },
            || {
                let coarse = snap.vector_topk_sq8_words(&q_sq8, &mask_words, candidate_limit);
                base_vec.reserve(coarse.len());
                for (row, _) in coarse {
                    base_vec.push((row, snap.f16_cosine_distance(row, qv, q_norm)));
                }
            },
        );
    } else {
        snap.score_bm25_topk(
            &query_tokens,
            &mask_words,
            all_rows_active,
            &mut df_base,
            &df_overlay,
            total_docs,
            avg_doc_len,
            candidate_limit,
            &mut query_idf_total,
            &mut base_lex,
        );
        if let Some(qv) = qv_opt
            && snap.dim() == qv.len()
        {
            let q_norm = qv.iter().map(|x| x * x).sum::<f32>().sqrt();
            let q_sq8 = quantize_sym_i8(qv);
            let coarse = snap.vector_topk_sq8_words(&q_sq8, &mask_words, candidate_limit);
            base_vec.reserve(coarse.len());
            for (row, _) in coarse {
                base_vec.push((row, snap.f16_cosine_distance(row, qv, q_norm)));
            }
        }
    }
    let mut overlay_lex: Vec<(u32, f32, bool, u16, f32)> = Vec::new();
    for (oi, oc) in overlay_active.iter().enumerate() {
        let mut score = 0.0_f32;
        let mut trig = false;
        let mut info_hits = 0_u16;
        let mut matched_idf = 0.0_f32;
        for (ti, token) in query_tokens.iter().enumerate() {
            let ttf = oc.token_tf.get(token.as_str()).copied().unwrap_or(0.0);
            let trtf = oc.trig_tf.get(token.as_str()).copied().unwrap_or(0.0);
            if trtf > 0.0 {
                trig = true;
            }
            if ttf > 0.0 {
                let df = (df_base[ti] + df_overlay[ti]).max(1) as f32;
                let idf = ((total_docs - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.0);
                score += idf * bm25_norm(ttf, oc.doc_len, avg_doc_len);
                if token.chars().count() >= 2 {
                    info_hits = info_hits.saturating_add(1);
                    matched_idf += idf;
                }
            }
        }
        if score > 0.0 {
            overlay_lex.push((OVERLAY_TAG | oi as u32, score, trig, info_hits, matched_idf));
        }
    }
    overlay_lex.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut lex_top: Vec<(u32, LexRank)> = Vec::with_capacity(candidate_limit);
    let (mut bi, mut oi) = (0_usize, 0_usize);
    while lex_top.len() < candidate_limit && (bi < base_lex.len() || oi < overlay_lex.len()) {
        let take_base = if bi >= base_lex.len() {
            false
        } else if oi >= overlay_lex.len() {
            true
        } else {
            let b = &base_lex[bi];
            let o = &overlay_lex[oi];
            b.1.total_cmp(&o.1).then_with(|| o.0.cmp(&b.0)).is_ge()
        };
        let rank = lex_top.len() + 1;
        if take_base {
            let (id, score, trig, ih, mi) = base_lex[bi];
            bi += 1;
            lex_top.push((id, (rank, score, trig, ih, mi)));
        } else {
            let (id, score, trig, ih, mi) = overlay_lex[oi];
            oi += 1;
            lex_top.push((id, (rank, score, trig, ih, mi)));
        }
    }
    lex_top.sort_unstable_by_key(|(id, _)| *id);

    // 3. 向量路
    let mut vec_top: Vec<(u32, (usize, f32))> = Vec::new();
    if let Some(qv) = qv_opt {
        let mut scored: Vec<(u32, f32)> = base_vec;
        for (oi, oc) in overlay_active.iter().enumerate() {
            if let Some(v) = vector_store
                .get(&oc.card.uri)
                .filter(|v| v.len() == qv.len())
            {
                scored.push((OVERLAY_TAG | oi as u32, cosine_distance(qv, &v)));
            }
        }
        scored.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(candidate_limit);
        vec_top.reserve(scored.len());
        for (rank, (id, dist)) in scored.into_iter().enumerate() {
            vec_top.push((id, (rank + 1, dist)));
        }
        vec_top.sort_unstable_by_key(|(id, _)| *id);
    }

    // 两路已按 id 升序且无重复，线性归并为唯一候选列表（替代两个 SipHash HashMap）
    let mut cands: Vec<(u32, Option<LexRank>, Option<VecRank>)> =
        Vec::with_capacity(lex_top.len() + vec_top.len());
    let (mut li, mut vi) = (0_usize, 0_usize);
    while li < lex_top.len() || vi < vec_top.len() {
        let take_l = if li >= lex_top.len() {
            false
        } else if vi >= vec_top.len() {
            true
        } else {
            lex_top[li].0 < vec_top[vi].0
        };
        if take_l {
            if let Some(&(id, lr)) = lex_top.get(li) {
                cands.push((id, Some(lr), None));
            }
            li += 1;
        } else if li < lex_top.len() && lex_top.get(li).map(|v| v.0) == vec_top.get(vi).map(|v| v.0)
        {
            if let (Some(&(id, lr)), Some(&(_, vr))) = (lex_top.get(li), vec_top.get(vi)) {
                cands.push((id, Some(lr), Some(vr)));
            }
            li += 1;
            vi += 1;
        } else {
            if let Some(&(id, vr)) = vec_top.get(vi) {
                cands.push((id, None, Some(vr)));
            }
            vi += 1;
        }
    }

    let lr_for = |id: u32| {
        lex_top
            .binary_search_by_key(&id, |(k, _)| *k)
            .ok()
            .and_then(|i| lex_top.get(i).map(|(_, v)| *v))
    };
    let vr_for = |id: u32| {
        vec_top
            .binary_search_by_key(&id, |(k, _)| *k)
            .ok()
            .and_then(|i| vec_top.get(i).map(|(_, v)| *v))
    };

    let watermark = snap.wal_offset();
    global_stats().with_live_deltas(&lib.library_root, watermark, |deltas| {
        let stats_for_card = |row_opt: Option<u32>, card: &MemoryCard| -> CardLiveStats {
            merge_card_stats(
                row_opt.map(|row| snap.stats_row(row)),
                deltas.get(&card.card_id).copied().unwrap_or_default(),
                card.updated_at_ms,
            )
        };

        // 4. 融合打分（借用 table 与 overlay 中的 Arc<MemoryCard>，不克隆正文；统一校准 RRF+噪声闸门）
        let has_query_embedding = query_embedding.is_some_and(|v| !v.is_empty());
        let query_info_count = query_tokens
            .iter()
            .filter(|t| t.chars().count() >= 2)
            .count();
        let matched_routes = lib.matched_palace_routes(&query.query_text);
        let mut ranked: Vec<RankedRef> = Vec::with_capacity(cands.len());
        for &(id, lr, vr) in &cands {
            if lr.is_none() && vr.is_none_or(|(_, d)| d > 0.55) {
                continue;
            }
            let (card_ref, is_overlay, l1_tokens, is_anchor, row_opt) = if (id & OVERLAY_TAG) == 0 {
                if (id as usize) >= snap.record_count() {
                    continue;
                }
                let row_entry = &snap.path_metas()[id as usize];
                let uri = snap.pool_str_slice(row_entry.uri_off, row_entry.uri_len);
                let Some(entry_arc) = table.by_uri.get(uri) else {
                    continue;
                };
                (
                    &entry_arc.0,
                    false,
                    snap.l1_tokens_of_row(id),
                    snap.hot_flags(id) & FLAG_PALACE_ANCHOR != 0,
                    Some(id),
                )
            } else {
                let Some(oc) = overlay_active.get((id & !OVERLAY_TAG) as usize) else {
                    continue;
                };
                let old_row = snap.row_for_uri(&oc.card.uri);
                (
                    oc.card.as_ref(),
                    true,
                    oc.l1_tokens,
                    oc.card.palace_anchor,
                    old_row,
                )
            };
            let st = stats_for_card(row_opt, card_ref);
            let text_part = lr.map_or(0.0, |(_, s, _, _, _)| s);
            let lex_rank = lr.map(|(r, _, _, _, _)| r);
            let vec_dist = vr.map(|(_, d)| d);
            let vec_rank = vr.map(|(r, _)| r);
            let trig_hit = lr.is_some_and(|(_, _, t, _, _)| t);
            let info_hits = lr.map_or(0, |(_, _, _, ih, _)| ih);
            let matched_idf = lr.map_or(0.0, |(_, _, _, _, mi)| mi);
            let route_hit = crate::retrieval::card_matches_palace_routes(
                &card_ref.palace_loci,
                &matched_routes,
            );
            let mut fused = crate::retrieval::pipeline_types::fused_score_with_ranks(
                text_part,
                lex_rank,
                vec_dist,
                vec_rank,
                has_query_embedding,
                trig_hit,
                route_hit,
                card_ref,
                st,
                query.now_ms,
            );
            let intent = crate::index::tokenize::detect_query_intent(&query.query_text);
            let intent_mult = match intent {
                crate::index::tokenize::QueryIntent::DebugFix
                    if card_ref.kind == axon_domain::MemoryKind::Experience
                        || !card_ref.anti_pattern.trim().is_empty() =>
                {
                    1.08
                }
                crate::index::tokenize::QueryIntent::Procedure
                    if card_ref.kind == axon_domain::MemoryKind::Procedure =>
                {
                    1.08
                }
                crate::index::tokenize::QueryIntent::Preference
                    if matches!(
                        card_ref.kind,
                        axon_domain::MemoryKind::Preference | axon_domain::MemoryKind::Profile
                    ) =>
                {
                    1.08
                }
                _ => 1.0,
            };
            fused = (fused * intent_mult).min(1.0);
            let full_query_match =
                query_info_count > 0 && usize::from(info_hits) >= query_info_count;
            if total_docs >= 16.0 && !is_anchor && !route_hit && !trig_hit && !full_query_match {
                if fused < 0.16 {
                    continue;
                }
                if !has_query_embedding && query_info_count >= 3 {
                    if info_hits == 0 {
                        continue;
                    }
                    if query_idf_total > 0.0
                        && (matched_idf / query_idf_total) < 0.22
                        && fused < 0.35
                    {
                        continue;
                    }
                }
            }
            let up_disp = crate::retrieval::pipeline_graph::has_disputed_upstream(
                card_ref,
                table,
                snap,
                &stats_for_card,
            );
            if up_disp {
                fused *= 0.82;
            }
            ranked.push(RankedRef {
                fused,
                id,
                ts: card_ref.updated_at_ms,
                card: card_ref,
                stat: st,
                is_overlay,
                l1_tokens,
                is_anchor,
                upstream_disputed: up_disp,
                lr,
                vr,
            });
        }
        let sort_ranked = |rows: &mut Vec<RankedRef>| {
            rows.sort_by(|a, b| {
                b.fused
                    .total_cmp(&a.fused)
                    .then_with(|| b.ts.cmp(&a.ts))
                    .then_with(|| a.id.cmp(&b.id))
            });
        };
        sort_ranked(&mut ranked);

        // 5. 质量感知双向图谱扩散（含 Overlay 种子）+ 轻量软 MMR 多样性去重
        crate::retrieval::pipeline_graph::spread_graph_candidates(
            &mut ranked,
            snap,
            table,
            &overlay_active,
            &mask_words,
            query.now_ms,
            &lr_for,
            &vr_for,
            &stats_for_card,
        );
        sort_ranked(&mut ranked);
        crate::retrieval::pipeline_graph::diversify_ranked_candidates(&mut ranked);

        // 6 & 7. Token 背包或 limit 截断 + 组装结果（只组装最终入选的少量卡片）
        if let Some(budget) = query.max_tokens {
            let pool_n = ranked.len().min(TOKEN_BUDGET_CANDIDATE_POOL);
            let pool_slice = &ranked[..pool_n];
            let cand_meta: Vec<(u32, bool)> = pool_slice
                .iter()
                .map(|r| (r.l1_tokens, r.is_anchor))
                .collect();
            let chosen = select_budget_candidates(&cand_meta, budget);
            let mut out: Vec<MemoryHybridHit> = Vec::with_capacity(chosen.len().min(query.limit));
            for pos in chosen.into_iter().take(query.limit) {
                if let Some(r) = pool_slice.get(pos) {
                    out.push(build_hit(r, table, query.now_ms));
                }
            }
            return out;
        }

        let mut hits: Vec<MemoryHybridHit> = Vec::with_capacity(query.limit.min(ranked.len()));
        for r in &ranked {
            hits.push(build_hit(r, table, query.now_ms));
            if hits.len() >= query.limit {
                break;
            }
        }
        hits
    })
}
