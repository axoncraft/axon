//! 换窗时保留最近已完成轮次的「骨架」。
//!
//! 换窗的切片右边界停在当前用户请求，更早的轮次只剩 checkpoint 一份摘要。便签写得简略时，
//! 新窗口既不知道前两轮用户要什么、给过什么结论，也不知道读过哪些文件，只能重新全仓搜索。
//! 这里为最近 `ROLLOVER_SKELETON_TURNS` 个已完成轮次各保留一段极短骨架：用户诉求、assistant
//! 最终结论与已折叠成单行的工具定位符，总量受 `ROLLOVER_SKELETON_MAX_CHARS` 硬限约束，
//! 不会把新窗口的基线拖回去。

use crate::{AgentModelMessage, AgentModelMessageKind};

/// 保留骨架的已完成轮次数（不含当前活动轮）。
pub(super) const ROLLOVER_SKELETON_TURNS: usize = 2;
/// 单轮用户诉求的最大字符数。
const SKELETON_USER_MAX_CHARS: usize = 200;
/// 单轮 assistant 结论的最大字符数。
const SKELETON_CONCLUSION_MAX_CHARS: usize = 400;
/// 单轮最多保留的工具定位符条数。
const SKELETON_LOCATORS_PER_TURN: usize = 4;
/// 单轮工具定位符行的最大字符数。
const SKELETON_LOCATORS_MAX_CHARS: usize = 600;
/// 全部骨架合计的最大字符数（约 2K token 以内，远低于 3K token 预算）。
pub(super) const ROLLOVER_SKELETON_MAX_CHARS: usize = 3_000;
const ASSISTANT_ROLE: &str = "assistant";

/// 一个已完成轮次的骨架。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TurnSkeleton {
    /// 已渲染的多行骨架文本。
    pub(super) text: String,
    /// 该轮保留的工具定位符，供换窗说明去重。
    pub(super) locators: Vec<String>,
}

/// 提取最近已完成轮次的骨架，按时间从旧到新排列。
///
/// 最后一个真实用户请求视为当前活动轮，不参与骨架；它由 `active_turn_tail` 原样带入。
/// 合计超出字符预算时优先丢弃更旧的轮次。
pub(super) fn collect_recent_turn_skeletons(messages: &[AgentModelMessage]) -> Vec<TurnSkeleton> {
    let user_indexes = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.is_real_user_turn())
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if user_indexes.len() < 2 {
        return Vec::new();
    }
    let completed_count = user_indexes.len() - 1;
    let first_completed = completed_count.saturating_sub(ROLLOVER_SKELETON_TURNS);
    let mut skeletons = (first_completed..completed_count)
        .filter_map(|position| {
            let span = &messages[user_indexes[position]..user_indexes[position + 1]];
            render_turn_skeleton(span)
        })
        .collect::<Vec<_>>();
    while skeletons.len() > 1 && total_chars(&skeletons) > ROLLOVER_SKELETON_MAX_CHARS {
        skeletons.remove(0);
    }
    skeletons
}

fn total_chars(skeletons: &[TurnSkeleton]) -> usize {
    skeletons
        .iter()
        .map(|skeleton| skeleton.text.chars().count())
        .sum()
}

fn render_turn_skeleton(span: &[AgentModelMessage]) -> Option<TurnSkeleton> {
    let user = span.first()?;
    let user_text = squash_whitespace(&user.content);
    let conclusion = span
        .iter()
        .rev()
        .find(|message| {
            message.role == ASSISTANT_ROLE
                && message.kind == AgentModelMessageKind::Regular
                && !message.content.trim().is_empty()
        })
        .map(|message| squash_whitespace(&message.content));
    let locators = crate::tool_result_compactor::collect_recent_tool_locators(
        span,
        SKELETON_LOCATORS_PER_TURN,
    );
    if user_text.is_empty() && conclusion.is_none() && locators.is_empty() {
        return None;
    }
    let mut text = String::new();
    if !user_text.is_empty() {
        text.push_str("- 用户：");
        text.push_str(&truncate_chars(&user_text, SKELETON_USER_MAX_CHARS));
    }
    if let Some(conclusion) = conclusion {
        push_line(&mut text, "结论：");
        text.push_str(&truncate_chars(&conclusion, SKELETON_CONCLUSION_MAX_CHARS));
    }
    if !locators.is_empty() {
        push_line(&mut text, "已访问：");
        text.push_str(&truncate_chars(
            &locators.join("; "),
            SKELETON_LOCATORS_MAX_CHARS,
        ));
    }
    Some(TurnSkeleton { text, locators })
}

fn push_line(text: &mut String, label: &str) {
    if text.is_empty() {
        text.push_str("- ");
    } else {
        text.push_str("\n  ");
    }
    text.push_str(label);
}

fn squash_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_owned();
    }
    let mut truncated: String = value.chars().take(limit).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
#[path = "rollover_turn_skeleton_tests.rs"]
mod tests;
