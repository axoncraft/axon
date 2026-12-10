//! 轮内工具回执批量折叠守卫：冷却、增量 O(1) 预筛短路与折叠 `call_id` 汇总。

use std::collections::{BTreeSet, VecDeque};

use crate::AgentModelHistorySnapshot;
use crate::tool_result_compactor::{
    TOOL_RESULT_FOLD_COOLDOWN_STEPS, TOOL_RESULT_FOLD_KEEP_RECENT, TOOL_RESULT_FOLD_MIN_CHARS,
    effective_fold_min_savings_chars, fold_stale_tool_results_snapshot_with_candidate_chars,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct NoopScanWatermark {
    msg_count: usize,
    candidate_saved_chars: usize,
    recent_tail_bytes: VecDeque<usize>,
}

/// 轮内半程工具结果折叠守卫。
#[derive(Debug, Default)]
pub(super) struct InTurnToolFoldGuard {
    last_fold_turn_index: Option<u32>,
    noop_watermark: Option<NoopScanWatermark>,
    folded_call_ids: BTreeSet<String>,
}

impl InTurnToolFoldGuard {
    /// 当未触发换窗且已过冷却步数时尝试执行半程折叠。
    ///
    /// 返回本次净节省的字符数（`None` 表示没有折叠）：调用方据此把 Provider 实测锚点
    /// 按节省量下调，而不是把锚点整个丢掉——锚点一旦丢失，换窗闸门就会在折叠之后失明。
    pub(super) fn maybe_fold(
        &mut self,
        messages: &mut AgentModelHistorySnapshot,
        turn_index: u32,
        trigger_tokens: u64,
    ) -> Option<usize> {
        let cooldown_elapsed = self
            .last_fold_turn_index
            .is_none_or(|prev| turn_index.saturating_sub(prev) >= TOOL_RESULT_FOLD_COOLDOWN_STEPS);
        if !cooldown_elapsed {
            return None;
        }
        let min_savings_chars = effective_fold_min_savings_chars(trigger_tokens);
        if self.can_short_circuit_noop(messages.as_slice(), min_savings_chars) {
            return None;
        }
        let (report, candidate_saved_chars) =
            fold_stale_tool_results_snapshot_with_candidate_chars(messages, min_savings_chars);
        if report.folded_count > 0 {
            let saved_chars = report.saved_chars;
            for call_id in report.folded_call_ids {
                self.folded_call_ids.insert(call_id);
            }
            self.last_fold_turn_index = Some(turn_index);
            self.noop_watermark = None;
            return Some(saved_chars);
        }
        self.noop_watermark = Some(capture_watermark(
            messages.as_slice(),
            candidate_saved_chars,
        ));
        None
    }

    pub(super) fn reset_after_rollover(&mut self) {
        self.last_fold_turn_index = None;
        self.noop_watermark = None;
        self.folded_call_ids.clear();
    }

    pub(super) fn into_folded_call_ids(self) -> Vec<String> {
        self.folded_call_ids.into_iter().collect()
    }

    fn can_short_circuit_noop(
        &mut self,
        messages: &[crate::AgentModelMessage],
        min_savings_chars: usize,
    ) -> bool {
        let Some(watermark) = self.noop_watermark.as_mut() else {
            return false;
        };
        if messages.len() < watermark.msg_count {
            self.noop_watermark = None;
            return false;
        }
        let tail = &messages[watermark.msg_count..];
        let mut new_tool_bytes = Vec::new();
        for message in tail {
            let Some(result) = message
                .provider_metadata
                .as_ref()
                .and_then(|meta| meta.tool_result.as_ref())
            else {
                continue;
            };
            if result.output.contains("builtin.read_file") || result.output.contains("builtin.edit")
            {
                // 出现新读/改操作可能让近 6 条内的读文件回执成为被覆盖条目，放行扫描一次。
                return false;
            }
            let eligible_bytes = if result.output.len() > TOOL_RESULT_FOLD_MIN_CHARS
                && !result.output.trim_start().starts_with("{\"folded\":true")
            {
                result.output.len()
            } else {
                0
            };
            new_tool_bytes.push(eligible_bytes);
        }
        if new_tool_bytes.is_empty() {
            watermark.msg_count = messages.len();
            return true;
        }
        let mut exposed_bytes = 0_usize;
        for bytes in new_tool_bytes {
            watermark.recent_tail_bytes.push_back(bytes);
            if watermark.recent_tail_bytes.len() > TOOL_RESULT_FOLD_KEEP_RECENT
                && let Some(exited) = watermark.recent_tail_bytes.pop_front()
            {
                exposed_bytes = exposed_bytes.saturating_add(exited);
            }
        }
        let upper_bound = watermark
            .candidate_saved_chars
            .saturating_add(exposed_bytes);
        if upper_bound >= min_savings_chars {
            return false;
        }
        watermark.candidate_saved_chars = upper_bound;
        watermark.msg_count = messages.len();
        true
    }
}

fn capture_watermark(
    messages: &[crate::AgentModelMessage],
    candidate_saved_chars: usize,
) -> NoopScanWatermark {
    let mut recent_tail_bytes = VecDeque::with_capacity(TOOL_RESULT_FOLD_KEEP_RECENT);
    for message in messages {
        let Some(result) = message
            .provider_metadata
            .as_ref()
            .and_then(|meta| meta.tool_result.as_ref())
        else {
            continue;
        };
        let eligible_bytes = if result.output.len() > TOOL_RESULT_FOLD_MIN_CHARS
            && !result.output.trim_start().starts_with("{\"folded\":true")
        {
            result.output.len()
        } else {
            0
        };
        if recent_tail_bytes.len() == TOOL_RESULT_FOLD_KEEP_RECENT {
            recent_tail_bytes.pop_front();
        }
        recent_tail_bytes.push_back(eligible_bytes);
    }
    NoopScanWatermark {
        msg_count: messages.len(),
        candidate_saved_chars,
        recent_tail_bytes,
    }
}
