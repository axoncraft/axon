//! 同主题活跃卡片的确定性自动合并（睡眠巩固）。
//!
//! 仅处理 `experience` / `knowledge` / `procedure` 的非锚点活跃卡，要求同 namespace、同 kind、
//! 共享至少一个标签且主题 token Jaccard 达到阈值；同组 ≥3 条时保留质量最高的规范卡，
//! 融合其余碎片摘要与证据到规范卡，登记 `derived_from` 并把原始碎片归档。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use axon_domain::{AxonResult, MemoryKind};

use crate::card::codec::serialize_card_markdown;
use crate::card::types::{CardEmbeddingStatus, MemoryCard};
use crate::index::tokenize::tokenize_text;
use crate::library::{CardTableSnapshot, LibraryRuntime};
use crate::library_card_ops::normalize_tags;
use crate::library_similar::token_jaccard_basis_points;
use crate::storage::fs_atomic::{FileWriteLock, atomic_write_bytes};

/// 自动合并所需最少卡片数（含规范卡）。
pub const MEMORY_AUTO_MERGE_MIN_CARDS: usize = 3;
/// 同主题判定阈值：主题 token 集合 Jaccard（basis points）。
pub const MEMORY_AUTO_MERGE_SIMILARITY_BASIS_POINTS: u16 = 5_500;
const MAX_CLUSTERS_PER_LIBRARY: usize = 8;
const MAX_GROUP_CARDS: usize = 96;
const MAX_MEMBERS_PER_CLUSTER: usize = 12;
const EVIDENCE_MAX_CHARS: usize = 19_500;
const SOURCE_SUMMARY_MAX_CHARS: usize = 600;
const SOURCE_EVIDENCE_MAX_CHARS: usize = 1_200;

/// 一次自动合并簇。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoMergeCluster {
    /// 保留的规范卡 ID。
    pub canonical_id: u64,
    /// 保留的规范卡 URI。
    pub canonical_uri: String,
    /// 被并入并归档的碎片卡 ID。
    pub merged_ids: Vec<u64>,
    /// 被并入并归档的碎片卡 URI。
    pub merged_uris: Vec<String>,
    /// 触发合并的主题标签。
    pub topic: String,
}

/// 自动合并报告（`dry_run` 时仅包含计划合并簇，不落盘）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoMergeReport {
    /// 本次合并或计划合并的簇。
    pub clusters: Vec<AutoMergeCluster>,
}

impl AutoMergeReport {
    /// 合并簇数量。
    #[must_use]
    pub fn merged_clusters(&self) -> usize {
        self.clusters.len()
    }

    /// 被归档的碎片卡数量。
    #[must_use]
    pub fn merged_cards(&self) -> usize {
        self.clusters
            .iter()
            .map(|cluster| cluster.merged_ids.len())
            .sum()
    }

    /// 合并另一个库的报告。
    pub fn extend(&mut self, other: Self) {
        self.clusters.extend(other.clusters);
    }
}

fn is_auto_merge_eligible(card: &MemoryCard, snap: &CardTableSnapshot) -> bool {
    !card.archived
        && !card.palace_anchor
        && !snap.is_superseded(card)
        && matches!(
            card.kind,
            MemoryKind::Experience | MemoryKind::Knowledge | MemoryKind::Procedure
        )
}

fn topic_tokens(card: &MemoryCard) -> HashSet<String> {
    let text = format!(
        "{} {} {} {}",
        card.title,
        card.tags.join(" "),
        card.trigger_cue,
        card.summary
    );
    tokenize_text(&text).into_iter().collect()
}

fn quality_key(card: &MemoryCard) -> (u16, u64, u64) {
    let score = card.confidence_bp.saturating_add(card.importance_bp);
    (score, card.updated_at_ms, u64::MAX - card.card_id)
}

fn plan_library_clusters(lib: &LibraryRuntime) -> Vec<AutoMergeCluster> {
    let snap = lib.snapshot();
    let mut groups: BTreeMap<(String, String, String), Vec<&MemoryCard>> = BTreeMap::new();
    for entry in snap.cards_by_path.values() {
        let card = &entry.0;
        if !is_auto_merge_eligible(card, &snap) {
            continue;
        }
        for tag in &card.tags {
            let key = tag.trim().to_lowercase();
            if key.is_empty() {
                continue;
            }
            groups
                .entry((
                    card.namespace_ref.clone(),
                    card.kind.as_str().to_owned(),
                    key,
                ))
                .or_default()
                .push(card);
        }
    }
    let mut token_cache: HashMap<u64, HashSet<String>> = HashMap::new();
    let mut used_ids: HashSet<u64> = HashSet::new();
    let mut plans: Vec<AutoMergeCluster> = Vec::new();
    for ((_, _, tag), mut cards) in groups {
        if cards.len() < MEMORY_AUTO_MERGE_MIN_CARDS {
            continue;
        }
        cards.sort_by_key(|card| std::cmp::Reverse(quality_key(card)));
        cards.dedup_by_key(|card| card.card_id);
        cards.truncate(MAX_GROUP_CARDS);
        let mut cursor = 0usize;
        while cursor < cards.len() {
            let seed = cards[cursor];
            cursor += 1;
            if used_ids.contains(&seed.card_id) {
                continue;
            }
            let seed_tokens = token_cache
                .entry(seed.card_id)
                .or_insert_with(|| topic_tokens(seed))
                .clone();
            let mut members = vec![seed];
            for candidate in cards.iter().skip(cursor) {
                if members.len() >= MAX_MEMBERS_PER_CLUSTER {
                    break;
                }
                if used_ids.contains(&candidate.card_id) || candidate.card_id == seed.card_id {
                    continue;
                }
                let candidate_tokens = token_cache
                    .entry(candidate.card_id)
                    .or_insert_with(|| topic_tokens(candidate));
                if token_jaccard_basis_points(&seed_tokens, candidate_tokens)
                    >= MEMORY_AUTO_MERGE_SIMILARITY_BASIS_POINTS
                {
                    members.push(*candidate);
                }
            }
            if members.len() < MEMORY_AUTO_MERGE_MIN_CARDS {
                continue;
            }
            for member in &members {
                used_ids.insert(member.card_id);
            }
            plans.push(AutoMergeCluster {
                canonical_id: members[0].card_id,
                canonical_uri: members[0].uri.clone(),
                merged_ids: members[1..].iter().map(|card| card.card_id).collect(),
                merged_uris: members[1..].iter().map(|card| card.uri.clone()).collect(),
                topic: tag.clone(),
            });
            if plans.len() >= MAX_CLUSTERS_PER_LIBRARY {
                break;
            }
        }
        if plans.len() >= MAX_CLUSTERS_PER_LIBRARY {
            break;
        }
    }
    // 第二通道：无共享 tag 的跨标签高相似聚类（同 namespace + 同 kind + Jaccard >= 6800）
    if plans.len() < MAX_CLUSTERS_PER_LIBRARY {
        let mut by_ns_kind: BTreeMap<(String, String), Vec<&MemoryCard>> = BTreeMap::new();
        for entry in snap.cards_by_path.values() {
            let card = &entry.0;
            if is_auto_merge_eligible(card, &snap) && !used_ids.contains(&card.card_id) {
                by_ns_kind
                    .entry((card.namespace_ref.clone(), card.kind.as_str().to_owned()))
                    .or_default()
                    .push(card);
            }
        }
        for (_, mut cards) in by_ns_kind {
            if cards.len() < MEMORY_AUTO_MERGE_MIN_CARDS || plans.len() >= MAX_CLUSTERS_PER_LIBRARY
            {
                continue;
            }
            cards.sort_by_key(|card| std::cmp::Reverse(quality_key(card)));
            cards.truncate(MAX_GROUP_CARDS);
            let mut cursor = 0usize;
            while cursor < cards.len() && plans.len() < MAX_CLUSTERS_PER_LIBRARY {
                let seed = cards[cursor];
                cursor += 1;
                if used_ids.contains(&seed.card_id) {
                    continue;
                }
                let seed_tokens = token_cache
                    .entry(seed.card_id)
                    .or_insert_with(|| topic_tokens(seed))
                    .clone();
                let mut members = vec![seed];
                for candidate in cards.iter().skip(cursor) {
                    if members.len() >= MAX_MEMBERS_PER_CLUSTER {
                        break;
                    }
                    if used_ids.contains(&candidate.card_id) || candidate.card_id == seed.card_id {
                        continue;
                    }
                    let ct = token_cache
                        .entry(candidate.card_id)
                        .or_insert_with(|| topic_tokens(candidate));
                    if token_jaccard_basis_points(&seed_tokens, ct) >= 6_800 {
                        members.push(*candidate);
                    }
                }
                if members.len() >= MEMORY_AUTO_MERGE_MIN_CARDS {
                    for member in &members {
                        used_ids.insert(member.card_id);
                    }
                    plans.push(AutoMergeCluster {
                        canonical_id: members[0].card_id,
                        canonical_uri: members[0].uri.clone(),
                        merged_ids: members[1..].iter().map(|c| c.card_id).collect(),
                        merged_uris: members[1..].iter().map(|c| c.uri.clone()).collect(),
                        topic: "cross-tag".to_owned(),
                    });
                }
            }
        }
    }
    plans
}

impl LibraryRuntime {
    /// 扫描并自动合并同主题 ≥3 条碎片卡；`dry_run=true` 仅返回计划，不落盘。
    pub fn auto_merge_similar_cards(
        &self,
        now_ms: u64,
        dry_run: bool,
    ) -> AxonResult<AutoMergeReport> {
        let plans = plan_library_clusters(self);
        if dry_run {
            return Ok(AutoMergeReport { clusters: plans });
        }
        let mut applied = Vec::new();
        for plan in plans {
            if let Some(done) = self.apply_auto_merge_cluster(&plan, now_ms)? {
                applied.push(done);
            }
        }
        Ok(AutoMergeReport { clusters: applied })
    }

    fn apply_auto_merge_cluster(
        &self,
        plan: &AutoMergeCluster,
        now_ms: u64,
    ) -> AxonResult<Option<AutoMergeCluster>> {
        let _guard = FileWriteLock::acquire(&self.library_root.join(".index"), "write")?;
        self.refresh_from_disk(true)?;
        let mut next = self.read_snapshot().shallow_clone();
        let Some(canonical_path) = next.id_to_path.get(&plan.canonical_id).cloned() else {
            return Ok(None);
        };
        let Some((canonical, canonical_status)) = next
            .find_by_id(plan.canonical_id)
            .map(|(card, status)| (card.clone(), *status))
        else {
            return Ok(None);
        };
        if !is_auto_merge_eligible(&canonical, &next) {
            return Ok(None);
        }
        let canonical_tokens = topic_tokens(&canonical);
        let mut updated = canonical;
        let mut changed_canonical = false;
        let mut accepted_members: Vec<(PathBuf, MemoryCard, CardEmbeddingStatus)> = Vec::new();
        for id in &plan.merged_ids {
            let Some(path) = next.id_to_path.get(id).cloned() else {
                continue;
            };
            let Some((member, status)) = next
                .find_by_id(*id)
                .map(|(card, status)| (card.clone(), *status))
            else {
                continue;
            };
            if member.card_id == updated.card_id
                || member.namespace_ref != updated.namespace_ref
                || member.kind != updated.kind
                || !is_auto_merge_eligible(&member, &next)
            {
                continue;
            }
            if token_jaccard_basis_points(&canonical_tokens, &topic_tokens(&member))
                < MEMORY_AUTO_MERGE_SIMILARITY_BASIS_POINTS
            {
                continue;
            }
            let marker = format!(
                "[自动合并来源] {} (memoryId={})",
                member.uri, member.card_id
            );
            let already_derived = updated.derived_from.iter().any(|uri| uri == &member.uri);
            let already_evidence = updated.evidence.contains(&marker);
            let block = if already_evidence {
                String::new()
            } else {
                let summary: String = member
                    .summary
                    .trim()
                    .chars()
                    .take(SOURCE_SUMMARY_MAX_CHARS)
                    .collect();
                let evidence: String = member
                    .evidence
                    .trim()
                    .chars()
                    .take(SOURCE_EVIDENCE_MAX_CHARS)
                    .collect();
                let block = format!("\n\n{marker}\n摘要：{summary}\n证据：{evidence}");
                if updated.evidence.chars().count() + block.chars().count() > EVIDENCE_MAX_CHARS {
                    continue;
                }
                block
            };
            if !already_derived {
                updated.derived_from.push(member.uri.clone());
                changed_canonical = true;
            }
            if !block.is_empty() {
                updated.evidence.push_str(&block);
                changed_canonical = true;
            }
            let mut tags = updated.tags.clone();
            tags.extend(member.tags.iter().cloned());
            let normalized = normalize_tags(tags);
            if normalized != updated.tags {
                updated.tags = normalized;
                changed_canonical = true;
            }
            if updated.anti_pattern.trim().is_empty() && !member.anti_pattern.trim().is_empty() {
                updated.anti_pattern = member.anti_pattern.clone();
                changed_canonical = true;
            }
            for dep in &member.depends_on {
                if dep != &updated.uri && !updated.depends_on.contains(dep) {
                    updated.depends_on.push(dep.clone());
                    changed_canonical = true;
                }
            }
            for cause in &member.caused_by {
                if cause != &updated.uri && !updated.caused_by.contains(cause) {
                    updated.caused_by.push(cause.clone());
                    changed_canonical = true;
                }
            }
            for locus in &member.palace_loci {
                if !updated.palace_loci.contains(locus) {
                    updated.palace_loci.push(locus.clone());
                    changed_canonical = true;
                }
            }
            accepted_members.push((path, member, status));
        }
        if accepted_members.len() + 1 < MEMORY_AUTO_MERGE_MIN_CARDS {
            return Ok(None);
        }
        if changed_canonical {
            updated.updated_at_ms = now_ms;
            atomic_write_bytes(
                &canonical_path,
                serialize_card_markdown(&updated, canonical_status).as_bytes(),
            )?;
            next.insert_card_shared(canonical_path.clone(), updated.clone(), canonical_status);
            self.update_known_stamp(&canonical_path);
        }
        let mut archived_ids = Vec::with_capacity(accepted_members.len());
        let mut archived_uris = Vec::with_capacity(accepted_members.len());
        for (path, mut member, status) in accepted_members {
            member.archived = true;
            member.updated_at_ms = now_ms;
            atomic_write_bytes(&path, serialize_card_markdown(&member, status).as_bytes())?;
            archived_ids.push(member.card_id);
            archived_uris.push(member.uri.clone());
            next.insert_card_shared(path.clone(), member, status);
            self.update_known_stamp(&path);
        }
        for old_uri in &archived_uris {
            crate::library_graph_evolution::cascade_supersedes_in_table(
                self,
                &mut next,
                old_uri,
                &updated.uri,
                now_ms,
            );
        }
        next.rebuild_relations();
        self.index_dirty.store(true, Ordering::Relaxed);
        self.replace_table(next);
        Ok(Some(AutoMergeCluster {
            canonical_id: updated.card_id,
            canonical_uri: updated.uri,
            merged_ids: archived_ids,
            merged_uris: archived_uris,
            topic: plan.topic.clone(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axon_domain::MemoryKind;

    use super::*;
    use crate::card::types::CardWriteDraft;
    use crate::library::LibraryRuntime;

    const NS: &str = "workspace:auto-merge";
    const NOW: u64 = 1_800_000_000_000;

    fn draft(
        kind: MemoryKind,
        summary: &str,
        tags: &[&str],
        confidence_bp: u16,
        anti_pattern: Option<&str>,
    ) -> CardWriteDraft {
        CardWriteDraft {
            kind,
            summary: summary.to_owned(),
            evidence: format!("实测证据：{summary}"),
            title: Some(summary.chars().take(18).collect()),
            trigger_cue: Some("处理部署与日志相关问题时触发".to_owned()),
            anti_pattern: anti_pattern.map(str::to_owned),
            tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            body: None,
            supersedes_ids: Vec::new(),
            confidence_bp,
            importance_bp: 8_000,
            source_session: Some("auto-merge-test".to_owned()),
            palace_anchor: false,
            palace_loci: Vec::new(),
            modality: None,
            depends_on: Vec::new(),
            derived_from: Vec::new(),
            caused_by: Vec::new(),
        }
    }

    fn open_lib() -> (axon_test_support::TestTempDir, Arc<LibraryRuntime>) {
        let temp = axon_test_support::test_temp_dir();
        let lib = LibraryRuntime::open(temp.path().join("lib"), false).unwrap();
        (temp, lib)
    }

    fn write(lib: &Arc<LibraryRuntime>, draft: CardWriteDraft) -> MemoryCard {
        lib.write_card(draft, NOW, None, NS, None, false)
            .unwrap()
            .card
    }

    #[test]
    fn merges_three_similar_cards_preview_is_dry_and_apply_is_idempotent() {
        let (temp, lib) = open_lib();
        let canonical = write(
            &lib,
            draft(
                MemoryKind::Experience,
                "部署失败时先检查 SSH 443 端口与代理配置",
                &["deploy"],
                9_500,
                None,
            ),
        );
        let second = write(
            &lib,
            draft(
                MemoryKind::Experience,
                "部署失败时先检查 SSH 443 端口与代理设置",
                &["deploy"],
                9_000,
                Some("never disable retry backoff on rate limit"),
            ),
        );
        let third = write(
            &lib,
            draft(
                MemoryKind::Experience,
                "部署失败时先检查 SSH 443 端口与代理参数",
                &["deploy"],
                8_500,
                None,
            ),
        );

        let preview = lib.auto_merge_similar_cards(NOW + 10, true).unwrap();
        assert_eq!(preview.merged_clusters(), 1);
        assert_eq!(preview.merged_cards(), 2);
        assert_eq!(preview.clusters[0].canonical_id, canonical.card_id);
        let canonical_path = lib.library_root.join(&canonical.relative_path);
        let before = std::fs::read_to_string(&canonical_path).unwrap();
        assert!(!before.contains("[自动合并来源]"), "preview 不得落盘");
        assert_eq!(
            lib.snapshot()
                .cards_by_path
                .values()
                .filter(|entry| !entry.0.archived)
                .count(),
            3,
            "preview 不得归档碎片卡"
        );

        let report = lib.auto_merge_similar_cards(NOW + 20, false).unwrap();
        assert_eq!(report.merged_clusters(), 1);
        assert_eq!(report.merged_cards(), 2);
        let mut merged_ids = report.clusters[0].merged_ids.clone();
        merged_ids.sort_unstable();
        let mut expected = vec![second.card_id, third.card_id];
        expected.sort_unstable();
        assert_eq!(merged_ids, expected);

        let snap = lib.snapshot();
        let (updated_canonical, _) = snap
            .find_by_id(canonical.card_id)
            .map(|(card, status)| (card.clone(), *status))
            .unwrap();
        assert!(!updated_canonical.archived);
        assert!(updated_canonical.derived_from.contains(&second.uri));
        assert!(updated_canonical.derived_from.contains(&third.uri));
        assert!(updated_canonical.evidence.contains(&format!(
            "[自动合并来源] {} (memoryId={})",
            second.uri, second.card_id
        )));
        assert!(
            updated_canonical
                .anti_pattern
                .contains("never disable retry backoff"),
            "规范卡为空的 anti_pattern 应继承成员"
        );
        for id in [second.card_id, third.card_id] {
            let frag = snap.find_by_id(id).map(|(card, _)| card.clone()).unwrap();
            assert!(frag.archived, "碎片卡必须归档");
        }

        // 重新打开物理库，确认规范卡与碎片归档均已落盘。
        drop(lib);
        let reopened = LibraryRuntime::open(temp.path().join("lib"), false).unwrap();
        let cold = reopened.snapshot();
        let cold_canonical = cold
            .find_by_id(canonical.card_id)
            .map(|(card, _)| card.clone())
            .unwrap();
        assert!(cold_canonical.evidence.contains("[自动合并来源]"));
        assert_eq!(cold_canonical.derived_from.len(), 2);
        for id in [second.card_id, third.card_id] {
            assert!(cold.find_by_id(id).unwrap().0.archived);
        }

        let again = reopened.auto_merge_similar_cards(NOW + 30, false).unwrap();
        assert_eq!(again.merged_clusters(), 0, "重复运行必须幂等");
    }

    #[test]
    fn two_similar_cards_and_excluded_types_or_anchors_are_never_merged() {
        let (_temp, lib) = open_lib();
        write(
            &lib,
            draft(
                MemoryKind::Experience,
                "数据库迁移前先备份快照与校验和甲",
                &["migration"],
                9_000,
                None,
            ),
        );
        write(
            &lib,
            draft(
                MemoryKind::Experience,
                "数据库迁移前先备份快照与校验和乙",
                &["migration"],
                8_900,
                None,
            ),
        );
        assert_eq!(
            lib.auto_merge_similar_cards(NOW, false)
                .unwrap()
                .merged_clusters(),
            0,
            "同主题 2 条不得自动合并"
        );

        for suffix in ["甲", "乙", "丙"] {
            let item = draft(
                MemoryKind::Profile,
                &format!("用户偏好深色主题与紧凑列表{suffix}"),
                &["preference-topic"],
                8_000,
                None,
            );
            lib.write_card(
                item,
                NOW,
                Some("owner".to_owned()),
                "personal:owner",
                None,
                false,
            )
            .unwrap();
        }
        for suffix in ["甲", "乙", "丙"] {
            let mut item = draft(
                MemoryKind::Knowledge,
                &format!("发布流程必须等待全量门禁{suffix}"),
                &["release-topic"],
                8_000,
                None,
            );
            item.palace_anchor = true;
            lib.write_card(item, NOW, None, NS, None, false).unwrap();
        }
        let report = lib.auto_merge_similar_cards(NOW, false).unwrap();
        assert_eq!(
            report.merged_clusters(),
            0,
            "profile/preference 与 palace_anchor 必须被排除"
        );
    }

    #[test]
    fn merge_respects_evidence_budget_and_keeps_unmerged_fragment_active() {
        let (_temp, lib) = open_lib();
        let mut canonical_draft = draft(
            MemoryKind::Knowledge,
            "证据预算上限主题：合并时必须守住总长度甲",
            &["evidence-budget"],
            9_500,
            None,
        );
        canonical_draft.evidence = "规".repeat(16_000);
        let canonical = write(&lib, canonical_draft);
        let mut fragments = Vec::new();
        for (suffix, conf) in [("乙", 9_000u16), ("丙", 8_900), ("丁", 8_800)] {
            let mut item = draft(
                MemoryKind::Knowledge,
                &format!("证据预算上限主题：合并时必须守住总长度{suffix}"),
                &["evidence-budget"],
                conf,
                None,
            );
            item.evidence = "证".repeat(1_200);
            fragments.push(write(&lib, item));
        }
        let report = lib.auto_merge_similar_cards(NOW + 100, false).unwrap();
        assert_eq!(report.merged_clusters(), 1);
        assert!(
            report.merged_cards() < 3,
            "超出证据预算的碎片必须跳过，不能全部并入"
        );
        let snap = lib.snapshot();
        let updated = snap
            .find_by_id(canonical.card_id)
            .map(|(card, _)| card.clone())
            .unwrap();
        assert!(
            updated.evidence.chars().count() <= EVIDENCE_MAX_CHARS,
            "合并后证据不得超过 {} 字符，实际 {}",
            EVIDENCE_MAX_CHARS,
            updated.evidence.chars().count()
        );
        let active_fragments = fragments
            .iter()
            .filter(|card| !snap.find_by_id(card.card_id).unwrap().0.archived)
            .count();
        assert_eq!(
            active_fragments,
            3 - report.merged_cards(),
            "被跳过的碎片必须保持活跃"
        );
    }
}
