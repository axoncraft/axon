//! 主会话委派事件入队：完成、失败、提问、异常结束与执行过程句。

use std::time::Instant;

use super::super::gateway_voice_handoffs::{SafeAnnouncement, clip_summary};
use super::super::gateway_voice_metrics::VoiceMetrics;
use super::super::gateway_voice_turn_stream::TurnSignal;
use super::super::voice_tone::speech_text_from_reply;
use super::{DualBrainSession, HandoffEvent};

impl DualBrainSession {
    /// 消费一条主会话委派通知并视情况入安全插话队列。
    pub(in crate::infrastructure::gateway_http) fn handle_handoff_event(
        &mut self,
        event: HandoffEvent,
        now: Instant,
        metrics: &VoiceMetrics,
    ) {
        if matches!(
            &event.signal,
            TurnSignal::Completed { .. }
                | TurnSignal::Failed { .. }
                | TurnSignal::Interrupted { .. }
                | TurnSignal::Closed { .. }
        ) {
            self.announcer.forget_progress(&event.interaction_id);
        }
        match event.signal {
            TurnSignal::Question {
                call_id, summary, ..
            } => {
                if let Some(handoff_id) = self.handoffs.mark_waiting_question(
                    &event.interaction_id,
                    call_id.clone(),
                    summary.clone(),
                ) {
                    self.announcer.push(SafeAnnouncement::Question {
                        handoff_id,
                        call_id,
                        summary: clip_summary(&summary),
                    });
                }
            }
            TurnSignal::Completed { response, .. } => {
                let response = response.unwrap_or_default();
                if let Some((handoff_id, instruction)) = self
                    .handoffs
                    .mark_completed(&event.interaction_id, response.clone())
                {
                    self.announcer.push(SafeAnnouncement::Completed {
                        handoff_id,
                        instruction,
                        summary: clip_summary(&speech_text_from_reply(&response)),
                    });
                }
            }
            TurnSignal::Failed { reason, .. } => {
                let effective = reason.unwrap_or_else(|| "执行失败".to_owned());
                if let Some((handoff_id, instruction)) = self
                    .handoffs
                    .mark_failed(&event.interaction_id, effective.clone())
                {
                    self.announcer.push(SafeAnnouncement::Failed {
                        handoff_id,
                        instruction,
                        reason: clip_summary(&effective),
                    });
                }
            }
            TurnSignal::Interrupted { .. } => {
                let _ = self
                    .handoffs
                    .mark_cancelled_by_interaction(&event.interaction_id);
            }
            TurnSignal::Closed { .. } => {
                let _ = self
                    .handoffs
                    .mark_failed(&event.interaction_id, "主会话事件流提前断开".to_owned());
            }
            TurnSignal::Delta { text, .. } => {
                self.announcer
                    .observe_progress_delta(&event.interaction_id, &text, now, metrics);
            }
            TurnSignal::ToolCall { .. } => {}
        }
    }
}
