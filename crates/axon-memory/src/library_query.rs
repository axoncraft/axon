//! `LibraryRuntime` 的检索、分页、详情 lineage 与统计查询实现。

use std::collections::{BTreeMap, HashMap, HashSet};

use axon_domain::MemoryKind;

use crate::card::types::{MemoryCard, MemoryCardRecord};
use crate::embedding::MemoryVectorStore;
use crate::index::lexical::LexicalIndex;
use crate::retrieval::{MemoryHybridExplain, MemoryHybridHit, MemoryHybridQuery};

use super::library::LibraryRuntime;
use crate::library_card_ops::read_palace_documents;

/// 单库时间线过滤条件。
#[derive(Debug, Clone, Copy)]
pub struct TimelineFilter<'a> {
    /// 记忆类型。
    pub kind: Option<MemoryKind>,
    /// 归档状态。
    pub status: crate::MemoryArchiveStatus,
    /// namespace 过滤。
    pub namespace_ref: Option<&'a str>,
    /// 可见范围。
    pub visibility: crate::MemoryVisibility<'a>,
    /// 游标 `(updated_at_ms, card_id)`。
    pub cursor: Option<(u64, u64)>,
    /// 返回上限。
    pub limit: usize,
    /// 关键词。
    pub query_text: Option<&'a str>,
}

/// 演化链关系。
#[derive(Debug, Clone, PartialEq)]
pub struct CardLineage {
    /// 本卡替代的旧卡列表。
    pub supersedes: Vec<MemoryCard>,
    /// 替代本卡的新卡。
    pub superseded_by: Option<MemoryCard>,
}

/// 统计聚合结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibrarySummary {
    /// 总卡片数（含归档/已替代，不含已遗忘/删除）。
    pub total: usize,
    /// 活跃卡片数。
    pub active: usize,
    /// 已归档或被替代卡片数。
    pub archived: usize,
    /// 其中被替代卡片数。
    pub superseded: usize,
    /// 各类型活跃卡片数。
    pub by_kind: BTreeMap<MemoryKind, usize>,
}

impl LibraryRuntime {
    /// 混合检索（只召回未归档、未替代的卡片）。
    #[must_use]
    pub fn search(
        &self,
        query: &MemoryHybridQuery,
        query_embedding: Option<&[f32]>,
        vector_store: &MemoryVectorStore,
    ) -> Vec<MemoryHybridHit> {
        if query.limit == 0 {
            return Vec::new();
        }
        // 热路径零磁盘扫描：增量同步由后台 200ms 周期任务与 notify 监听器异步完成。
        // 首次冷启动尚无侧车时优先尝试挂载磁盘已有 CURRENT（避免多进程同时压实）；
        // 磁盘也完全没有侧车时直接回退内存检索（零压实），同时后台异步补齐侧车。
        self.ensure_sidecar_fresh_for_search();
        let mut snap = self.sidecar.load_full();
        if snap.is_none() {
            if let Ok(Some(disk_snap)) =
                crate::retrieval::sidecar_snapshot::IndexSnapshot::open_from_current(
                    &self.library_root,
                )
            {
                self.sidecar.store(Some(std::sync::Arc::new(disk_snap)));
                self.bump_sidecar_epoch();
                snap = self.sidecar.load_full();
            } else {
                self.schedule_sidecar_check();
            }
        }
        let table = self.read_snapshot();
        self.reconcile_overlay_if_needed_fast();
        if let Some(snap_ref) = snap.as_ref() {
            return crate::retrieval::pipeline::search_sidecar(
                self,
                snap_ref,
                &table,
                query,
                query_embedding,
                vector_store,
            );
        }
        self.search_in_memory_table(query, query_embedding, vector_store, &table)
    }

    pub(crate) fn search_in_memory_table(
        &self,
        query: &MemoryHybridQuery,
        query_embedding: Option<&[f32]>,
        vector_store: &MemoryVectorStore,
        snap: &crate::library::CardTableSnapshot,
    ) -> Vec<MemoryHybridHit> {
        let matches_filters = |card: &MemoryCard| -> bool {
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
        };

        let active_cards: Vec<&MemoryCard> = snap
            .cards_by_path
            .values()
            .map(|entry| &entry.0)
            .filter(|card| matches_filters(card))
            .collect();
        if active_cards.is_empty() {
            return Vec::new();
        }

        let lex_input: Vec<(usize, String, String)> = active_cards
            .iter()
            .enumerate()
            .map(|(idx, c)| {
                (
                    idx,
                    format!(
                        "{} {} {} {} {}",
                        c.title,
                        c.tags.join(" "),
                        c.summary,
                        c.evidence,
                        c.body
                    ),
                    c.trigger_cue.clone(),
                )
            })
            .collect();
        let lex_index = LexicalIndex::build(&lex_input);

        let eff_limit = if query.max_tokens.is_some() {
            query
                .limit
                .max(crate::retrieval::knapsack::TOKEN_BUDGET_CANDIDATE_POOL)
        } else {
            query.limit
        };
        let candidate_limit = (eff_limit * 6).clamp(64, 1_200);
        let mut lex_map: HashMap<usize, (usize, f32, bool)> = HashMap::new();
        for (rank, (idx, score, trig)) in lex_index
            .search(&query.query_text, candidate_limit, None)
            .into_iter()
            .enumerate()
        {
            lex_map.insert(idx, (rank + 1, score, trig));
        }

        let mut vec_map: HashMap<usize, (usize, f32)> = HashMap::new();
        if let Some(qv) = query_embedding.filter(|v| !v.is_empty()) {
            let mut scored: Vec<(usize, f32)> = active_cards
                .iter()
                .enumerate()
                .filter_map(|(idx, card)| {
                    vector_store.get(&card.uri).and_then(|vec| {
                        (vec.len() == qv.len())
                            .then(|| (idx, crate::embedding::cosine_distance(qv, &vec)))
                    })
                })
                .collect();
            scored.sort_by(|a, b| a.1.total_cmp(&b.1));
            for (rank, (idx, dist)) in scored.into_iter().take(candidate_limit).enumerate() {
                vec_map.insert(idx, (rank + 1, dist));
            }
        }

        let mut candidates: Vec<(f32, usize)> = Vec::new();
        let mut seen: HashSet<usize> = lex_map.keys().copied().collect();
        seen.extend(vec_map.keys().copied());
        for idx in seen {
            let lr = lex_map.get(&idx);
            let vr = vec_map.get(&idx);
            if lr.is_none() && vr.is_none_or(|(_, d)| *d > 0.55) {
                continue;
            }
            let text_part = lr.map_or(0.0, |(_, s, _)| *s);
            let vec_dist = vr.map(|(_, d)| *d);
            let trig_hit = lr.is_some_and(|(_, _, t)| *t);
            let stats =
                self.card_stats_with_snapshot(active_cards[idx], self.sidecar.load().as_deref());
            let fused = crate::retrieval::pipeline_types::fused_score(
                text_part,
                vec_dist,
                trig_hit,
                active_cards[idx],
                stats,
                query.now_ms,
            );
            candidates.push((fused, idx));
        }
        candidates.sort_by(|a, b| {
            b.0.total_cmp(&a.0).then_with(|| {
                active_cards[b.1]
                    .updated_at_ms
                    .cmp(&active_cards[a.1].updated_at_ms)
                    .then_with(|| active_cards[a.1].card_id.cmp(&active_cards[b.1].card_id))
            })
        });
        if query.max_tokens.is_none() {
            candidates.truncate(query.limit);
        }

        let hits: Vec<MemoryHybridHit> = candidates
            .into_iter()
            .map(|(fused, idx)| {
                let card = active_cards[idx];
                let stats = self.card_stats_with_snapshot(card, self.sidecar.load().as_deref());
                let record = card.to_record(query.now_ms, None, stats);
                let gov_bp = record.decayed_score_basis_points_for(query.now_ms);
                let lr = lex_map.get(&idx);
                let vr = vec_map.get(&idx);
                MemoryHybridHit {
                    record,
                    score_basis_points: (fused * 10_000.0).round().clamp(1.0, 10_000.0) as u16,
                    text_score: lr.map(|(_, s, _)| *s),
                    vector_distance: vr.map(|(_, d)| *d),
                    text_rank: lr.map(|(r, _, _)| *r),
                    vector_rank: vr.map(|(r, _)| *r),
                    explain: MemoryHybridExplain {
                        text_component_basis_points: lr.map_or(0, |(_, s, _)| {
                            (s / (s + 4.0) * 10_000.0).clamp(0.0, 10_000.0) as u16
                        }),
                        vector_component_basis_points: vr.map_or(0, |(_, d)| {
                            ((1.0 - d) * 10_000.0).clamp(0.0, 10_000.0) as u16
                        }),
                        governance_component_basis_points: gov_bp,
                        weights: if vr.is_some() {
                            "0.45*bm25+0.45*vector+0.10*governance"
                        } else {
                            "0.85*bm25+0.15*governance"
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

    /// 分页列出卡片（支持 kind=Any、status、namespace、owner 可见性与关键词过滤）。
    #[must_use]
    pub fn list_timeline(&self, filter: TimelineFilter<'_>) -> Vec<MemoryCardRecord> {
        let kind = filter.kind;
        let status = filter.status;
        let namespace_ref = filter.namespace_ref;
        let visibility = filter.visibility;
        let cursor = filter.cursor;
        let limit = filter.limit;
        let query_text = filter.query_text;
        self.refresh_sync_for_admin();
        let snap = self.read_snapshot();
        let now_ms = crate::now_unix_ms();
        let q_trimmed = query_text.map(str::trim).filter(|q| !q.is_empty());
        let q_lower = q_trimmed.map(|q| q.to_lowercase());
        let q_matched: Option<HashSet<u64>> = q_trimmed.and_then(|q| {
            (status == crate::MemoryArchiveStatus::Active).then(|| {
                self.search(
                    &MemoryHybridQuery {
                        query_text: q.to_owned(),
                        query_embedding: None,
                        limit: snap.cards_by_path.len().max(1),
                        now_ms,
                        scope: None,
                        kinds: None,
                        time_range: None,
                        max_tokens: None,
                        modality: None,
                    },
                    None,
                    crate::shared_vector_store(),
                )
                .into_iter()
                .map(|h| h.record.record.id.0)
                .collect()
            })
        });

        let mut matched: Vec<&MemoryCard> = snap
            .cards_by_path
            .values()
            .map(|entry| &entry.0)
            .filter(|card| {
                if let Some(k) = kind
                    && card.kind != k
                {
                    return false;
                }
                if let Some(ns) = namespace_ref
                    && !ns.is_empty()
                    && card.namespace_ref != ns
                {
                    return false;
                }
                if !visibility_accepts(card, visibility) {
                    return false;
                }
                let superseded = snap.is_superseded(card);
                match status {
                    crate::MemoryArchiveStatus::Active if card.archived || superseded => {
                        return false;
                    }
                    crate::MemoryArchiveStatus::Archived if !card.archived && !superseded => {
                        return false;
                    }
                    _ => {}
                }
                if let Some(ref ids) = q_matched {
                    if !ids.contains(&card.card_id) {
                        return false;
                    }
                } else if let Some(ref needle) = q_lower {
                    let hay = format!(
                        "{} {} {} {} {} {}",
                        card.title,
                        card.tags.join(" "),
                        card.trigger_cue,
                        card.summary,
                        card.evidence,
                        card.body
                    )
                    .to_lowercase();
                    if !hay.contains(needle.as_str()) {
                        return false;
                    }
                }
                true
            })
            .collect();

        matched.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| b.card_id.cmp(&a.card_id))
        });

        matched
            .into_iter()
            .filter(|card| {
                if q_trimmed.is_some() {
                    return true;
                }
                cursor.is_none_or(|(cu, cid)| {
                    card.updated_at_ms < cu || (card.updated_at_ms == cu && card.card_id < cid)
                })
            })
            .take(limit)
            .map(|card| {
                let stats = self.card_stats_with_snapshot(card, self.sidecar.load().as_deref());
                card.to_record(now_ms, snap.superseding_card(card), stats)
            })
            .collect()
    }

    /// 查询单卡详情与演化关系。
    #[must_use]
    pub fn get_detail(&self, card_id: u64) -> Option<(MemoryCardRecord, CardLineage)> {
        self.refresh_sync_for_admin();
        let snap = self.read_snapshot();
        let (card, _) = snap.find_by_id(card_id)?;
        let now_ms = crate::now_unix_ms();
        let superseding = snap.superseding_card(card);
        let stats = self.card_stats_with_snapshot(card, self.sidecar.load_full().as_deref());
        let record = card.to_record(now_ms, superseding, stats);
        let supersedes = card
            .supersedes
            .iter()
            .filter_map(|uri| snap.find_by_uri(uri).map(|(c, _)| c.clone()))
            .collect();
        Some((
            record,
            CardLineage {
                supersedes,
                superseded_by: superseding.cloned(),
            },
        ))
    }

    /// 纯内存快路径按 ID 读取卡片记录视图（0 磁盘 IO）。
    #[must_use]
    pub fn record_by_id_fast(&self, card_id: u64, now_ms: u64) -> Option<MemoryCardRecord> {
        let snap = self.read_snapshot();
        let (card, _) = snap.find_by_id(card_id)?;
        Some(card.to_record(
            now_ms,
            snap.superseding_card(card),
            self.card_stats_with_snapshot(card, self.sidecar.load_full().as_deref()),
        ))
    }

    /// 纯内存快路径按 URI 读取卡片记录视图（0 磁盘 IO）。
    #[must_use]
    pub fn record_by_uri_fast(&self, uri: &str, now_ms: u64) -> Option<MemoryCardRecord> {
        let snap = self.read_snapshot();
        let (card, _) = snap.find_by_uri(uri)?;
        Some(card.to_record(
            now_ms,
            snap.superseding_card(card),
            self.card_stats_with_snapshot(card, self.sidecar.load_full().as_deref()),
        ))
    }

    /// 按 ID 读取卡片记录视图（内部工具 / 治理使用）。
    #[must_use]
    pub fn record_by_id(&self, card_id: u64, now_ms: u64) -> Option<MemoryCardRecord> {
        self.refresh_sync_for_admin();
        let snap = self.read_snapshot();
        let (card, _) = snap.find_by_id(card_id)?;
        Some(card.to_record(
            now_ms,
            snap.superseding_card(card),
            self.card_stats_with_snapshot(card, self.sidecar.load_full().as_deref()),
        ))
    }

    /// 按 URI 读取卡片记录视图（O(1) 内存索引）。
    #[must_use]
    pub fn record_by_uri(&self, uri: &str, now_ms: u64) -> Option<MemoryCardRecord> {
        self.refresh_sync_for_admin();
        let snap = self.read_snapshot();
        let (card, _) = snap.find_by_uri(uri)?;
        Some(card.to_record(
            now_ms,
            snap.superseding_card(card),
            self.card_stats_with_snapshot(card, self.sidecar.load_full().as_deref()),
        ))
    }

    /// 统计聚合（可按 status/namespace/可见性收窄）。
    #[must_use]
    pub fn summary_for(
        &self,
        status: crate::MemoryArchiveStatus,
        namespace_ref: Option<&str>,
        visibility: crate::MemoryVisibility<'_>,
    ) -> LibrarySummary {
        self.refresh_sync_for_admin();
        let snap = self.read_snapshot();
        let mut summary = LibrarySummary {
            total: 0,
            active: 0,
            archived: 0,
            superseded: 0,
            by_kind: BTreeMap::new(),
        };
        for entry in snap.cards_by_path.values() {
            let card = &entry.0;
            if let Some(ns) = namespace_ref
                && !ns.is_empty()
                && card.namespace_ref != ns
            {
                continue;
            }
            if !visibility_accepts(card, visibility) {
                continue;
            }
            let sup = snap.is_superseded(card);
            let is_arch = card.archived || sup;
            match status {
                crate::MemoryArchiveStatus::Active if is_arch => continue,
                crate::MemoryArchiveStatus::Archived if !is_arch => continue,
                _ => {}
            }
            summary.total += 1;
            if is_arch {
                summary.archived += 1;
                if sup {
                    summary.superseded += 1;
                }
            } else {
                summary.active += 1;
                *summary.by_kind.entry(card.kind).or_insert(0) += 1;
            }
        }
        summary
    }

    /// 作用域列表（namespace_ref, scope_kind, count, workspace_root）。
    #[must_use]
    pub fn scope_facets(
        &self,
        owner: &str,
    ) -> Vec<(String, &'static str, usize, Option<std::path::PathBuf>)> {
        let snap = self.snapshot();
        let mut counts: HashMap<String, (usize, Option<std::path::PathBuf>)> = HashMap::new();
        for entry in snap.cards_by_path.values() {
            let card = &entry.0;
            if card.archived || snap.is_superseded(card) {
                continue;
            }
            if card.is_personal() && card.user_ref.as_deref().is_some_and(|u| u != owner) {
                continue;
            }
            let entry = counts.entry(card.namespace_ref.clone()).or_default();
            entry.0 += 1;
            if entry.1.is_none() {
                entry.1 = card.workspace_root.clone();
            }
        }
        counts
            .into_iter()
            .map(|(ns, (count, root))| {
                let kind = if ns.starts_with("personal:") {
                    "personal"
                } else {
                    "workspace"
                };
                (ns, kind, count, root)
            })
            .collect()
    }

    /// 常驻 `palace/` 文本（Personal 库读 `palace/*.md`；Workspace 库若存在 `palace/routes.md` 则读取）。
    #[must_use]
    pub fn palace_documents(&self) -> Vec<String> {
        if self.is_personal {
            read_palace_documents(&self.library_root)
        } else {
            let routes = self.library_root.join("palace").join("routes.md");
            if routes.is_file()
                && let Ok(text) = std::fs::read_to_string(&routes)
            {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    if trimmed.len() > 4_096 {
                        axon_logger::warning(&format!(
                            "palace/routes.md 超过 4 KiB，已截断: {}",
                            routes.display()
                        ));
                    }
                    let mut end = trimmed.len().min(4_096);
                    while end > 0 && !trimmed.is_char_boundary(end) {
                        end -= 1;
                    }
                    return vec![trimmed[..end].to_owned()];
                }
            }
            Vec::new()
        }
    }

    /// 读取某卡当前可用的向量（优先内存 `MemoryVectorStore`，未命中回落侧车 `vectors_f16.bin`）。
    #[must_use]
    pub fn vector_for_card(
        &self,
        card: &MemoryCard,
        vector_store: &MemoryVectorStore,
    ) -> Option<Vec<f32>> {
        if let Some(vec) = vector_store.get(&card.uri) {
            return Some((*vec).clone());
        }
        let snap = self.sidecar.load_full()?;
        let row = snap.row_for_uri(&card.uri)?;
        if snap.hot_flags(row) & axon_memory_mmap::layout::FLAG_HAS_VECTOR == 0 {
            return None;
        }
        if snap.stats_row(row).content_xxh3 != crate::card::types::card_content_hash(card) {
            return None;
        }
        let mut out = Vec::new();
        snap.fill_f16_row(row, &mut out).then_some(out)
    }

    /// 统计当前库中活跃且已有有效向量（RAM 或侧车 `vectors_f16.bin`）的卡片数。
    #[must_use]
    pub fn embedding_ready_count(&self, vector_store: &MemoryVectorStore) -> usize {
        let snap = self.read_snapshot();
        let sidecar = self.sidecar.load_full();
        snap.cards_by_path
            .values()
            .filter(|entry| {
                let card = &entry.0;
                if card.archived || snap.is_superseded(card) {
                    return false;
                }
                if vector_store.get(&card.uri).is_some() {
                    return true;
                }
                sidecar.as_ref().is_some_and(|s| {
                    s.row_for_uri(&card.uri).is_some_and(|row| {
                        s.hot_flags(row) & axon_memory_mmap::layout::FLAG_HAS_VECTOR != 0
                            && s.stats_row(row).content_xxh3
                                == crate::card::types::card_content_hash(card)
                    })
                })
            })
            .count()
    }

    /// 解析诊断列表。
    #[must_use]
    pub fn diagnostics(&self) -> Vec<crate::card::types::CardDiagnostic> {
        self.diagnostics
            .read()
            .map(|d| d.clone())
            .unwrap_or_default()
    }
}

pub(crate) fn visibility_accepts(
    card: &MemoryCard,
    visibility: crate::MemoryVisibility<'_>,
) -> bool {
    match visibility {
        crate::MemoryVisibility::All => true,
        crate::MemoryVisibility::Workspace => !card.is_personal(),
        crate::MemoryVisibility::Personal(owner) => {
            card.is_personal()
                && (card.user_ref.as_deref() == Some(owner) || card.user_ref.is_none())
        }
        crate::MemoryVisibility::OwnerScoped(owner) => {
            !card.is_personal()
                || card.user_ref.as_deref() == Some(owner)
                || card.user_ref.is_none()
        }
    }
}

/// 查询排序后的全部活跃记录（供 Personal 快照、离线质量评测与自治反馈批量取数）。
#[must_use]
pub fn all_active_records(lib: &LibraryRuntime, now_ms: u64) -> Vec<MemoryCardRecord> {
    let snap = lib.read_snapshot();
    snap.cards_by_path
        .values()
        .map(|entry| &entry.0)
        .filter(|card| !card.archived && !snap.is_superseded(card))
        .map(|card| {
            let stats = lib.card_stats_with_snapshot(card, lib.sidecar.load_full().as_deref());
            card.to_record(now_ms, snap.superseding_card(card), stats)
        })
        .collect()
}
