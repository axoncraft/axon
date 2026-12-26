//! 无侧车内存回退检索：与 `search_sidecar` 同源质量策略（字段信噪比、IDF 闸门、意图亲和度、宫殿路线、上游争议、2 跳扩散与软 MMR）。

use std::collections::{HashMap, HashSet, VecDeque};

use crate::card::types::{CardLiveStats, MemoryCard};
use crate::embedding::{MemoryVectorStore, cosine_distance};
use crate::index::tokenize::{QueryIntent, detect_query_intent, tokenize_text};
use crate::library::{CardTableSnapshot, LibraryRuntime};
use crate::retrieval::pipeline_types::{bm25_norm, fused_score_with_ranks};
use crate::retrieval::sidecar_build_parts::card_token_maps;
use crate::retrieval::{MemoryHybridExplain, MemoryHybridHit, MemoryHybridQuery};
use crate::storage::coactivation::load_coactivation_edges;

fn intent_mult(intent: QueryIntent, card: &MemoryCard) -> f32 {
    match intent {
        QueryIntent::DebugFix
            if card.kind == axon_domain::MemoryKind::Experience
                || !card.anti_pattern.trim().is_empty() =>
        {
            1.08
        }
        QueryIntent::Procedure if card.kind == axon_domain::MemoryKind::Procedure => 1.08,
        QueryIntent::Preference
            if matches!(
                card.kind,
                axon_domain::MemoryKind::Preference | axon_domain::MemoryKind::Profile
            ) =>
        {
            1.08
        }
        _ => 1.0,
    }
}

fn target_quality(card: &MemoryCard, stats: CardLiveStats, now_ms: u64) -> f32 {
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

pub(crate) fn search_in_memory_table(
    lib: &LibraryRuntime,
    query: &MemoryHybridQuery,
    query_embedding: Option<&[f32]>,
    vector_store: &MemoryVectorStore,
    snap: &CardTableSnapshot,
) -> Vec<MemoryHybridHit> {
    let active_cards: Vec<&MemoryCard> = snap
        .cards_by_path
        .values()
        .map(|entry| &entry.0)
        .filter(|card| matches_filters(card, query, snap))
        .collect();
    if active_cards.is_empty() {
        return Vec::new();
    }

    let total_docs = active_cards.len() as f32;
    let token_maps: Vec<_> = active_cards.iter().map(|c| card_token_maps(c)).collect();
    let avg_doc_len = (token_maps.iter().map(|(_, _, dl)| *dl).sum::<f32>() / total_docs).max(1.0);
    let mut query_tokens = tokenize_text(&query.query_text);
    query_tokens.sort_unstable();
    query_tokens.dedup();
    let query_info_count = query_tokens
        .iter()
        .filter(|t| t.chars().count() >= 2)
        .count();
    let mut df = vec![0_usize; query_tokens.len()];
    for (tf_map, _, _) in &token_maps {
        for (ti, tok) in query_tokens.iter().enumerate() {
            if tf_map.contains_key(tok.as_str()) {
                df[ti] += 1;
            }
        }
    }
    let idfs: Vec<f32> = df
        .iter()
        .map(|&d| {
            let f = d.max(1) as f32;
            ((total_docs - f + 0.5) / (f + 0.5) + 1.0).ln().max(0.0)
        })
        .collect();
    let query_idf_total: f32 = query_tokens
        .iter()
        .enumerate()
        .filter(|(ti, t)| t.chars().count() >= 2 && df[*ti] > 0)
        .map(|(ti, _)| idfs[ti])
        .sum();

    let mut lex_raw: Vec<(usize, f32, bool, u16, f32)> = Vec::new();
    for (idx, (tf_map, trig_map, doc_len)) in token_maps.iter().enumerate() {
        let mut score = 0.0_f32;
        let mut trig = false;
        let mut info_hits = 0_u16;
        let mut matched_idf = 0.0_f32;
        for (ti, tok) in query_tokens.iter().enumerate() {
            if trig_map.contains_key(tok.as_str()) {
                trig = true;
            }
            if let Some(&ttf) = tf_map.get(tok.as_str())
                && ttf > 0.0
            {
                score += idfs[ti] * bm25_norm(ttf, *doc_len, avg_doc_len);
                if tok.chars().count() >= 2 {
                    info_hits = info_hits.saturating_add(1);
                    matched_idf += idfs[ti];
                }
            }
        }
        if score > 0.0 {
            lex_raw.push((idx, score, trig, info_hits, matched_idf));
        }
    }
    lex_raw.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let lex_map: HashMap<usize, (usize, f32, bool, u16, f32)> = lex_raw
        .into_iter()
        .enumerate()
        .map(|(r, (i, s, t, ih, mi))| (i, (r + 1, s, t, ih, mi)))
        .collect();

    let mut vec_map: HashMap<usize, (usize, f32)> = HashMap::new();
    let has_query_embedding = query_embedding.is_some_and(|v| !v.is_empty());
    if let Some(qv) = query_embedding.filter(|v| !v.is_empty()) {
        let mut scored: Vec<(usize, f32)> = active_cards
            .iter()
            .enumerate()
            .filter_map(|(idx, card)| {
                vector_store.get(&card.uri).and_then(|vec| {
                    (vec.len() == qv.len()).then(|| (idx, cosine_distance(qv, &vec)))
                })
            })
            .collect();
        scored.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (rank, (idx, dist)) in scored.into_iter().enumerate() {
            vec_map.insert(idx, (rank + 1, dist));
        }
    }

    let matched_routes = lib.matched_palace_routes(&query.query_text);
    let intent = detect_query_intent(&query.query_text);
    let sidecar = lib.sidecar.load();
    let stats_cache: Vec<CardLiveStats> = active_cards
        .iter()
        .map(|c| lib.card_stats_with_snapshot(c, sidecar.as_deref()))
        .collect();
    let disputed_uris: HashSet<&str> = active_cards
        .iter()
        .zip(&stats_cache)
        .filter(|(c, st)| {
            !c.palace_anchor
                && (i32::from(c.confidence_bp) + i32::from(st.confidence_offset_bp))
                    .clamp(1_000, 10_000)
                    < 4_000
        })
        .map(|(c, _)| c.uri.as_str())
        .collect();

    let mut seen: HashSet<usize> = lex_map.keys().copied().collect();
    seen.extend(vec_map.keys().copied());
    let mut ranked: Vec<(f32, usize, bool)> = Vec::new();
    for idx in seen {
        let lr = lex_map.get(&idx).copied();
        let vr = vec_map.get(&idx).copied();
        if lr.is_none() && vr.is_none_or(|(_, d)| d > 0.55) {
            continue;
        }
        let card = active_cards[idx];
        let route_hit =
            crate::retrieval::card_matches_palace_routes(&card.palace_loci, &matched_routes);
        let trig_hit = lr.is_some_and(|(_, _, t, _, _)| t);
        let info_hits = lr.map_or(0, |(_, _, _, ih, _)| ih);
        let matched_idf = lr.map_or(0.0, |(_, _, _, _, mi)| mi);
        let mut fused = fused_score_with_ranks(
            lr.map_or(0.0, |(_, s, _, _, _)| s),
            lr.map(|(r, _, _, _, _)| r),
            vr.map(|(_, d)| d),
            vr.map(|(r, _)| r),
            has_query_embedding,
            trig_hit,
            route_hit,
            card,
            stats_cache[idx],
            query.now_ms,
        );
        fused = (fused * intent_mult(intent, card)).min(1.0);
        let full_query_match = query_info_count > 0 && usize::from(info_hits) >= query_info_count;
        if active_cards.len() >= 16
            && !card.palace_anchor
            && !route_hit
            && !trig_hit
            && !full_query_match
        {
            if fused < 0.16 {
                continue;
            }
            if !has_query_embedding && query_info_count >= 3 {
                if info_hits == 0 {
                    continue;
                }
                if query_idf_total > 0.0 && (matched_idf / query_idf_total) < 0.22 && fused < 0.35 {
                    continue;
                }
            }
        }
        let up_disp = card
            .depends_on
            .iter()
            .any(|u| disputed_uris.contains(u.as_str()));
        if up_disp {
            fused *= 0.82;
        }
        ranked.push((fused, idx, up_disp));
    }
    ranked.sort_by(|a, b| {
        b.0.total_cmp(&a.0).then_with(|| {
            active_cards[b.1]
                .updated_at_ms
                .cmp(&active_cards[a.1].updated_at_ms)
                .then_with(|| active_cards[a.1].card_id.cmp(&active_cards[b.1].card_id))
        })
    });

    // 1-2 跳双向显式边 + Hebbian 共现边扩散
    let idx_by_uri: HashMap<&str, usize> = active_cards
        .iter()
        .enumerate()
        .map(|(i, c)| (c.uri.as_str(), i))
        .collect();
    let idx_by_id: HashMap<u64, usize> = active_cards
        .iter()
        .enumerate()
        .map(|(i, c)| (c.card_id, i))
        .collect();
    let mut adj: Vec<Vec<(usize, f32)>> = vec![Vec::new(); active_cards.len()];
    for (i, c) in active_cards.iter().enumerate() {
        for u in &c.depends_on {
            if let Some(&j) = idx_by_uri.get(u.as_str()) {
                adj[i].push((j, 1.0));
                adj[j].push((i, 1.0));
            }
        }
        for u in &c.caused_by {
            if let Some(&j) = idx_by_uri.get(u.as_str()) {
                adj[i].push((j, 0.95));
                adj[j].push((i, 0.95));
            }
        }
        for u in &c.derived_from {
            if let Some(&j) = idx_by_uri.get(u.as_str()) {
                adj[i].push((j, 0.85));
                adj[j].push((i, 0.85));
            }
        }
    }
    for (a, b, _) in load_coactivation_edges(&lib.library_root, 2) {
        if let (Some(&ia), Some(&ib)) = (idx_by_id.get(&a), idx_by_id.get(&b)) {
            adj[ia].push((ib, 0.90));
            adj[ib].push((ia, 0.90));
        }
    }
    let mut known: HashSet<usize> = ranked.iter().map(|(_, i, _)| *i).collect();
    let mut visited = known.clone();
    let mut frontier: VecDeque<(usize, f32, usize)> =
        ranked.iter().take(5).map(|(s, i, _)| (*i, *s, 1)).collect();
    let mut spread = Vec::new();
    while let Some((seed, seed_score, hop)) = frontier.pop_front() {
        if hop > 2 || spread.len() >= 8 {
            continue;
        }
        for &(nbr, ef) in &adj[seed] {
            if spread.len() >= 8 || !visited.insert(nbr) {
                continue;
            }
            let c = active_cards[nbr];
            let hop_mult = if hop == 1 { 0.72 } else { 0.50 };
            let up_disp = c
                .depends_on
                .iter()
                .any(|u| disputed_uris.contains(u.as_str()));
            let mut sc = (seed_score
                * hop_mult
                * ef
                * target_quality(c, stats_cache[nbr], query.now_ms)
                * 0.85)
                .clamp(0.0, 0.99);
            if up_disp {
                sc *= 0.82;
            }
            if known.insert(nbr) {
                spread.push((sc, nbr, up_disp));
            }
            if hop < 2 {
                frontier.push_back((nbr, seed_score * 0.75, hop + 1));
            }
        }
    }
    ranked.extend(spread);
    ranked.sort_by(|a, b| {
        b.0.total_cmp(&a.0).then_with(|| {
            active_cards[b.1]
                .updated_at_ms
                .cmp(&active_cards[a.1].updated_at_ms)
                .then_with(|| active_cards[a.1].card_id.cmp(&active_cards[b.1].card_id))
        })
    });
    if query.max_tokens.is_none() {
        ranked.truncate(query.limit);
    }

    let hits: Vec<MemoryHybridHit> = ranked
        .into_iter()
        .map(|(fused, idx, up_disp)| {
            let card = active_cards[idx];
            let mut record = card.to_record(query.now_ms, None, stats_cache[idx]);
            record.upstream_disputed = up_disp;
            let gov_bp = record.decayed_score_basis_points_for(query.now_ms);
            let lr = lex_map.get(&idx).copied();
            let vr = vec_map.get(&idx).copied();
            MemoryHybridHit {
                record,
                score_basis_points: (fused * 10_000.0).round().clamp(1.0, 10_000.0) as u16,
                text_score: lr.map(|(_, s, _, _, _)| s),
                vector_distance: vr.map(|(_, d)| d),
                text_rank: lr.map(|(r, _, _, _, _)| r),
                vector_rank: vr.map(|(r, _)| r),
                explain: MemoryHybridExplain {
                    text_component_basis_points: lr.map_or(0, |(_, s, _, _, _)| {
                        (s / (s + 4.0) * 10_000.0).clamp(0.0, 10_000.0) as u16
                    }),
                    vector_component_basis_points: vr.map_or(0, |(_, d)| {
                        ((1.0 - d) * 10_000.0).clamp(0.0, 10_000.0) as u16
                    }),
                    governance_component_basis_points: gov_bp,
                    weights: if vr.is_some() {
                        "rrf+cal(0.48*lex+0.52*vec)*gov"
                    } else {
                        "rrf+cal(lex)*gov"
                    },
                },
            }
        })
        .collect();
    if let Some(budget) = query.max_tokens {
        let mut packed = crate::retrieval::pack_scored_hits_by_token_budget(hits, budget);
        packed.truncate(query.limit);
        packed
    } else {
        hits
    }
}

fn matches_filters(card: &MemoryCard, query: &MemoryHybridQuery, snap: &CardTableSnapshot) -> bool {
    if card.archived || snap.is_superseded(card) {
        return false;
    }
    if let Some(m) = query
        .modality
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !card.modality.eq_ignore_ascii_case(m)
    {
        return false;
    }
    if let Some(sc) = query.scope.as_ref() {
        let ns = sc.namespace_ref.trim();
        if ns == crate::scope::MEMORY_GLOBAL_NAMESPACE_REF {
            if !card.is_personal() {
                return false;
            }
        } else if !ns.is_empty() && card.namespace_ref != ns {
            return false;
        }
        if let Some(user_ref) = sc
            .user_ref
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            && card.user_ref.as_deref() != Some(user_ref)
        {
            return false;
        }
    }
    if let Some(kinds) = query.kinds.as_ref()
        && !kinds.contains(&card.kind)
    {
        return false;
    }
    if let Some((start, end)) = query.time_range {
        let ts = card.updated_at_ms as i64;
        if ts < start || ts > end {
            return false;
        }
    }
    true
}
