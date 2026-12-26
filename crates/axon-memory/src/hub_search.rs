//! `MemoryHub` 的跨库检索、统计、分页与发现实现。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axon_config::AxonConfig;
use axon_domain::MemoryKind;

use crate::card::types::{CardDiagnostic, MemoryCardRecord};
use crate::embedding::memory_query_embedding_with_images;
use crate::hub::{
    MemoryArchiveStatus, MemoryHub, MemoryScopeFacet, MemoryTimelineCursor, MemoryVisibility,
    normalize_ns,
};
use crate::library::LibraryRuntime;
use crate::library_query::{LibrarySummary, TimelineFilter};
use crate::retrieval::{MemoryHybridHit, MemoryHybridQuery, MemoryHybridScope};
use crate::scope::{MEMORY_GLOBAL_NAMESPACE_REF, personal_memory_namespace};

impl MemoryHub {
    /// 跨 Personal 与 Workspace 合并检索（统一作用域：Personal ∪ 当前 Workspace）。
    pub fn search_scopes(
        &self,
        config: &AxonConfig,
        prompt: &str,
        image_urls: &[String],
        limit: usize,
        now_ms: u64,
        embedding_timeout: Duration,
        scopes: &[MemoryHybridScope],
        kinds: Option<Vec<MemoryKind>>,
        time_range: Option<(i64, i64)>,
    ) -> (Vec<MemoryHybridHit>, &'static str, Option<String>) {
        self.search_scopes_with_budget(
            config,
            prompt,
            image_urls,
            limit,
            now_ms,
            embedding_timeout,
            scopes,
            kinds,
            time_range,
            None,
        )
    }

    /// 带模态过滤的多作用域检索（供 CLI `--modality` 使用）。
    #[allow(clippy::too_many_arguments)]
    pub fn search_scopes_with_modality(
        &self,
        config: &AxonConfig,
        prompt: &str,
        image_urls: &[String],
        limit: usize,
        now_ms: u64,
        embedding_timeout: Duration,
        scopes: &[MemoryHybridScope],
        kinds: Option<Vec<MemoryKind>>,
        time_range: Option<(i64, i64)>,
        modality: Option<String>,
    ) -> (Vec<MemoryHybridHit>, &'static str, Option<String>) {
        self.search_scopes_inner(
            config,
            prompt,
            image_urls,
            limit,
            now_ms,
            embedding_timeout,
            scopes,
            kinds,
            time_range,
            None,
            modality,
        )
    }

    /// 带类型、模态与 Token 预算的多作用域检索。
    #[allow(clippy::too_many_arguments)]
    pub fn search_scopes_with_filters(
        &self,
        config: &AxonConfig,
        prompt: &str,
        image_urls: &[String],
        limit: usize,
        now_ms: u64,
        embedding_timeout: Duration,
        scopes: &[MemoryHybridScope],
        kinds: Option<Vec<MemoryKind>>,
        time_range: Option<(i64, i64)>,
        max_tokens: Option<usize>,
        modality: Option<String>,
    ) -> (Vec<MemoryHybridHit>, &'static str, Option<String>) {
        self.search_scopes_inner(
            config,
            prompt,
            image_urls,
            limit,
            now_ms,
            embedding_timeout,
            scopes,
            kinds,
            time_range,
            max_tokens,
            modality,
        )
    }

    /// 带 Token 预算的跨库合并检索（跨库合并后再统一做一次 Token 背包装箱）。
    pub fn search_scopes_with_budget(
        &self,
        config: &AxonConfig,
        prompt: &str,
        image_urls: &[String],
        limit: usize,
        now_ms: u64,
        embedding_timeout: Duration,
        scopes: &[MemoryHybridScope],
        kinds: Option<Vec<MemoryKind>>,
        time_range: Option<(i64, i64)>,
        max_tokens: Option<usize>,
    ) -> (Vec<MemoryHybridHit>, &'static str, Option<String>) {
        self.search_scopes_inner(
            config,
            prompt,
            image_urls,
            limit,
            now_ms,
            embedding_timeout,
            scopes,
            kinds,
            time_range,
            max_tokens,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn search_scopes_inner(
        &self,
        config: &AxonConfig,
        prompt: &str,
        image_urls: &[String],
        limit: usize,
        now_ms: u64,
        embedding_timeout: Duration,
        scopes: &[MemoryHybridScope],
        kinds: Option<Vec<MemoryKind>>,
        time_range: Option<(i64, i64)>,
        max_tokens: Option<usize>,
        modality: Option<String>,
    ) -> (Vec<MemoryHybridHit>, &'static str, Option<String>) {
        let embedding_report =
            memory_query_embedding_with_images(config, prompt, image_urls, embedding_timeout);
        let query_embedding = embedding_report.embedding.as_deref();
        let mut merged: HashMap<u64, MemoryHybridHit> = HashMap::new();

        let target_libs = self.libraries_for_search_scopes(scopes);
        let per_lib_limit = if max_tokens.is_some() {
            limit.saturating_mul(4).clamp(64, 512)
        } else {
            limit.max(16) * 2
        };
        for lib in target_libs {
            for sc in scopes {
                let sc_ns = sc.namespace_ref.trim();
                let sc_is_personal = if sc_ns.is_empty() {
                    None
                } else {
                    Some(sc_ns.starts_with("personal:") || sc_ns == MEMORY_GLOBAL_NAMESPACE_REF)
                };
                if sc_is_personal.is_some_and(|want_personal| lib.is_personal != want_personal) {
                    continue;
                }
                let hits = lib.search(
                    &MemoryHybridQuery {
                        query_text: prompt.to_owned(),
                        query_embedding: embedding_report.embedding.clone(),
                        limit: per_lib_limit,
                        now_ms,
                        scope: Some(sc.clone()),
                        kinds: kinds.clone(),
                        time_range,
                        // 跨库合并后统一执行一次 Token 背包装箱，避免单库阶段提前误裁高分跨库候选。
                        max_tokens: None,
                        modality: modality.clone(),
                    },
                    query_embedding,
                    &self.vectors,
                );
                for mut hit in hits {
                    if lib.is_personal {
                        hit.score_basis_points = hit.score_basis_points.min(10_000);
                    } else {
                        hit.score_basis_points =
                            ((hit.score_basis_points as f32) * 1.05).min(10_000.0) as u16;
                    }
                    merged
                        .entry(hit.record.record.id.0)
                        .and_modify(|existing| {
                            if hit.score_basis_points > existing.score_basis_points {
                                *existing = hit.clone();
                            }
                        })
                        .or_insert(hit);
                }
            }
        }

        let mut hits: Vec<MemoryHybridHit> = merged.into_values().collect();
        hits.sort_by(|a, b| {
            b.score_basis_points
                .cmp(&a.score_basis_points)
                .then_with(|| b.record.updated_at_ms.cmp(&a.record.updated_at_ms))
        });
        if let Some(budget) = max_tokens {
            hits = crate::retrieval::pack_scored_hits_by_token_budget(hits, budget);
            hits.truncate(limit);
        } else {
            hits.truncate(limit);
        }
        (hits, embedding_report.status, embedding_report.reason)
    }

    fn libraries_for_search_scopes(
        &self,
        scopes: &[MemoryHybridScope],
    ) -> Vec<Arc<LibraryRuntime>> {
        let mut libs = Vec::new();
        let mut seen = HashSet::new();
        self.ensure_catalog_synced(false);
        for scope in scopes {
            let ns = scope.namespace_ref.trim();
            if ns.starts_with("personal:") || ns == MEMORY_GLOBAL_NAMESPACE_REF {
                if let Ok(lib) = self.personal_library()
                    && seen.insert(lib.library_root.clone())
                {
                    libs.push(lib);
                }
            } else if ns.is_empty() {
                if let Ok(lib) = self.personal_library()
                    && seen.insert(lib.library_root.clone())
                {
                    libs.push(lib);
                }
                for extra in self.all_non_personal_libraries() {
                    if seen.insert(extra.library_root.clone()) {
                        libs.push(extra);
                    }
                }
            } else {
                let norm = normalize_ns(ns);
                for lib in self.workspace_libraries_for_namespace(&norm) {
                    let _ = lib.refresh_from_disk(false);
                    if seen.insert(lib.library_root.clone()) {
                        libs.push(lib);
                    }
                }
                if norm == crate::AXON_HOME_MEMORY_NAMESPACE
                    && let Ok((lib, _)) = self.workspace_library_for_cwd(&self.axon_root)
                    && seen.insert(lib.library_root.clone())
                {
                    libs.push(lib);
                }
            }
        }
        libs
    }

    pub(crate) fn all_known_libraries(&self) -> Vec<Arc<LibraryRuntime>> {
        self.ensure_catalog_synced(false);
        let mut out = Vec::new();
        if let Ok(personal) = self.personal_library() {
            out.push(personal);
        }
        if let Ok(guard) = self.registry.read() {
            for lib in guard.libs.values() {
                if !out
                    .iter()
                    .any(|existing: &Arc<LibraryRuntime>| existing.library_root == lib.library_root)
                {
                    out.push(Arc::clone(lib));
                }
            }
        }
        let home_ws = self
            .axon_root
            .join(crate::scope::AXON_HOME_WORKSPACE_LIBRARY_DIR_NAME);
        if home_ws.join("cards").is_dir()
            && let Ok(lib) = self.get_or_open_lib(home_ws, false)
            && !out
                .iter()
                .any(|existing| existing.library_root == lib.library_root)
        {
            out.push(lib);
        }
        out
    }

    /// 所有已打开或位于已知目录的库。
    #[must_use]
    pub fn all_libraries_including_registered(&self) -> Vec<Arc<LibraryRuntime>> {
        self.ensure_catalog_synced(false);
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for lib in self.all_known_libraries() {
            if seen.insert(lib.library_root.clone()) {
                out.push(lib);
            }
        }
        if let Ok(guard) = self.registry.read() {
            for lib in guard.libs.values() {
                if seen.insert(lib.library_root.clone()) {
                    out.push(Arc::clone(lib));
                }
            }
        }
        out
    }

    /// 所有已知非 Personal 库中出现过的 namespace（含仅含归档/已替代卡的库，供跨作用域检索枚举）。
    #[must_use]
    pub fn workspace_namespaces(&self) -> Vec<String> {
        let mut set = std::collections::BTreeSet::new();
        for lib in self.all_libraries_including_registered() {
            if lib.is_personal {
                continue;
            }
            let _ = lib.refresh_from_disk(false);
            for entry in lib.snapshot().cards_by_path.values() {
                let card = &entry.0;
                set.insert(card.namespace_ref.clone());
            }
        }
        set.into_iter().collect()
    }

    /// 立即压实所有已知库（Personal + 各 Workspace）侧车，返回成功数量。
    pub fn compact_all_libraries(&self) -> usize {
        let libs = self.all_libraries_including_registered();
        let mut ok = 0;
        for lib in libs {
            if lib.compact_now(false).unwrap_or(false) {
                ok += 1;
            }
        }
        ok
    }

    /// 强制压实所有已知库侧车（用于管理面「立即整理索引」快捷操作）。
    pub fn compact_all_libraries_force(&self) -> usize {
        let libs = self.all_libraries_including_registered();
        let mut ok = 0;
        for lib in libs {
            if lib.compact_now(true).unwrap_or(false) {
                ok += 1;
            }
        }
        ok
    }

    /// 汇总所有已知库中活跃且已有有效向量（RAM 或侧车）的卡片数。
    #[must_use]
    pub fn embedding_ready_count(&self) -> usize {
        let vs = self.vector_store();
        self.all_libraries_including_registered()
            .into_iter()
            .map(|lib| lib.embedding_ready_count(vs))
            .sum()
    }

    /// 校验所有已知库侧车代际完整性，返回 `(checked_count, broken_count)`。
    pub fn verify_sidecars(&self) -> (usize, usize) {
        let mut checked = 0;
        let mut broken = 0;
        for lib in self.all_libraries_including_registered() {
            let (c, b) = lib.verify_sidecar();
            checked += c;
            broken += b;
        }
        (checked, broken)
    }

    /// 强制重建所有已知库侧车索引，返回成功修复数量。
    pub fn repair_all_indexes(&self) -> usize {
        let libs = self.all_libraries_including_registered();
        let mut repaired = 0;
        for lib in libs {
            if lib.repair_sidecar() {
                repaired += 1;
            }
        }
        repaired
    }

    /// 后台维护（清理超 30 天 `.trash/` 并自然归档低置信陈旧非锚点卡）。
    pub fn run_background_maintenance(&self, now_ms: u64) -> (usize, usize) {
        let mut trash_cleaned = 0;
        let mut auto_archived = 0;
        for lib in self.all_libraries_including_registered() {
            let (cleaned, archived) = lib.maintain(now_ms);
            trash_cleaned += cleaned;
            auto_archived += archived;
        }
        (trash_cleaned, auto_archived)
    }

    /// 库诊断汇总。
    #[must_use]
    pub fn all_diagnostics(&self) -> Vec<CardDiagnostic> {
        self.all_libraries_including_registered()
            .into_iter()
            .flat_map(|lib| lib.diagnostics())
            .collect()
    }

    /// 汇总所有库的统计（按可见性过滤）。
    #[must_use]
    pub fn aggregate_summary(
        &self,
        status: MemoryArchiveStatus,
        namespace_ref: Option<&str>,
        visibility: MemoryVisibility<'_>,
    ) -> LibrarySummary {
        let mut agg = LibrarySummary {
            total: 0,
            active: 0,
            archived: 0,
            superseded: 0,
            by_kind: BTreeMap::new(),
        };
        for lib in self.all_libraries_including_registered() {
            let s = lib.summary_for(status, namespace_ref, visibility);
            agg.total += s.total;
            agg.active += s.active;
            agg.archived += s.archived;
            agg.superseded += s.superseded;
            for (k, v) in s.by_kind {
                *agg.by_kind.entry(k).or_insert(0) += v;
            }
        }
        agg
    }

    /// 按过滤条件跨库列出卡片（按更新时间倒序归并后截断）。
    #[must_use]
    pub fn list_timeline(
        &self,
        kind: Option<MemoryKind>,
        status: MemoryArchiveStatus,
        namespace_ref: Option<&str>,
        visibility: MemoryVisibility<'_>,
        cursor: Option<MemoryTimelineCursor>,
        limit: usize,
        query_text: Option<&str>,
    ) -> Vec<MemoryCardRecord> {
        self.list_timeline_filtered(TimelineQuery {
            kind,
            status,
            namespace_ref,
            visibility,
            cursor,
            limit,
            query_text,
        })
    }

    /// 结构体参数版分页，避免参数个数超限。
    #[must_use]
    pub fn list_timeline_filtered(&self, query: TimelineQuery<'_>) -> Vec<MemoryCardRecord> {
        let cursor_tuple = query.cursor.map(|c| (c.updated_at_ms, c.memory_id));
        let mut all: Vec<MemoryCardRecord> = self
            .all_libraries_including_registered()
            .into_iter()
            .flat_map(|lib| {
                lib.list_timeline(TimelineFilter {
                    kind: query.kind,
                    status: query.status,
                    namespace_ref: query.namespace_ref,
                    visibility: query.visibility,
                    cursor: cursor_tuple,
                    limit: query.limit.max(200),
                    query_text: query.query_text,
                })
            })
            .collect();
        all.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| b.record.id.0.cmp(&a.record.id.0))
        });
        all.truncate(query.limit);
        all
    }

    /// 全部作用域 facets（跨库合并）。
    #[must_use]
    pub fn scope_facets(&self, owner: &str) -> Vec<MemoryScopeFacet> {
        let mut map: BTreeMap<String, MemoryScopeFacet> = BTreeMap::new();
        let personal_ns = personal_memory_namespace(owner);
        if let Ok(personal) = self.personal_library() {
            let active = personal
                .list_timeline(TimelineFilter {
                    kind: None,
                    status: MemoryArchiveStatus::Active,
                    namespace_ref: Some(&personal_ns),
                    visibility: MemoryVisibility::Personal(owner),
                    cursor: None,
                    limit: 10_000,
                    query_text: None,
                })
                .len();
            if active > 0 {
                map.insert(
                    personal_ns.clone(),
                    MemoryScopeFacet {
                        namespace_ref: personal_ns.clone(),
                        scope_kind: "personal",
                        record_count: active,
                    },
                );
            }
        }
        for lib in self.all_libraries_including_registered() {
            for (ns, kind, count, _root) in lib.scope_facets(owner) {
                if ns.starts_with("personal:") {
                    if ns == personal_ns {
                        map.entry(ns.clone())
                            .and_modify(|e| e.record_count = count.max(e.record_count));
                    }
                    continue;
                }
                map.entry(ns.clone())
                    .and_modify(|entry| entry.record_count += count)
                    .or_insert(MemoryScopeFacet {
                        namespace_ref: ns,
                        scope_kind: kind,
                        record_count: count,
                    });
            }
        }
        map.into_values().collect()
    }

    /// 个人快照（读取 `palace/` + Personal `profile`/`preference` 卡片摘要）。
    ///
    /// 按 `(table_revision, palace_revision, max_records)` 内存缓存，且活跃卡按 `(created_at_ms ASC, card_id ASC)`
    /// 严格追加稳定排序，确保新增卡片永远追加在末尾，不平移既有 Prompt Cache 前缀行。
    #[must_use]
    pub fn personal_snapshot_lines(&self, max_records: usize) -> Vec<String> {
        let Ok(lib) = self.personal_library() else {
            return Vec::new();
        };
        let trev = lib
            .table_revision
            .load(std::sync::atomic::Ordering::Acquire);
        let prev = lib
            .palace_revision
            .load(std::sync::atomic::Ordering::Acquire);
        if let Ok(cache) = lib.personal_snapshot_cache.read()
            && cache.0 == trev
            && cache.1 == prev
            && cache.2 == max_records
        {
            return (*cache.3).clone();
        }
        let mut lines = lib.palace_documents();
        let snap = lib.read_snapshot();
        let mut cards: Vec<&crate::card::types::MemoryCard> = snap
            .cards_by_path
            .values()
            .map(|entry| &entry.0)
            .filter(|card| {
                !card.archived
                    && !snap.is_superseded(card)
                    && (card.kind == MemoryKind::Profile || card.kind == MemoryKind::Preference)
            })
            .collect();
        cards.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.card_id.cmp(&b.card_id))
        });
        for card in cards.into_iter().take(max_records) {
            let summary = card.summary.trim();
            if !summary.is_empty() {
                let title = card.title.trim();
                let line = if title.is_empty() || title == summary {
                    summary.to_owned()
                } else {
                    format!("{title}：{summary}")
                };
                if !lines.contains(&line) {
                    lines.push(line);
                }
            }
        }
        if let Ok(mut cache) = lib.personal_snapshot_cache.write() {
            *cache = (trev, prev, max_records, Arc::new(lines.clone()));
        }
        lines
    }
}

/// 跨库时间线过滤条件。
#[derive(Debug, Clone, Copy)]
pub struct TimelineQuery<'a> {
    /// 记忆类型。
    pub kind: Option<MemoryKind>,
    /// 归档状态。
    pub status: MemoryArchiveStatus,
    /// namespace 过滤。
    pub namespace_ref: Option<&'a str>,
    /// 可见范围。
    pub visibility: MemoryVisibility<'a>,
    /// 分页游标。
    pub cursor: Option<MemoryTimelineCursor>,
    /// 返回上限。
    pub limit: usize,
    /// 可选关键词。
    pub query_text: Option<&'a str>,
}
