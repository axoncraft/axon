//! 写入近似重复闸门：同 namespace、同 kind 活跃卡的 Token 集合 Jaccard 检索。

use std::collections::HashSet;

use axon_domain::MemoryKind;

use crate::card::types::{
    AntiPatternConflict, MEMORY_ANTI_PATTERN_BLOCK_BASIS_POINTS,
    MEMORY_ANTI_PATTERN_MIN_SHARED_TOKENS, MemoryCard, SimilarExistingCard,
};
use crate::index::tokenize::tokenize_text;
use crate::library::LibraryRuntime;

fn similarity_tokens(title: &str, tags: &[String], summary: &str) -> HashSet<String> {
    let text = format!("{} {} {}", title.trim(), tags.join(" "), summary.trim());
    tokenize_text(&text).into_iter().collect()
}

/// 计算写入候选的预测编码惊奇度（basis points, 0..=10000）。
#[must_use]
pub fn compute_surprise_basis_points(
    similar_bp: u16,
    is_superseding: bool,
    has_anti_pattern: bool,
    has_anti_pattern_conflict: bool,
) -> u16 {
    let mut score = i32::from(10_000_u16.saturating_sub(similar_bp));
    if is_superseding {
        score += 3_000;
    }
    if has_anti_pattern_conflict {
        score += 2_500;
    } else if has_anti_pattern {
        score += 1_500;
    }
    score.clamp(0, 10_000) as u16
}

/// 返回两组 token 集合的 Jaccard 相似度（basis points）；任一为空时为 0。
#[must_use]
pub(crate) fn token_jaccard_basis_points(left: &HashSet<String>, right: &HashSet<String>) -> u16 {
    if left.is_empty() || right.is_empty() {
        return 0;
    }
    let shared = left.iter().filter(|token| right.contains(*token)).count();
    let union = left.len() + right.len() - shared;
    if union == 0 {
        return 0;
    }
    ((shared as f64 / union as f64) * 10_000.0)
        .round()
        .clamp(0.0, 10_000.0) as u16
}

impl LibraryRuntime {
    /// 按标题+标签+摘要 Token 集合 Jaccard 查找同命名空间、同 kind 的最相似活跃卡。
    #[must_use]
    pub fn find_similar_card_by_tokens(
        &self,
        namespace_ref: &str,
        kind: MemoryKind,
        title: &str,
        tags: &[String],
        summary: &str,
        min_similarity_bp: u16,
    ) -> Option<SimilarExistingCard> {
        let candidate = similarity_tokens(title, tags, summary);
        if candidate.is_empty() {
            return None;
        }
        let table = self.read_snapshot();
        let mut best: Option<(u16, &MemoryCard)> = None;
        for entry in table.cards_by_path.values() {
            let card = &entry.0;
            if card.namespace_ref != namespace_ref
                || card.kind != kind
                || card.archived
                || table.is_superseded(card)
            {
                continue;
            }
            let existing = similarity_tokens(&card.title, &card.tags, &card.summary);
            let similarity_bp = token_jaccard_basis_points(&candidate, &existing);
            if similarity_bp >= min_similarity_bp
                && best.is_none_or(|(current, _)| similarity_bp > current)
            {
                best = Some((similarity_bp, card));
            }
        }
        best.map(|(similarity_bp, card)| SimilarExistingCard {
            card_id: card.card_id,
            uri: card.uri.clone(),
            summary: card.summary.clone(),
            similarity_bp,
        })
    }

    /// 结合词面 Jaccard 与可选语义向量余弦相似度查找最相似活跃卡（取两者高分）。
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn find_similar_card_semantic(
        &self,
        namespace_ref: &str,
        kind: MemoryKind,
        title: &str,
        tags: &[String],
        summary: &str,
        query_vec: Option<&[f32]>,
        vector_store: &crate::embedding::MemoryVectorStore,
        min_similarity_bp: u16,
    ) -> Option<SimilarExistingCard> {
        let candidate = similarity_tokens(title, tags, summary);
        let table = self.read_snapshot();
        let mut best: Option<(u16, &MemoryCard)> = None;
        for entry in table.cards_by_path.values() {
            let card = &entry.0;
            if card.namespace_ref != namespace_ref
                || card.kind != kind
                || card.archived
                || table.is_superseded(card)
            {
                continue;
            }
            let lex_bp = if candidate.is_empty() {
                0
            } else {
                let existing = similarity_tokens(&card.title, &card.tags, &card.summary);
                token_jaccard_basis_points(&candidate, &existing)
            };
            let vec_bp = query_vec
                .and_then(|qv| {
                    let existing_vec = self.vector_for_card(card, vector_store)?;
                    if existing_vec.len() != qv.len() {
                        return None;
                    }
                    let sim = axon_memory_simd::cosine_similarity(qv, &existing_vec);
                    (sim >= 0.90).then(|| (sim * 10_000.0).round().clamp(0.0, 10_000.0) as u16)
                })
                .unwrap_or(0);
            let similarity_bp = lex_bp.max(vec_bp);
            if similarity_bp >= min_similarity_bp
                && best.is_none_or(|(current, _)| similarity_bp > current)
            {
                best = Some((similarity_bp, card));
            }
        }
        best.map(|(similarity_bp, card)| SimilarExistingCard {
            card_id: card.card_id,
            uri: card.uri.clone(),
            summary: card.summary.clone(),
            similarity_bp,
        })
    }

    /// 按候选标题+摘要 token 覆盖度查找同命名空间、同 kind 已有卡片的反模式约束。
    #[must_use]
    pub fn find_anti_pattern_conflict(
        &self,
        namespace_ref: &str,
        kind: MemoryKind,
        title: &str,
        summary: &str,
    ) -> Option<AntiPatternConflict> {
        let candidate = similarity_tokens(title, &[], summary);
        if candidate.is_empty() {
            return None;
        }
        let table = self.read_snapshot();
        let mut best: Option<(u16, usize, &MemoryCard)> = None;
        for entry in table.cards_by_path.values() {
            let card = &entry.0;
            if card.namespace_ref != namespace_ref
                || card.kind != kind
                || card.archived
                || table.is_superseded(card)
                || card.anti_pattern.trim().is_empty()
            {
                continue;
            }
            let anti_tokens = similarity_tokens("", &[], &card.anti_pattern);
            if anti_tokens.is_empty() {
                continue;
            }
            let shared = anti_tokens
                .iter()
                .filter(|token| candidate.contains(*token))
                .count();
            if shared < MEMORY_ANTI_PATTERN_MIN_SHARED_TOKENS {
                continue;
            }
            let similarity_bp =
                ((shared as f64 / anti_tokens.len() as f64) * 10_000.0).round() as u16;
            if similarity_bp >= MEMORY_ANTI_PATTERN_BLOCK_BASIS_POINTS
                && best.is_none_or(|(current_bp, current_shared, _)| {
                    (similarity_bp, shared) > (current_bp, current_shared)
                })
            {
                best = Some((similarity_bp, shared, card));
            }
        }
        best.map(|(similarity_bp, _, card)| AntiPatternConflict {
            card_id: card.card_id,
            uri: card.uri.clone(),
            anti_pattern: card.anti_pattern.clone(),
            similarity_bp,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::types::{MEMORY_SIMILAR_BLOCK_BASIS_POINTS, MEMORY_SIMILAR_HINT_BASIS_POINTS};

    fn tokens(title: &str, tags: &[&str], summary: &str) -> HashSet<String> {
        similarity_tokens(
            title,
            &tags
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>(),
            summary,
        )
    }

    #[test]
    fn token_jaccard_distinguishes_identical_and_unrelated() {
        let base = tokens("持久化规范", &["memory"], "记忆写入必须原子落盘并校验摘要");
        assert_eq!(token_jaccard_basis_points(&base, &base), 10_000);
        let other = tokens("部署脚本", &["ci"], "发布流水线先跑全部门禁再打标签");
        assert!(token_jaccard_basis_points(&base, &other) < MEMORY_SIMILAR_HINT_BASIS_POINTS);
    }

    #[test]
    fn near_duplicate_extension_lands_in_hint_band() {
        let base = tokens("", &[], "记忆写入必须原子落盘并校验摘要");
        let extended = tokens("", &[], "记忆写入必须原子落盘并校验摘要再登记遥测");
        let similarity = token_jaccard_basis_points(&base, &extended);
        assert!(
            (MEMORY_SIMILAR_HINT_BASIS_POINTS..MEMORY_SIMILAR_BLOCK_BASIS_POINTS)
                .contains(&similarity),
            "轻微扩写应落在提示带，实际 {similarity}"
        );
    }

    #[test]
    fn tiny_change_still_above_block_threshold() {
        let base = tokens("", &[], "记忆写入必须原子落盘并校验摘要");
        let same = tokens("", &[], "记忆写入必须原子落盘并校验摘要。");
        assert!(token_jaccard_basis_points(&base, &same) >= MEMORY_SIMILAR_BLOCK_BASIS_POINTS);
    }

    fn anti_pattern_card(lib: &std::sync::Arc<LibraryRuntime>) -> MemoryCard {
        let draft = crate::card::types::CardWriteDraft {
            kind: MemoryKind::Experience,
            summary: "日志治理规范卡片".to_owned(),
            evidence: "约束来自生产事故复盘".to_owned(),
            title: Some("日志治理".to_owned()),
            trigger_cue: Some("处理日志问题时触发".to_owned()),
            anti_pattern: Some(
                "print plaintext password access token to browser console".to_owned(),
            ),
            tags: vec!["logging".to_owned()],
            body: None,
            supersedes_ids: Vec::new(),
            confidence_bp: 9_000,
            importance_bp: 8_500,
            source_session: None,
            palace_anchor: false,
            palace_loci: Vec::new(),
            modality: None,
            depends_on: Vec::new(),
            derived_from: Vec::new(),
            caused_by: Vec::new(),
        };
        lib.write_card(
            draft,
            1_700_000_000_000,
            None,
            "workspace:test",
            None,
            false,
        )
        .unwrap()
        .card
    }

    #[test]
    fn anti_pattern_conflict_requires_shared_tokens_and_coverage() {
        let temp = axon_test_support::test_temp_dir();
        let lib = LibraryRuntime::open(temp.path().join("lib"), false).unwrap();
        let card = anti_pattern_card(&lib);
        let full = "print plaintext password access token to browser console again";
        let conflict = lib
            .find_anti_pattern_conflict("workspace:test", MemoryKind::Experience, "", full)
            .expect("覆盖度达标时必须命中反模式约束");
        assert_eq!(conflict.card_id, card.card_id);
        assert!(conflict.similarity_bp >= MEMORY_ANTI_PATTERN_BLOCK_BASIS_POINTS);

        for below in [
            "print plaintext password only",
            "print plaintext password access",
        ] {
            assert!(
                lib.find_anti_pattern_conflict("workspace:test", MemoryKind::Experience, "", below)
                    .is_none(),
                "未达到覆盖度/共享词元门槛不得拦截: {below}"
            );
        }
        assert!(
            lib.find_anti_pattern_conflict("workspace:other", MemoryKind::Experience, "", full)
                .is_none(),
            "不同 namespace 不得互相拦截"
        );
        assert!(
            lib.find_anti_pattern_conflict("workspace:test", MemoryKind::Knowledge, "", full)
                .is_none(),
            "不同 kind 不得互相拦截"
        );
        lib.set_archived(card.card_id, true, 1_700_000_001_000)
            .unwrap();
        assert!(
            lib.find_anti_pattern_conflict("workspace:test", MemoryKind::Experience, "", full)
                .is_none(),
            "归档卡不得继续拦截写入"
        );
    }
}
