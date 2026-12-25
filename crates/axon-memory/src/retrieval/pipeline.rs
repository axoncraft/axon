//! 七步无锁混合检索流水线：不可变侧车快照 + `ArcSwap` Overlay 双结构合并视图（热路径零全表扫描重建）。

use crate::retrieval::pipeline_types::{
    LexRank, OVERLAY_TAG, OverlayCard, OverlayState, RankedRef, VecRank, active_now, bm25_norm,
    build_hit, fused_score, scope_matches_str,
};
use axon_memory_mmap::layout::{
    FLAG_ARCHIVED, FLAG_HAS_VECTOR, FLAG_PALACE_ANCHOR, FLAG_SUPERSEDED,
};
use axon_memory_simd::quantize_sym_i8;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::card::types::{CardLiveStats, MemoryCard, card_content_hash};
use crate::embedding::{MemoryVectorStore, cosine_distance};
use crate::index::tokenize::tokenize_text;
use crate::library::{CardTableSnapshot, LibraryRuntime};
use crate::retrieval::knapsack::{TOKEN_BUDGET_CANDIDATE_POOL, select_budget_candidates};
use crate::retrieval::sidecar_build::{kind_to_u8, user_ref_hash};
use crate::retrieval::sidecar_snapshot::IndexSnapshot;
use crate::retrieval::{MemoryHybridHit, MemoryHybridQuery};
use crate::scope::MEMORY_GLOBAL_NAMESPACE_REF;
use crate::storage::stats_wal::{global_stats, merge_card_stats};

impl LibraryRuntime {
    /// 幂等对齐内存 Overlay 与当前挂载代际 + 磁盘卡片表。
    ///
    /// 通过 `(table_revision, sidecar_epoch)` 组合键原子判重：组合键未变时零成本直接返回（一次原子读）。
    pub fn reconcile_overlay_if_needed_fast(&self) {
        let key = self.current_overlay_key();
        if self.reconciled_key.load(Ordering::Acquire) == key {
            return;
        }
        let Ok(_serial) = self.overlay_lock.lock() else {
            return;
        };
        if self.reconciled_key.load(Ordering::Acquire) == key {
            return;
        }
        self.reconcile_overlay_locked();
        self.reconciled_key.store(key, Ordering::Release);
    }

    fn reconcile_overlay_locked(&self) {
        let table = self.read_snapshot();
        let sidecar = self.sidecar.load_full();
        let prev = self.overlay.load_full();
        let mut next_upserts: HashMap<String, OverlayCard> = HashMap::new();
        let mut next_removed: HashSet<String> = HashSet::new();

        let Some(snap) = sidecar else {
            let dirty_seq = prev.dirty_seq.wrapping_add(1);
            self.overlay.store(Arc::new(OverlayState {
                upserts: next_upserts,
                removed_uris: next_removed,
                dirty_seq,
            }));
            return;
        };

        let vector_store = self.vector_store_ref.read().ok().and_then(|g| g.clone());
        let hot_metas = snap.hot_metas();
        let path_metas = snap.path_metas();
        for (row, pm) in path_metas.iter().enumerate() {
            let uri = snap.pool_str_slice(pm.uri_off, pm.uri_len);
            let hm = &hot_metas[row];
            let was_active = hm.flags & (FLAG_ARCHIVED | FLAG_SUPERSEDED) == 0;
            match table.find_by_uri(uri) {
                Some((card, _)) if active_now(card, &table) => {
                    let q8_now = ((u32::from(card.confidence_bp) * 255) / 10_000) as u8;
                    let current_hash = card_content_hash(card);
                    let vec_in_store = vector_store
                        .as_ref()
                        .is_some_and(|vs| vs.get(uri).is_some());
                    let vec_synced = (hm.flags & FLAG_HAS_VECTOR != 0) || !vec_in_store;
                    let unchanged = card.updated_at_ms == snap.updated_at(row as u32)
                        && snap.stats_row(row as u32).content_xxh3 == current_hash
                        && was_active
                        && vec_synced
                        && q8_now == hm.confidence_q8
                        && (hm.flags & FLAG_PALACE_ANCHOR != 0) == card.palace_anchor
                        && snap.namespace_of(row as u32) == card.namespace_ref;
                    if !unchanged {
                        let reused = prev
                            .upserts
                            .get(uri)
                            .filter(|p| {
                                p.card.updated_at_ms == card.updated_at_ms
                                    && card_content_hash(p.card.as_ref()) == current_hash
                            })
                            .cloned();
                        let oc =
                            reused.unwrap_or_else(|| OverlayCard::from_arc(Arc::new(card.clone())));
                        next_upserts.insert(uri.to_owned(), oc);
                    }
                }
                _ => {
                    if was_active {
                        next_removed.insert(uri.to_owned());
                    }
                }
            }
        }
        for (path, entry) in &table.cards_by_path {
            let card = &entry.0;
            let _ = path;
            if snap.row_for_uri(&card.uri).is_none()
                && !next_upserts.contains_key(&card.uri)
                && active_now(card, &table)
            {
                let current_hash = card_content_hash(card);
                let reused = prev
                    .upserts
                    .get(&card.uri)
                    .filter(|p| {
                        p.card.updated_at_ms == card.updated_at_ms
                            && card_content_hash(p.card.as_ref()) == current_hash
                    })
                    .cloned();
                let oc = reused.unwrap_or_else(|| OverlayCard::from_arc(Arc::new(card.clone())));
                next_upserts.insert(card.uri.clone(), oc);
            }
        }
        let upserts_changed = prev.upserts.len() != next_upserts.len()
            || next_upserts.iter().any(|(uri, oc)| {
                prev.upserts.get(uri).is_none_or(|old| {
                    card_content_hash(old.card.as_ref()) != card_content_hash(oc.card.as_ref())
                })
            });
        let changed = upserts_changed || prev.removed_uris != next_removed;
        self.overlay.store(Arc::new(OverlayState {
            upserts: next_upserts,
            removed_uris: next_removed,
            dirty_seq: if changed {
                prev.dirty_seq.wrapping_add(1)
            } else {
                prev.dirty_seq
            },
        }));
    }

    pub(crate) fn maybe_spawn_background_compact(&self, threshold: usize) {
        let pending = {
            let ov = self.overlay.load();
            ov.upserts.len() + ov.removed_uris.len()
        };
        if pending < threshold || self.compact_inflight.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = self.self_weak.get().cloned();
        std::thread::spawn(move || {
            if let Some(rt) = weak.and_then(|w| w.upgrade()) {
                let _ = rt.compact_now(false);
                rt.compact_inflight.store(false, Ordering::Release);
            }
        });
    }

    pub(crate) fn card_stats_with_snapshot(
        &self,
        card: &MemoryCard,
        snap: Option<&IndexSnapshot>,
    ) -> CardLiveStats {
        let base = snap
            .and_then(|cur| cur.row_for_uri(&card.uri))
            .zip(snap)
            .map(|(r, cur)| cur.stats_row(r))
            .filter(|s| s.content_xxh3 == card_content_hash(card));
        match snap {
            Some(cur) => {
                global_stats().with_live_deltas(&self.library_root, cur.wal_offset(), |m| {
                    merge_card_stats(
                        base,
                        m.get(&card.card_id).copied().unwrap_or_default(),
                        card.updated_at_ms,
                    )
                })
            }
            None => global_stats().with_live_deltas(
                &self.library_root,
                crate::storage::stats_wal::current_wal_offset(&self.library_root),
                |m| {
                    merge_card_stats(
                        base,
                        m.get(&card.card_id).copied().unwrap_or_default(),
                        card.updated_at_ms,
                    )
                },
            ),
        }
    }
}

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
    let mut mask_words = snap.recallable_words.clone();
    mask_words.resize(word_len, 0);
    if let Some(kinds) = query.kinds.as_ref() {
        if kinds.is_empty() {
            return Vec::new();
        }
        for (wi, dst) in mask_words.iter_mut().enumerate() {
            let mut kw = 0_u64;
            for k in kinds {
                let ki = usize::from(kind_to_u8(*k));
                if let Some(w) = snap.kind_words.get(ki).and_then(|v| v.get(wi)) {
                    kw |= *w;
                }
            }
            *dst &= kw;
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
            for (dst, src) in mask_words.iter_mut().zip(snap.personal_words.iter()) {
                *dst &= *src;
            }
        } else if let Some(want) = scope_only_ns {
            match snap.ns_words.get(want) {
                Some(ns_words) => {
                    for (dst, src) in mask_words.iter_mut().zip(ns_words.iter()) {
                        *dst &= *src;
                    }
                }
                None => mask_words.fill(0),
            }
        }
        if let Some(h) = want_hash {
            match snap.user_words.get(&h) {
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
    let candidate_limit = (eff_limit * 6).clamp(64, 1_200);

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
    let mut base_lex: Vec<(u32, f32, bool)> = Vec::with_capacity(candidate_limit);
    snap.score_bm25_topk(
        &query_tokens,
        &mask_words,
        &mut df_base,
        &df_overlay,
        total_docs,
        avg_doc_len,
        candidate_limit,
        &mut base_lex,
    );
    let mut overlay_lex: Vec<(u32, f32, bool)> = Vec::new();
    for (oi, oc) in overlay_active.iter().enumerate() {
        let mut score = 0.0_f32;
        let mut trig = false;
        for (ti, token) in query_tokens.iter().enumerate() {
            let ttf = oc.token_tf.get(token.as_str()).copied().unwrap_or(0.0);
            let trtf = oc.trig_tf.get(token.as_str()).copied().unwrap_or(0.0);
            if trtf > 0.0 {
                trig = true;
                score += 3.0 * trtf;
            }
            if ttf > 0.0 {
                let df = (df_base[ti] + df_overlay[ti]).max(1) as f32;
                let idf = ((total_docs - df + 0.5) / (df + 0.5) + 1.0).ln();
                score += idf * bm25_norm(ttf, oc.doc_len, avg_doc_len);
            }
        }
        if score > 0.0 {
            overlay_lex.push((OVERLAY_TAG | oi as u32, score, trig));
        }
    }
    overlay_lex.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut lex_top: Vec<(u32, (usize, f32, bool))> = Vec::with_capacity(candidate_limit);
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
            let (id, score, trig) = base_lex[bi];
            bi += 1;
            lex_top.push((id, (rank, score, trig)));
        } else {
            let (id, score, trig) = overlay_lex[oi];
            oi += 1;
            lex_top.push((id, (rank, score, trig)));
        }
    }
    lex_top.sort_unstable_by_key(|(id, _)| *id);

    // 3. 向量路
    let mut vec_top: Vec<(u32, (usize, f32))> = Vec::new();
    if let Some(qv) = query_embedding.filter(|v| !v.is_empty()) {
        let mut scored: Vec<(u32, f32)> = Vec::with_capacity(candidate_limit);
        let q_norm = qv.iter().map(|x| x * x).sum::<f32>().sqrt();
        if snap.dim() == qv.len() {
            let q_sq8 = quantize_sym_i8(qv);
            let coarse = snap.vector_topk_sq8_words(&q_sq8, &mask_words, candidate_limit);
            for (row, _) in coarse {
                scored.push((row, snap.f16_cosine_distance(row, qv, q_norm)));
            }
        }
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
        let stats_for_row = |row: u32, card: &MemoryCard| -> CardLiveStats {
            merge_card_stats(
                Some(snap.stats_row(row)),
                deltas.get(&card.card_id).copied().unwrap_or_default(),
                card.updated_at_ms,
            )
        };

        // 4. 融合打分（借用 table 与 overlay 中的 Arc<MemoryCard>，不克隆正文）
        let mut ranked: Vec<RankedRef> = Vec::with_capacity(cands.len());
        for &(id, lr, vr) in &cands {
            if lr.is_none() && vr.is_none_or(|(_, d)| d > 0.55) {
                continue;
            }
            if (id & OVERLAY_TAG) == 0 {
                if (id as usize) >= snap.record_count() {
                    continue;
                }
                let row_entry = &snap.path_metas()[id as usize];
                let uri = snap.pool_str_slice(row_entry.uri_off, row_entry.uri_len);
                let Some(entry_arc) = table.by_uri.get(uri) else {
                    continue;
                };
                let card_ref: &MemoryCard = &entry_arc.0;
                let st = stats_for_row(id, card_ref);
                let text_part = lr.map_or(0.0, |(_, s, _)| s);
                let vec_dist = vr.map(|(_, d)| d);
                let trig_hit = lr.is_some_and(|(_, _, t)| t);
                let fused = fused_score(text_part, vec_dist, trig_hit, card_ref, st, query.now_ms);
                let ts = card_ref.updated_at_ms;
                ranked.push(RankedRef {
                    fused,
                    id,
                    ts,
                    card: card_ref,
                    stat: st,
                    is_overlay: false,
                    l1_tokens: snap.l1_tokens_of_row(id),
                    is_anchor: snap.hot_flags(id) & FLAG_PALACE_ANCHOR != 0,
                    lr,
                    vr,
                });
            } else {
                let Some(oc) = overlay_active.get((id & !OVERLAY_TAG) as usize) else {
                    continue;
                };
                let st = deltas.get(&oc.card.card_id).copied().unwrap_or_default();
                let text_part = lr.map_or(0.0, |(_, s, _)| s);
                let vec_dist = vr.map(|(_, d)| d);
                let trig_hit = lr.is_some_and(|(_, _, t)| t);
                let fused = fused_score(text_part, vec_dist, trig_hit, &oc.card, st, query.now_ms);
                ranked.push(RankedRef {
                    fused,
                    id,
                    ts: oc.card.updated_at_ms,
                    card: &oc.card,
                    stat: st,
                    is_overlay: true,
                    l1_tokens: oc.l1_tokens,
                    is_anchor: oc.card.palace_anchor,
                    lr,
                    vr,
                });
            }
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

        // 5. CSR 1~2 跳图谱 BFS 扩散（1 跳优先，最多补 8 个未入池目标）
        let mut known_ids: Vec<u32> = ranked.iter().map(|r| r.id).collect();
        let mut spread: Vec<RankedRef> = Vec::new();
        let mut frontier: std::collections::VecDeque<(u32, f32, usize)> =
            std::collections::VecDeque::new();
        for r in ranked.iter().take(5) {
            if !r.is_overlay {
                frontier.push_back((r.id, r.fused, 1));
            }
        }
        let mut visited_rows: Vec<u32> = frontier.iter().map(|(r, _, _)| *r).collect();
        while let Some((seed_row, seed_score, hop)) = frontier.pop_front() {
            if hop > 2 || spread.len() >= 8 {
                continue;
            }
            for edge in snap.edges_of(seed_row) {
                if spread.len() >= 8 {
                    break;
                }
                if visited_rows.contains(&edge.target) {
                    continue;
                }
                let word = mask_words
                    .get((edge.target >> 6) as usize)
                    .copied()
                    .unwrap_or(0);
                if edge.edge_type == 1 || (word & (1_u64 << (edge.target & 63))) == 0 {
                    continue;
                }
                visited_rows.push(edge.target);
                if !known_ids.contains(&edge.target)
                    && let Some((card_ref, _)) = table.find_by_uri(snap.uri_of(edge.target))
                {
                    let st = stats_for_row(edge.target, card_ref);
                    let bonus = seed_score * 0.15 * (f32::from(edge.weight_q8) / 255.0);
                    let base_f = fused_score(0.0, None, false, card_ref, st, query.now_ms);
                    spread.push(RankedRef {
                        fused: base_f + bonus,
                        id: edge.target,
                        ts: card_ref.updated_at_ms,
                        card: card_ref,
                        stat: st,
                        is_overlay: false,
                        l1_tokens: snap.l1_tokens_of_row(edge.target),
                        is_anchor: snap.hot_flags(edge.target) & FLAG_PALACE_ANCHOR != 0,
                        lr: lr_for(edge.target),
                        vr: vr_for(edge.target),
                    });
                    known_ids.push(edge.target);
                }
                frontier.push_back((edge.target, seed_score * 0.75, hop + 1));
            }
        }
        ranked.extend(spread);
        sort_ranked(&mut ranked);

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
