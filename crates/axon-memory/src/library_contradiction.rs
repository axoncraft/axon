//! 极性逻辑矛盾检测引擎：拦截同主题下相反规范（禁止 vs 必须）。

use std::collections::HashSet;

use axon_domain::MemoryKind;

use crate::card::types::MemoryCard;
use crate::embedding::MemoryVectorStore;
use crate::index::tokenize::informative_tokens;
use crate::library::LibraryRuntime;

const CONTRADICTION_MIN_SHARED_TOKENS: usize = 3;
const CONTRADICTION_MIN_JACCARD_BP: u16 = 5_000;
const CONTRADICTION_MIN_COSINE: f32 = 0.82;

/// 规则极性分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Polarity {
    /// 禁止/避免/禁用类规则。
    Prohibit,
    /// 必须/强制/始终类规则。
    Require,
    /// 中性陈述。
    Neutral,
}

/// 极性逻辑矛盾冲突命中。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContradictionConflict {
    /// 冲突的既有活跃卡 ID。
    pub card_id: u64,
    /// 冲突的既有活跃卡 URI。
    pub uri: String,
    /// 冲突卡片摘要。
    pub summary: String,
    /// 主题相似度（basis points）。
    pub topic_bp: u16,
}

const PROHIBIT_MARKERS: &[&str] = &[
    "禁止",
    "严禁",
    "不要",
    "切勿",
    "避免",
    "禁用",
    "废弃",
    "停止",
    "never",
    "avoid",
    "forbid",
    "disable",
    "deprecated",
    "do not",
    "don't",
];
const REQUIRE_MARKERS: &[&str] = &[
    "必须", "强制", "一律", "始终", "务必", "优先", "启用", "always", "must", "enforce", "require",
    "enable",
];

/// 判断文本极性（同时命中相反极性词时保守返回 `Neutral`）。
#[must_use]
pub fn detect_polarity(text: &str) -> Polarity {
    let lower = text.to_ascii_lowercase();
    let has_prohibit = PROHIBIT_MARKERS.iter().any(|m| lower.contains(m));
    let has_require = REQUIRE_MARKERS.iter().any(|m| lower.contains(m));
    match (has_prohibit, has_require) {
        (true, false) => Polarity::Prohibit,
        (false, true) => Polarity::Require,
        _ => Polarity::Neutral,
    }
}

fn topic_tokens_without_polarity(text: &str) -> HashSet<String> {
    let mut cleaned = text.to_ascii_lowercase();
    for m in PROHIBIT_MARKERS.iter().chain(REQUIRE_MARKERS.iter()) {
        cleaned = cleaned.replace(m, " ");
    }
    informative_tokens(&cleaned).into_iter().collect()
}

fn is_opposite(a: Polarity, b: Polarity) -> bool {
    matches!(
        (a, b),
        (Polarity::Prohibit, Polarity::Require) | (Polarity::Require, Polarity::Prohibit)
    )
}

fn jaccard_bp(a: &HashSet<String>, b: &HashSet<String>) -> (usize, u16) {
    if a.is_empty() || b.is_empty() {
        return (0, 0);
    }
    let shared = a.iter().filter(|t| b.contains(*t)).count();
    let union = a.len() + b.len() - shared;
    if union == 0 {
        return (0, 0);
    }
    let bp = ((shared as f64 / union as f64) * 10_000.0)
        .round()
        .clamp(0.0, 10_000.0) as u16;
    (shared, bp)
}

impl LibraryRuntime {
    /// 查找同 namespace、同 kind 活跃非替代卡中的极性逻辑矛盾。
    #[must_use]
    pub fn find_polarity_contradiction(
        &self,
        namespace_ref: &str,
        kind: MemoryKind,
        title: &str,
        summary: &str,
        query_vec: Option<&[f32]>,
        vector_store: &MemoryVectorStore,
    ) -> Option<ContradictionConflict> {
        let candidate_text = format!("{title} {summary}");
        let cand_pol = detect_polarity(&candidate_text);
        if cand_pol == Polarity::Neutral {
            return None;
        }
        let cand_tokens = topic_tokens_without_polarity(&candidate_text);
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
            let existing_text = format!("{} {}", card.title, card.summary);
            let ex_pol = detect_polarity(&existing_text);
            if !is_opposite(cand_pol, ex_pol) {
                continue;
            }
            let ex_tokens = topic_tokens_without_polarity(&existing_text);
            let (shared, lex_bp) = jaccard_bp(&cand_tokens, &ex_tokens);
            let lex_hit =
                shared >= CONTRADICTION_MIN_SHARED_TOKENS && lex_bp >= CONTRADICTION_MIN_JACCARD_BP;
            let vec_bp = query_vec
                .and_then(|qv| {
                    let ev = self.vector_for_card(card, vector_store)?;
                    if ev.len() != qv.len() {
                        return None;
                    }
                    let sim = axon_memory_simd::cosine_similarity(qv, &ev);
                    (sim >= CONTRADICTION_MIN_COSINE)
                        .then(|| (sim * 10_000.0).round().clamp(0.0, 10_000.0) as u16)
                })
                .unwrap_or(0);
            let topic_bp = if lex_hit { lex_bp.max(vec_bp) } else { vec_bp };
            if topic_bp > 0 && best.is_none_or(|(b, _)| topic_bp > b) {
                best = Some((topic_bp, card));
            }
        }
        best.map(|(topic_bp, card)| ContradictionConflict {
            card_id: card.card_id,
            uri: card.uri.clone(),
            summary: card.summary.clone(),
            topic_bp,
        })
    }

    /// 统计库内尚未解决的活跃极性矛盾卡对数量（供质量面板观测）。
    #[must_use]
    pub fn count_unresolved_contradictions(&self) -> usize {
        let table = self.read_snapshot();
        let active: Vec<(&MemoryCard, Polarity, HashSet<String>)> = table
            .cards_by_path
            .values()
            .map(|e| &e.0)
            .filter(|c| !c.archived && !table.is_superseded(c))
            .filter_map(|c| {
                let text = format!("{} {}", c.title, c.summary);
                let pol = detect_polarity(&text);
                (pol != Polarity::Neutral).then(|| (c, pol, topic_tokens_without_polarity(&text)))
            })
            .collect();
        let mut count = 0_usize;
        for i in 0..active.len() {
            let (ca, pa, ta) = &active[i];
            for (cb, pb, tb) in active.iter().skip(i + 1) {
                if ca.namespace_ref != cb.namespace_ref
                    || ca.kind != cb.kind
                    || !is_opposite(*pa, *pb)
                {
                    continue;
                }
                let (shared, bp) = jaccard_bp(ta, tb);
                if shared >= CONTRADICTION_MIN_SHARED_TOKENS && bp >= CONTRADICTION_MIN_JACCARD_BP {
                    count += 1;
                }
            }
        }
        count
    }
}
