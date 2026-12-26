//! 写入近似重复闸门：同 namespace、同 kind 活跃卡的 Token 集合 Jaccard 检索。

use std::collections::HashSet;

use axon_domain::MemoryKind;

use crate::card::types::{MemoryCard, SimilarExistingCard};
use crate::index::tokenize::tokenize_text;
use crate::library::LibraryRuntime;

fn similarity_tokens(title: &str, tags: &[String], summary: &str) -> HashSet<String> {
    let text = format!("{} {} {}", title.trim(), tags.join(" "), summary.trim());
    tokenize_text(&text).into_iter().collect()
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
}
