//! 记忆关系持续自动联动引擎：替代链级联重定向、悬空边清理、自动建边与 Hebbian 共现晋升。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use axon_domain::{AxonResult, MemoryKind};

use crate::card::codec::serialize_card_markdown;
use crate::card::types::{CardEmbeddingStatus, MemoryCard};
use crate::embedding::MemoryVectorStore;
use crate::index::tokenize::informative_tokens;
use crate::library::{CardTableSnapshot, LibraryRuntime};
use crate::storage::coactivation::{decay_and_prune_coactivations, load_coactivation_edges};
use crate::storage::fs_atomic::{FileWriteLock, atomic_write_bytes};

const MAX_AUTO_LINKS_PER_CARD: usize = 2;
const MAX_ORPHANS_PER_EVOLVE: usize = 64;
const COACTIVATION_PROMOTE_MIN_COUNT: u32 = 5;
const COACTIVATION_IDLE_PRUNE_MS: u64 = 30 * 86_400_000;

/// 单次图谱演化报告。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphEvolutionReport {
    /// 新建的显式关联边数（孤岛补边）。
    pub links_added: usize,
    /// 因上游替代而被级联重定向的边数。
    pub links_repointed: usize,
    /// 清理的悬空边数。
    pub dangling_pruned: usize,
    /// 从 Hebbian 共现遥测晋升为永久 `.md` 边的对数。
    pub coactivation_promoted: usize,
}

impl GraphEvolutionReport {
    /// 合并另一份报告。
    pub fn extend(&mut self, other: Self) {
        self.links_added += other.links_added;
        self.links_repointed += other.links_repointed;
        self.dangling_pruned += other.dangling_pruned;
        self.coactivation_promoted += other.coactivation_promoted;
    }
}

/// 当 `old_uri` 被 `new_uri` 替代时，把其他活跃卡的 `depends_on` / `caused_by` 重定向至 `new_uri`。
///
/// 保留 `derived_from` 原始血缘不改写；幂等记录 `[关联迁移]` 到 `evidence`。
pub(crate) fn cascade_supersedes_in_table(
    lib: &LibraryRuntime,
    next: &mut CardTableSnapshot,
    old_uri: &str,
    new_uri: &str,
    now_ms: u64,
) -> usize {
    if old_uri == new_uri {
        return 0;
    }
    let targets: Vec<PathBuf> = next
        .cards_by_path
        .iter()
        .filter(|(_, entry)| {
            let c = &entry.0;
            !c.archived
                && c.uri != new_uri
                && c.uri != old_uri
                && (c.depends_on.iter().any(|u| u == old_uri)
                    || c.caused_by.iter().any(|u| u == old_uri))
        })
        .map(|(p, _)| p.clone())
        .collect();
    let mut repointed = 0_usize;
    for path in targets {
        let Some((existing, status)) = next.cards_by_path.get(&path).map(|e| (e.0.clone(), e.1))
        else {
            continue;
        };
        let mut updated = existing;
        let mut changed = false;
        let card_uri = updated.uri.clone();
        changed |= repoint_uri_list(&mut updated.depends_on, old_uri, new_uri, &card_uri);
        changed |= repoint_uri_list(&mut updated.caused_by, old_uri, new_uri, &card_uri);
        if !changed {
            continue;
        }
        let note = format!("[关联迁移] {old_uri} -> {new_uri}");
        if !updated.evidence.contains(&note) {
            updated.evidence = format!("{}\n{note}", updated.evidence.trim())
                .trim()
                .to_owned();
        }
        updated.updated_at_ms = now_ms;
        if atomic_write_bytes(&path, serialize_card_markdown(&updated, status).as_bytes()).is_ok() {
            next.insert_card_shared(path.clone(), updated, status);
            lib.update_known_stamp(&path);
            repointed += 1;
        }
    }
    repointed
}

/// 当 `removed_uri` 被遗忘或删除时，从其他活跃卡的 `depends_on` / `caused_by` 清理悬空引用。
pub(crate) fn prune_dangling_refs_in_table(
    lib: &LibraryRuntime,
    next: &mut CardTableSnapshot,
    removed_uri: &str,
    now_ms: u64,
) -> usize {
    let targets: Vec<PathBuf> = next
        .cards_by_path
        .iter()
        .filter(|(_, entry)| {
            let c = &entry.0;
            !c.archived
                && (c.depends_on.iter().any(|u| u == removed_uri)
                    || c.caused_by.iter().any(|u| u == removed_uri))
        })
        .map(|(p, _)| p.clone())
        .collect();
    let mut pruned = 0_usize;
    for path in targets {
        let Some((existing, status)) = next.cards_by_path.get(&path).map(|e| (e.0.clone(), e.1))
        else {
            continue;
        };
        let mut updated = existing;
        let before = updated.depends_on.len() + updated.caused_by.len();
        updated.depends_on.retain(|u| u != removed_uri);
        updated.caused_by.retain(|u| u != removed_uri);
        if updated.depends_on.len() + updated.caused_by.len() == before {
            continue;
        }
        updated.updated_at_ms = now_ms;
        if atomic_write_bytes(&path, serialize_card_markdown(&updated, status).as_bytes()).is_ok() {
            next.insert_card_shared(path.clone(), updated, status);
            lib.update_known_stamp(&path);
            pruned += 1;
        }
    }
    pruned
}

fn repoint_uri_list(list: &mut Vec<String>, old_uri: &str, new_uri: &str, self_uri: &str) -> bool {
    let mut changed = false;
    let mut out = Vec::with_capacity(list.len());
    for u in list.drain(..) {
        let next_u = if u == old_uri {
            changed = true;
            new_uri.to_owned()
        } else {
            u
        };
        if next_u != self_uri && !out.contains(&next_u) {
            out.push(next_u);
        } else if next_u == self_uri {
            changed = true;
        }
    }
    *list = out;
    changed
}

fn info_token_set(card: &MemoryCard) -> HashSet<String> {
    let text = format!("{} {} {}", card.title, card.tags.join(" "), card.summary);
    informative_tokens(&text).into_iter().collect()
}

fn follow_superseded_chain<'a>(start_uri: &'a str, snap: &'a CardTableSnapshot) -> Option<&'a str> {
    let mut current = start_uri;
    for _ in 0..8 {
        let (card, _) = snap.find_by_uri(current)?;
        if let Some(next_uri) = card.superseded_by.as_deref() {
            current = next_uri;
            continue;
        }
        if let Some(next_card) = snap.superseding_card(card) {
            current = next_card.uri.as_str();
            continue;
        }
        return (current != start_uri && !card.archived).then_some(current);
    }
    None
}

fn push_edge_unique(card: &mut MemoryCard, target_uri: String) -> bool {
    if target_uri == card.uri || !target_uri.starts_with("mem://") {
        return false;
    }
    if card.depends_on.contains(&target_uri)
        || card.caused_by.contains(&target_uri)
        || card.derived_from.contains(&target_uri)
    {
        return false;
    }
    let use_caused_by = !card.anti_pattern.trim().is_empty() && card.kind == MemoryKind::Experience;
    if use_caused_by {
        card.caused_by.push(target_uri);
    } else {
        card.depends_on.push(target_uri);
    }
    true
}

impl LibraryRuntime {
    /// 为指定活跃卡片自动发现并写入最多 2 条高质量关联边（优先 `context_uris`，其次语义/词面邻居）。
    pub fn auto_link_card(
        &self,
        card_id: u64,
        vector_store: &MemoryVectorStore,
        context_uris: &[String],
        now_ms: u64,
    ) -> AxonResult<usize> {
        let _guard = FileWriteLock::acquire(&self.library_root.join(".index"), "write")?;
        self.refresh_from_disk(true)?;
        let mut next = self.read_snapshot().shallow_clone();
        let Some(path) = next.id_to_path.get(&card_id).cloned() else {
            return Ok(0);
        };
        let Some((existing, status)) = next.find_by_id(card_id).map(|(c, s)| (c.clone(), *s))
        else {
            return Ok(0);
        };
        if existing.archived || next.is_superseded(&existing) {
            return Ok(0);
        }
        let mut updated = existing;
        let mut added = 0_usize;
        // 1. 优先关联本轮已采纳上下文记忆
        for ctx_uri in context_uris {
            if added >= MAX_AUTO_LINKS_PER_CARD {
                break;
            }
            let Some((target, _)) = next.find_by_uri(ctx_uri) else {
                continue;
            };
            if target.archived
                || next.is_superseded(target)
                || target.namespace_ref != updated.namespace_ref
                || target.confidence_bp < 4_000
            {
                continue;
            }
            if push_edge_unique(&mut updated, target.uri.clone()) {
                added += 1;
            }
        }
        // 2. 不足时在同 namespace 活跃非争议卡中寻找语义或高信息词面强相关邻居
        if added < MAX_AUTO_LINKS_PER_CARD {
            let candidates = find_link_candidates(self, &next, &updated, vector_store);
            for uri in candidates {
                if added >= MAX_AUTO_LINKS_PER_CARD {
                    break;
                }
                if push_edge_unique(&mut updated, uri) {
                    added += 1;
                }
            }
        }
        if added > 0 {
            updated.updated_at_ms = now_ms;
            atomic_write_bytes(&path, serialize_card_markdown(&updated, status).as_bytes())?;
            next.insert_card_shared(path.clone(), updated, status);
            next.rebuild_relations();
            self.index_dirty.store(true, Ordering::Relaxed);
            self.replace_table(next);
            self.update_known_stamp(&path);
        }
        Ok(added)
    }

    /// 执行单库持续图谱自演化：替代链压缩、悬空边清理、孤岛补边、Hebbian 共现晋升与冷边衰减。
    pub fn evolve_graph(
        &self,
        now_ms: u64,
        vector_store: &MemoryVectorStore,
        dry_run: bool,
    ) -> AxonResult<GraphEvolutionReport> {
        let mut report = GraphEvolutionReport::default();
        let _guard = if dry_run {
            None
        } else {
            Some(FileWriteLock::acquire(
                &self.library_root.join(".index"),
                "write",
            )?)
        };
        if !dry_run {
            self.refresh_from_disk(true)?;
        }
        let mut next = self.read_snapshot().shallow_clone();
        let mut dirty_any = false;
        let mut inbound: HashMap<String, usize> = HashMap::new();
        for entry in next.cards_by_path.values() {
            let c = &entry.0;
            if c.archived || next.is_superseded(c) {
                continue;
            }
            for u in c
                .depends_on
                .iter()
                .chain(c.caused_by.iter())
                .chain(c.derived_from.iter())
            {
                *inbound.entry(u.clone()).or_insert(0) += 1;
            }
        }

        // 1 & 2. 替代链压缩重定向 + 悬空边清理
        let active_paths: Vec<PathBuf> = next
            .cards_by_path
            .iter()
            .filter(|(_, e)| !e.0.archived && !next.is_superseded(&e.0))
            .map(|(p, _)| p.clone())
            .collect();
        for path in &active_paths {
            let Some((existing, status)) = next.cards_by_path.get(path).map(|e| (e.0.clone(), e.1))
            else {
                continue;
            };
            let mut updated = existing;
            let mut changed = false;
            let self_uri = updated.uri.clone();
            for list in [&mut updated.depends_on, &mut updated.caused_by] {
                let mut next_list = Vec::with_capacity(list.len());
                for u in list.drain(..) {
                    if let Some(target_uri) = follow_superseded_chain(&u, &next) {
                        if target_uri != self_uri && !next_list.iter().any(|x| x == target_uri) {
                            next_list.push(target_uri.to_owned());
                        }
                        report.links_repointed += 1;
                        changed = true;
                        continue;
                    }
                    if next.find_by_uri(&u).is_none() {
                        report.dangling_pruned += 1;
                        changed = true;
                        continue;
                    }
                    if u != self_uri && !next_list.contains(&u) {
                        next_list.push(u);
                    }
                }
                *list = next_list;
            }
            if changed && !dry_run {
                updated.updated_at_ms = now_ms;
                persist_updated_card(self, &mut next, path, updated, status)?;
                dirty_any = true;
            }
        }

        // 3. 孤岛活跃卡自动补边
        let mut orphans_done = 0_usize;
        for path in &active_paths {
            if orphans_done >= MAX_ORPHANS_PER_EVOLVE {
                break;
            }
            let Some((existing, status)) = next.cards_by_path.get(path).map(|e| (e.0.clone(), e.1))
            else {
                continue;
            };
            let degree = existing.depends_on.len()
                + existing.caused_by.len()
                + existing.derived_from.len()
                + inbound.get(&existing.uri).copied().unwrap_or(0);
            if degree > 0 || existing.confidence_bp < 4_000 {
                continue;
            }
            let cands = find_link_candidates(self, &next, &existing, vector_store);
            if cands.is_empty() {
                continue;
            }
            let mut updated = existing;
            let mut added = 0_usize;
            for uri in cands.into_iter().take(MAX_AUTO_LINKS_PER_CARD) {
                if push_edge_unique(&mut updated, uri) {
                    added += 1;
                }
            }
            if added > 0 {
                report.links_added += added;
                orphans_done += 1;
                if !dry_run {
                    updated.updated_at_ms = now_ms;
                    persist_updated_card(self, &mut next, path, updated, status)?;
                    dirty_any = true;
                }
            }
        }

        // 4. Hebbian 共现边晋升（count >= 5）
        for (id_a, id_b, _cnt) in
            load_coactivation_edges(&self.library_root, COACTIVATION_PROMOTE_MIN_COUNT)
        {
            let Some((card_a, _)) = next.find_by_id(id_a).map(|(c, s)| (c.clone(), *s)) else {
                continue;
            };
            let Some((card_b, _)) = next.find_by_id(id_b).map(|(c, s)| (c.clone(), *s)) else {
                continue;
            };
            if card_a.archived
                || card_b.archived
                || next.is_superseded(&card_a)
                || next.is_superseded(&card_b)
            {
                continue;
            }
            let linked = card_a.depends_on.contains(&card_b.uri)
                || card_b.depends_on.contains(&card_a.uri)
                || card_a.caused_by.contains(&card_b.uri)
                || card_b.caused_by.contains(&card_a.uri);
            if linked {
                continue;
            }
            let (newer, older_uri) = if card_a.updated_at_ms >= card_b.updated_at_ms {
                (card_a, card_b.uri)
            } else {
                (card_b, card_a.uri)
            };
            let Some(path) = next.id_to_path.get(&newer.card_id).cloned() else {
                continue;
            };
            let Some(status) = next.find_by_id(newer.card_id).map(|(_, s)| *s) else {
                continue;
            };
            let mut updated = newer;
            if push_edge_unique(&mut updated, older_uri) {
                report.coactivation_promoted += 1;
                if !dry_run {
                    updated.updated_at_ms = now_ms;
                    persist_updated_card(self, &mut next, &path, updated, status)?;
                    dirty_any = true;
                }
            }
        }

        if !dry_run {
            let _ = decay_and_prune_coactivations(
                &self.library_root,
                now_ms,
                COACTIVATION_IDLE_PRUNE_MS,
            );
            if dirty_any {
                next.rebuild_relations();
                self.index_dirty.store(true, Ordering::Relaxed);
                self.replace_table(next);
            }
        }
        Ok(report)
    }
}

fn persist_updated_card(
    lib: &LibraryRuntime,
    next: &mut CardTableSnapshot,
    path: &std::path::Path,
    updated: MemoryCard,
    status: CardEmbeddingStatus,
) -> AxonResult<()> {
    atomic_write_bytes(path, serialize_card_markdown(&updated, status).as_bytes())?;
    next.insert_card_shared(path.to_path_buf(), updated, status);
    lib.update_known_stamp(path);
    Ok(())
}

fn find_link_candidates(
    lib: &LibraryRuntime,
    snap: &CardTableSnapshot,
    target: &MemoryCard,
    vector_store: &MemoryVectorStore,
) -> Vec<String> {
    let target_vec = lib.vector_for_card(target, vector_store);
    let target_tokens = info_token_set(target);
    let mut scored: Vec<(f32, String)> = Vec::new();
    for entry in snap.cards_by_path.values() {
        let other = &entry.0;
        if other.card_id == target.card_id
            || other.archived
            || snap.is_superseded(other)
            || other.namespace_ref != target.namespace_ref
            || other.confidence_bp < 4_000
            || target.depends_on.contains(&other.uri)
            || target.caused_by.contains(&other.uri)
            || target.derived_from.contains(&other.uri)
        {
            continue;
        }
        let mut best_score = 0.0_f32;
        if let (Some(tv), Some(ov)) = (
            target_vec.as_deref(),
            lib.vector_for_card(other, vector_store),
        ) && tv.len() == ov.len()
        {
            let sim = axon_memory_simd::cosine_similarity(tv, &ov);
            if (0.76..0.90).contains(&sim) {
                best_score = sim;
            }
        }
        if best_score == 0.0 && !target_tokens.is_empty() {
            let ot = info_token_set(other);
            let shared = target_tokens.iter().filter(|t| ot.contains(*t)).count();
            let union = target_tokens.len() + ot.len() - shared;
            if shared >= 3 && union > 0 {
                let jac = shared as f32 / union as f32;
                if (0.38..0.72).contains(&jac) {
                    best_score = jac;
                }
            }
        }
        if best_score > 0.0 {
            scored.push((best_score, other.uri.clone()));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(MAX_AUTO_LINKS_PER_CARD)
        .map(|(_, u)| u)
        .collect()
}
