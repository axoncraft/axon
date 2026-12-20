//! 语音前脑 5 个专属控制工具的执行器（从 `gateway_voice_dual_brain.rs` 拆出）。
//!
//! 明确区分「静默回落文案（仅当前脑未开麦时补播）」与「必须向用户播报的结果/失败回执」
//! （如 `query_handoff` 真实进度及工具失败/去重/未命中），杜绝顺口回应吞掉核心事实。

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use super::super::GatewayHttpState;
use super::super::gateway_voice_frames::StartRequest;
use super::super::gateway_voice_handoffs::CancelTarget;
use super::super::gateway_voice_metrics::VoiceMetrics;
use super::super::gateway_voice_turn::handoff_turn_json;
use super::super::voice_front_brain::{
    FrontBrainToolCall, TOOL_ANSWER_QUESTION, TOOL_CANCEL_HANDOFF, TOOL_COMPACT_CONTEXT,
    TOOL_HANDOFF_TO_AGENT, TOOL_QUERY_HANDOFF,
};
use super::DualBrainSession;
use super::helpers::{spawn_handoff_subscription, voice_envelope};

/// 前脑工具执行后的口头回执语义。
pub(super) enum ToolCallFeedback {
    /// 仅当前脑尚未发出任何口头正文时作为兜底补播（模型通常已顺口回应）。
    FallbackOnly(String),
    /// 必须呈现给界面并朗读的真实结果或失败/拒单回执，即使模型已开麦也不可吞掉。
    MustSpeak(String),
}

/// 前脑工具调用的执行上下文：会话、调用入参、本轮结果缓冲与连接标识。
///
/// 各字段分属不同借用：`dual` 与 `compacted`、`out_frames` 互不重叠，
/// 打包后仍可在函数内同时持有可变引用。
pub(super) struct ToolCallContext<'a> {
    pub dual: &'a mut DualBrainSession,
    pub call: FrontBrainToolCall,
    pub epoch: u32,
    pub state: &'a Arc<GatewayHttpState>,
    pub metrics: &'a Arc<VoiceMetrics>,
    pub request: &'a StartRequest,
    pub connection_session_id: &'a str,
    pub compacted: &'a mut bool,
    pub out_frames: &'a mut Vec<String>,
}

pub(super) async fn execute_tool_call(ctx: ToolCallContext<'_>) -> Option<ToolCallFeedback> {
    let ToolCallContext {
        dual,
        call,
        epoch,
        state,
        metrics,
        request,
        connection_session_id,
        compacted,
        out_frames,
    } = ctx;
    let Some(bound_sid) = dual.bound_session_id.clone() else {
        return Some(ToolCallFeedback::MustSpeak(
            "当前语音会话尚未就绪，请重新开启试试。".to_owned(),
        ));
    };
    match call.name.as_str() {
        TOOL_HANDOFF_TO_AGENT => {
            let instruction = call
                .arguments
                .get("instruction")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())?
                .to_owned();
            let urgency = call
                .arguments
                .get("urgency")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("normal");
            if dual
                .handoffs
                .check_duplicate(&instruction, Instant::now())
                .is_some()
            {
                metrics.record_handoff_deduplicated();
                return Some(ToolCallFeedback::MustSpeak(
                    "这件事已经在处理中了，稍后有结果马上告诉你。".to_owned(),
                ));
            }
            dual.handoff_seq = dual.handoff_seq.saturating_add(1);
            let backend_instruction = if urgency == "high" {
                format!(
                    "{instruction}\n（语音高紧急：跳过全量回归与长文档，只做定向验证，先给一句结论。）"
                )
            } else {
                instruction.clone()
            };
            let content = dual.history.recent_context(4).map_or_else(
                || backend_instruction.clone(),
                |recent| axon_prompts::render_voice_handoff_content(&backend_instruction, &recent),
            );
            let envelope = voice_envelope(
                request,
                &bound_sid,
                connection_session_id,
                dual.handoff_seq,
                &content,
            );
            let context = state.context.clone();
            match tokio::task::spawn_blocking(move || context.submit_external_event(envelope)).await
            {
                Ok(Ok(receipt)) => {
                    metrics.record_handoff_dispatched();
                    let handoff_iid = receipt.interaction_id.as_str().to_owned();
                    let stop = Arc::new(AtomicBool::new(false));
                    dual.handoffs.register(
                        handoff_iid.clone(),
                        instruction.clone(),
                        Arc::clone(&stop),
                        Instant::now(),
                    );
                    out_frames.push(handoff_turn_json(
                        &handoff_iid,
                        epoch,
                        bound_sid.as_str(),
                        &instruction,
                    ));
                    spawn_handoff_subscription(
                        state.context.clone(),
                        request.workspace_id.clone(),
                        handoff_iid,
                        epoch,
                        dual.handoff_tx.clone(),
                        stop,
                    );
                    Some(ToolCallFeedback::FallbackOnly(
                        "好的，我这就去处理，有结果马上告诉你。".to_owned(),
                    ))
                }
                _ => Some(ToolCallFeedback::MustSpeak(
                    "刚才没能顺利开始处理，请再说一次或稍后再试。".to_owned(),
                )),
            }
        }
        TOOL_QUERY_HANDOFF => {
            let handoff_id = call
                .arguments
                .get("handoff_id")
                .and_then(serde_json::Value::as_str);
            Some(ToolCallFeedback::MustSpeak(
                dual.handoffs.format_status_summary(handoff_id),
            ))
        }
        TOOL_CANCEL_HANDOFF => {
            let handoff_id = call
                .arguments
                .get("handoff_id")
                .and_then(serde_json::Value::as_str);
            match dual.handoffs.cancel_target(handoff_id) {
                CancelTarget::NotFound(_) => Some(ToolCallFeedback::MustSpeak(
                    "没有找到你要取消的那件事。".to_owned(),
                )),
                CancelTarget::AlreadyFinished(_) => Some(ToolCallFeedback::MustSpeak(
                    "那件事已经处理完了，不需要再取消。".to_owned(),
                )),
                CancelTarget::Queued(_) => Some(ToolCallFeedback::MustSpeak(
                    "这件事还在排队等着处理，当前正在做的是更早的那一件，我先不打断正在做的处理。"
                        .to_owned(),
                )),
                target @ (CancelTarget::Running(_) | CancelTarget::NoActive) => {
                    let running_id = match target {
                        CancelTarget::Running(id) => Some(id),
                        CancelTarget::NoActive => None,
                        _ => unreachable!(),
                    };
                    let interrupted = match state.voice_session_control.as_ref() {
                        Some(control) => {
                            let control = Arc::clone(control);
                            let sid = bound_sid.as_str().to_owned();
                            tokio::task::spawn_blocking(move || control.cancel_active_turn(&sid))
                                .await
                                .ok()
                                .and_then(Result::ok)
                                .unwrap_or(false)
                        }
                        None => false,
                    };
                    if interrupted {
                        if let Some(id) = running_id.as_deref() {
                            dual.handoffs.mark_cancelled(Some(id));
                        }
                        metrics.record_handoff_cancelled();
                        Some(ToolCallFeedback::FallbackOnly(
                            "好的，已经帮你停掉了。".to_owned(),
                        ))
                    } else {
                        Some(ToolCallFeedback::MustSpeak(
                            "当前没有正在处理中的事项。".to_owned(),
                        ))
                    }
                }
            }
        }
        TOOL_ANSWER_QUESTION => {
            let answer = call
                .arguments
                .get("answer")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())?;
            let call_id = call
                .arguments
                .get("call_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let Some(control) = state.voice_session_control.as_ref().map(Arc::clone) else {
                return Some(ToolCallFeedback::MustSpeak(
                    "暂时没法提交你的确认，请直接在界面上点选一下。".to_owned(),
                ));
            };
            let sid = bound_sid.as_str().to_owned();
            let answer_owned = answer.to_owned();
            let answered = tokio::task::spawn_blocking(move || {
                control.answer_question(&sid, call_id.as_deref(), &answer_owned)
            })
            .await
            .map_err(|_| "提交回答线程异常".to_owned())
            .and_then(|res| res);
            match answered {
                Ok(settled_call_id) => {
                    dual.handoffs.resume_after_answer(&settled_call_id);
                    metrics.record_question_answered();
                    Some(ToolCallFeedback::FallbackOnly(
                        "好的，收到，我这就继续处理。".to_owned(),
                    ))
                }
                Err(error) => Some(ToolCallFeedback::MustSpeak(format!(
                    "提交回答失败：{error}"
                ))),
            }
        }
        TOOL_COMPACT_CONTEXT => {
            let summary = call
                .arguments
                .get("summary")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())?;
            if dual.history.compact_with_summary(summary) {
                *compacted = true;
                metrics.record_front_brain_compaction();
                Some(ToolCallFeedback::FallbackOnly(
                    "嗯，我在听，继续说吧。".to_owned(),
                ))
            } else {
                None
            }
        }
        _ => None,
    }
}
