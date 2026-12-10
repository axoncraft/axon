//! 可回放过程读数的暂存与边界落库。
//!
//! `usageUpdate` 帧按 token 逐帧到达，数值逐帧变化。实时通道照常逐帧投递，持久面只留
//! 每条 provider 流最后一条：暂存是一次内存替换，写入发生在流收口、语义事件前与轮次边界。
//!
//! 与帧分类分开：这里只管「什么时候写」，哪些帧属于这一类由
//! `interaction_turn_event_frame_class` 决定。

use axon_session::RuntimeStore;
use axon_session_runtime::{RuntimeClock, RuntimeEvent};
use serde_json::Value;

use super::super::interaction_turn_generation_watch::usage_payload;
use super::RuntimeTurnEventSink;
use super::frame_class::LivePartKind;

/// 等待落库的过程读数（当前只有用量快照）。
///
/// 一条 provider 流会按 token 推出成百上千帧用量，数值逐帧变化；全都落库会把事件面
/// 撑成「每 token 一行」。这里只留最后一条，流收口时写一次即可，读数完全等价。
pub(super) struct PendingReplayCopy {
    pub(super) event_type: String,
    pub(super) payload_json: String,
}

impl<'a, S, P, C> RuntimeTurnEventSink<'a, S, P, C> {
    /// 暂存一条可回放的过程读数：同一条流只保留最后一条。
    ///
    /// 载荷由调用方复用实时投递那一份（已带 `interactionId`），这里只做一次字符串替换：
    /// 解析 JSON 与比对同值都推迟到边界那次写入，热路径上每 token 不再多一次解析。
    pub(super) fn stage_replay_copy(&self, event: &RuntimeEvent, payload: String) {
        *self
            .pending_replay_copy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(PendingReplayCopy {
            event_type: event.event_type.clone(),
            payload_json: payload,
        });
    }

    /// 排空累积正文并构造成快照事件载荷列表（不投递实时帧：实时侧已经看过增量）。
    ///
    /// 抽出纯载荷组装让调用方能把正文快照、用量读数与紧随其后的语义事件合进同一次
    /// 事务与 zstd 帧，不再在每个工具或轮次边界连做三次独立 `append_interaction_events`。
    pub(super) fn drain_live_part_snapshots(&self) -> Result<Vec<(String, String)>, String> {
        let parts = {
            let mut accumulated = self
                .live_parts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if accumulated.is_empty() {
                return Ok(Vec::new());
            }
            std::mem::take(&mut *accumulated)
        };
        let mut payloads = Vec::with_capacity(parts.len());
        for state in parts.into_values() {
            if state.text.is_empty() {
                continue;
            }
            let mut envelope = state.envelope;
            match state.kind {
                LivePartKind::Assistant => {
                    // 快照是「该 part 到此为止的全部正文」，不是增量：按替换语义落库，
                    // 回放直接把整段写进单元格，也不会让已经收过实时增量的渠道再追加一次。
                    envelope["kind"]["payload"]["content"] = Value::String(state.text);
                    envelope["kind"]["payload"]["delta"] = Value::Bool(false);
                }
                LivePartKind::Reasoning => {
                    envelope["kind"]["payload"]["delta"] = Value::String(state.text);
                }
            }
            payloads.push((
                "wire_event".to_owned(),
                serde_json::to_string(&envelope).map_err(|error| error.to_string())?,
            ));
        }
        Ok(payloads)
    }

    /// 取出待落库的用量快照（与上次已提交同值时跳过）；提交成功后再由
    /// [`Self::mark_replay_copy_committed`] 记录已提交值，避免失败后误判同值。
    pub(super) fn take_replay_copy_for_commit(&self) -> Option<((String, String), Option<Value>)> {
        let pending = self
            .pending_replay_copy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()?;
        // 同一条流里后面几帧会覆盖前面几帧，因此这里解析的是这条流最后一条读数。
        let body = usage_payload(&pending.payload_json);
        if let Some(body) = &body {
            let same = self
                .last_committed_usage
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(|last| last == body);
            if same {
                return None;
            }
        }
        Some(((pending.event_type, pending.payload_json), body))
    }

    /// 记录已经成功落库的用量快照。
    pub(super) fn mark_replay_copy_committed(&self, body: Option<Value>) {
        if let Some(body) = body {
            *self
                .last_committed_usage
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(body);
        }
    }

    /// 把暂存的读数落库：一段 provider 流只写一条，同值不重复写。
    ///
    /// 这是一次边界写入，不在每帧路径上：流收口、语义事件前、轮次边界各调用一次。
    /// 写失败只告警，不阻断本轮投递。
    pub(super) fn flush_replay_copy(&self)
    where
        S: RuntimeStore + Send + Sync,
        C: RuntimeClock,
    {
        let Some((payload, body)) = self.take_replay_copy_for_commit() else {
            return;
        };
        match self.store.append_interaction_events(
            self.session_id,
            self.host,
            self.interaction_id,
            self.lease_token,
            &[payload],
            self.clock.now_ms(),
        ) {
            Ok(_) => self.mark_replay_copy_committed(body),
            Err(error) => {
                axon_logger::warning(&format!("用量帧持久化失败（不影响本轮）: {error:?}"));
            }
        }
    }
}
