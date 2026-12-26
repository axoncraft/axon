//! 自动召回候选的摘要压缩 + Token 预算装箱统计（只在内存副本生效，不写盘）。

use axon_memory::{
    MEMORY_SUMMARY_MAX_TOKENS, MemoryHybridHit, estimate_l1_tokens,
    retrieval::{compact_recall_summary, pack_scored_hits_by_token_budget, render_card_l1_text},
};

/// 一次召回装箱的预算观测读数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct RecallBudgetStats {
    pub(super) budget_used_tokens: u32,
    pub(super) candidate_count: u32,
    pub(super) dropped_by_budget: u32,
    pub(super) compacted_count: u32,
    pub(super) saved_tokens: u32,
}

fn l1_tokens_of_hit(hit: &MemoryHybridHit) -> u32 {
    let summary = hit
        .record
        .record
        .source_trace
        .as_ref()
        .map_or("", |trace| trace.summary.as_str());
    estimate_l1_tokens(&render_card_l1_text(
        hit.record.memory_kind.as_str(),
        hit.record.title.as_deref().unwrap_or(""),
        summary,
    ))
}

/// 压缩超限摘要后按 Token 预算装箱，并返回候选/丢弃/压缩统计。
pub(super) fn pack_recall_hits(
    mut candidates: Vec<MemoryHybridHit>,
    max_tokens: usize,
) -> (Vec<MemoryHybridHit>, RecallBudgetStats) {
    let candidate_count = u32::try_from(candidates.len()).unwrap_or(u32::MAX);
    // 尾部相对截断：当最高分已强命中时，剔除非锚点且远低于头部的弱噪尾项。
    if let Some(top_score) = candidates.iter().map(|h| h.score_basis_points).max()
        && top_score >= 4_000
    {
        let floor = (u32::from(top_score) * 38 / 100) as u16;
        candidates.retain(|h| h.record.palace_anchor || h.score_basis_points >= floor);
    }
    let mut compacted_count = 0_u32;
    let mut saved_tokens = 0_u32;
    for hit in &mut candidates {
        let Some(trace) = hit.record.record.source_trace.as_mut() else {
            continue;
        };
        let before = estimate_l1_tokens(&trace.summary);
        if before <= MEMORY_SUMMARY_MAX_TOKENS {
            continue;
        }
        let compacted = compact_recall_summary(&trace.summary);
        let after = estimate_l1_tokens(&compacted);
        trace.summary = compacted;
        compacted_count = compacted_count.saturating_add(1);
        saved_tokens = saved_tokens.saturating_add(before.saturating_sub(after));
    }
    let hits = pack_scored_hits_by_token_budget(candidates, max_tokens);
    let budget_used_tokens = hits
        .iter()
        .map(l1_tokens_of_hit)
        .fold(0_u32, u32::saturating_add);
    let hit_count = u32::try_from(hits.len()).unwrap_or(u32::MAX);
    let stats = RecallBudgetStats {
        budget_used_tokens,
        candidate_count,
        dropped_by_budget: candidate_count.saturating_sub(hit_count),
        compacted_count,
        saved_tokens,
    };
    (hits, stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_domain::{MemoryKind, MemorySourceOrigin};
    use axon_memory::{MemoryCardRecord, MemoryHybridExplain, MemoryHybridHit};

    fn hit(id: u64, summary: &str, score_basis_points: u16) -> MemoryHybridHit {
        let mut record = MemoryCardRecord::fixture(
            id,
            Some(&format!("memory-ref:test-{id}")),
            MemorySourceOrigin::AgentKnowledge,
            summary,
        );
        record.memory_kind = MemoryKind::Knowledge;
        record.title = Some(format!("卡{id}"));
        MemoryHybridHit {
            record,
            score_basis_points,
            text_score: None,
            vector_distance: None,
            text_rank: None,
            vector_rank: None,
            explain: MemoryHybridExplain {
                text_component_basis_points: 0,
                vector_component_basis_points: 0,
                governance_component_basis_points: 1,
                weights: "test",
            },
        }
    }

    #[test]
    fn pack_tracks_compaction_and_saved_tokens() {
        let long = hit(1, &"记".repeat(400), 9_000);
        let short = hit(2, "短摘要", 8_000);
        let (hits, stats) = pack_recall_hits(vec![long, short], 1_024);
        assert_eq!(hits.len(), 2);
        assert_eq!(stats.candidate_count, 2);
        assert_eq!(stats.compacted_count, 1);
        assert!(stats.saved_tokens > 0);
        assert_eq!(stats.dropped_by_budget, 0);
        assert!(stats.budget_used_tokens <= 1_024);
    }

    #[test]
    fn pack_tracks_budget_drops_across_many_long_cards() {
        let hits = (0..10)
            .map(|index| hit(index + 1, &"记".repeat(600), 9_000 - index as u16))
            .collect::<Vec<_>>();
        let (packed, stats) = pack_recall_hits(hits, 1_024);
        assert!(packed.len() >= 4 && packed.len() < 8);
        assert_eq!(stats.compacted_count, stats.candidate_count);
        assert_eq!(
            stats.dropped_by_budget,
            stats.candidate_count - packed.len() as u32
        );
        assert!(stats.budget_used_tokens <= 1_024);
    }
}
