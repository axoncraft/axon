//! Token 预算贪心背包器（Palace 强锚点保底 + 按分数顺序贪心装箱，严格不超出 `max_tokens`）。

use crate::card::types::{MEMORY_SUMMARY_MAX_TOKENS, MemoryCardRecord, estimate_l1_tokens};
use crate::retrieval::MemoryHybridHit;

/// 召回摘要压缩后的 Token 上限（与写入闸门共用同一值）。
pub const RECALL_SUMMARY_MAX_TOKENS: u32 = MEMORY_SUMMARY_MAX_TOKENS;

/// 把超过摘要上限的存量摘要按字符边界压到上限内（末尾补 `…`，只在内存副本生效）。
///
/// 口径与 [`estimate_l1_tokens`] 一致：CJK 单字 1 token，其余按 UTF-8 字节每 4 字节 1 token 上取整；
/// 未超限时原样返回。
#[must_use]
pub fn compact_recall_summary(summary: &str) -> String {
    if estimate_l1_tokens(summary) <= RECALL_SUMMARY_MAX_TOKENS {
        return summary.to_owned();
    }
    let budget = RECALL_SUMMARY_MAX_TOKENS.saturating_sub(1) as usize;
    let mut cjk = 0_usize;
    let mut other_bytes = 0_usize;
    let mut keep_bytes = 0_usize;
    for (index, ch) in summary.char_indices() {
        if crate::index::tokenize::is_cjk(ch) {
            cjk += 1;
        } else {
            other_bytes += ch.len_utf8();
        }
        if cjk + other_bytes.div_ceil(4) > budget {
            break;
        }
        keep_bytes = index + ch.len_utf8();
    }
    let mut compacted = String::with_capacity(keep_bytes + 3);
    compacted.push_str(&summary[..keep_bytes]);
    compacted.push('…');
    compacted
}

/// 带预算检索时参与背包挑选的排序候选池上限（与调用方未截断对照窗口保持一致）。
pub(crate) const TOKEN_BUDGET_CANDIDATE_POOL: usize = 200;

/// 生成卡片的标准 L1 摘要文本（与侧车 `l1_texts.bin` 完全同一口径，保证 token 估算一致）。
#[must_use]
pub fn render_card_l1_text(kind_code: &str, title: &str, summary: &str) -> String {
    let head = if title.trim().is_empty() {
        summary.trim()
    } else {
        title.trim()
    };
    format!("[{kind_code}] {head}\n{}", summary.trim())
}

fn record_l1_text(record: &MemoryCardRecord) -> String {
    let summary = record
        .record
        .source_trace
        .as_ref()
        .map_or("", |trace| trace.summary.as_str());
    render_card_l1_text(
        record.memory_kind.as_str(),
        record.title.as_deref().unwrap_or(""),
        summary,
    )
}

/// 零拷贝 Token 预算选择：输入为按分数降序排列的 `(L1 token 数, 是否锚点)` 切片，
/// 返回被挑中的原位置下标列表（保持原分数降序），总 token 严格 `<= max_tokens`。
///
/// 规则：先挑第一张能放进预算的强锚点卡保底，其余候选保持分数顺序贪心装入剩余预算，
/// 绝不为了塞入低分短卡而打乱高分优先顺序。
#[must_use]
pub(crate) fn select_budget_candidates(
    candidates: &[(u32, bool)],
    max_tokens: usize,
) -> Vec<usize> {
    if max_tokens == 0 || candidates.is_empty() {
        return Vec::new();
    }
    let mut used = 0_usize;
    let mut picked: Vec<usize> = Vec::with_capacity(candidates.len().min(32));
    let anchor_pos = candidates
        .iter()
        .position(|(tokens, is_anchor)| *is_anchor && (*tokens as usize) <= max_tokens);
    if let Some(pos) = anchor_pos {
        used += candidates[pos].0 as usize;
        picked.push(pos);
    }
    for (pos, &(tokens, _)) in candidates.iter().enumerate() {
        if anchor_pos == Some(pos) {
            continue;
        }
        let cost = tokens as usize;
        if used.saturating_add(cost) <= max_tokens {
            used += cost;
            picked.push(pos);
        }
    }
    picked.sort_unstable();
    picked
}

fn pack_items<T>(items: Vec<(u32, bool, T)>, max_tokens: usize) -> Vec<T> {
    let view: Vec<(u32, bool)> = items.iter().map(|(t, a, _)| (*t, *a)).collect();
    let mut slots: Vec<Option<T>> = items.into_iter().map(|(_, _, v)| Some(v)).collect();
    select_budget_candidates(&view, max_tokens)
        .into_iter()
        .filter_map(|pos| slots.get_mut(pos).and_then(Option::take))
        .collect()
}

/// 对按分数降序排列的 `MemoryCardRecord` 列表执行 Token 背包装箱（Palace 强锚点保底 + 按分数贪心）。
///
/// 返回结果保持原分数降序，累计 token 严格 `<= max_tokens`（没有任何候选单卡能放进预算时返回空）。
#[must_use]
pub fn pack_records_by_token_budget(
    records_in_score_order: Vec<MemoryCardRecord>,
    max_tokens: usize,
) -> Vec<MemoryCardRecord> {
    let items = records_in_score_order
        .into_iter()
        .map(|rec| {
            let tokens = estimate_l1_tokens(&record_l1_text(&rec));
            let anchor = rec.palace_anchor;
            (tokens, anchor, rec)
        })
        .collect();
    pack_items(items, max_tokens)
}

/// 对按分数降序排列的 `MemoryHybridHit` 列表执行 Token 背包装箱（Palace 强锚点保底 + 按分数贪心）。
#[must_use]
pub fn pack_scored_hits_by_token_budget(
    hits_in_score_order: Vec<MemoryHybridHit>,
    max_tokens: usize,
) -> Vec<MemoryHybridHit> {
    let items = hits_in_score_order
        .into_iter()
        .map(|hit| {
            let tokens = estimate_l1_tokens(&record_l1_text(&hit.record));
            let anchor = hit.record.palace_anchor;
            (tokens, anchor, hit)
        })
        .collect();
    pack_items(items, max_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_domain::MemorySourceOrigin;

    #[test]
    fn compact_recall_summary_keeps_short_and_bounds_long() {
        assert_eq!(compact_recall_summary("短摘要"), "短摘要");
        assert_eq!(compact_recall_summary(""), "");
        let exact = "记".repeat(MEMORY_SUMMARY_MAX_TOKENS as usize);
        assert_eq!(compact_recall_summary(&exact), exact);
        let long = "记".repeat(400);
        let compacted = compact_recall_summary(&long);
        assert!(compacted.ends_with('…'));
        assert!(estimate_l1_tokens(&compacted) <= RECALL_SUMMARY_MAX_TOKENS);
        assert_eq!(
            compacted.chars().filter(|ch| *ch == '记').count(),
            RECALL_SUMMARY_MAX_TOKENS as usize - 1
        );
        let mixed = format!("{}abc{}", "中文".repeat(60), "x".repeat(400));
        let compacted = compact_recall_summary(&mixed);
        assert!(compacted.ends_with('…'));
        assert!(estimate_l1_tokens(&compacted) <= RECALL_SUMMARY_MAX_TOKENS);
    }

    #[test]
    fn compacted_long_cards_fit_at_least_four_into_1024_budget() {
        let mut records = Vec::new();
        for (index, tokens) in [300_usize, 340, 380, 420, 460, 480].into_iter().enumerate() {
            let summary = "记".repeat(tokens);
            let mut record = rec(index as u64 + 1, &summary, false, 7_000 - index as u16);
            let compacted = compact_recall_summary(&summary);
            assert!(estimate_l1_tokens(&compacted) <= RECALL_SUMMARY_MAX_TOKENS);
            if let Some(trace) = record.record.source_trace.as_mut() {
                trace.summary = compacted;
            }
            records.push(record);
        }
        let packed = pack_records_by_token_budget(records, 1_024);
        assert!(
            (4..=8).contains(&packed.len()),
            "1024 预算应装下 4–8 张压缩后的长卡，实际 {}",
            packed.len()
        );
        let total: u32 = packed
            .iter()
            .map(|record| {
                let summary = record
                    .record
                    .source_trace
                    .as_ref()
                    .map_or("", |trace| trace.summary.as_str());
                estimate_l1_tokens(&render_card_l1_text(
                    record.memory_kind.as_str(),
                    record.title.as_deref().unwrap_or(""),
                    summary,
                ))
            })
            .sum();
        assert!(total <= 1_024, "压缩后装箱总 token {total} 不得超过预算");
    }

    fn rec(id: u64, summary: &str, anchor: bool, score_bp: u16) -> MemoryCardRecord {
        let mut r = MemoryCardRecord::fixture(
            id,
            Some(&format!("mem://t/{id}")),
            MemorySourceOrigin::AgentKnowledge,
            summary,
        );
        r.palace_anchor = anchor;
        r.decayed_score_basis_points = score_bp;
        r.title = Some(format!("卡{id}"));
        r
    }

    #[test]
    fn knapsack_keeps_anchor_and_never_exceeds_budget() {
        let anchor = rec(1, "锚点核心红线", true, 7000);
        let anchor_tokens = estimate_l1_tokens(&record_l1_text(&anchor)) as usize;
        let mut items = vec![rec(2, "a", false, 1000); 20];
        for (i, item) in items.iter_mut().enumerate() {
            item.record.id.0 = 100 + i as u64;
        }
        items.insert(5, anchor);
        let budget = anchor_tokens + 8;
        let packed = pack_records_by_token_budget(items, budget);
        assert!(
            packed.iter().any(|r| r.record.id.0 == 1),
            "锚点卡必须被保底装入"
        );
        let total: usize = packed
            .iter()
            .map(|r| estimate_l1_tokens(&record_l1_text(r)) as usize)
            .sum();
        assert!(total <= budget, "总 token {total} 不得超过预算 {budget}");
    }
}
