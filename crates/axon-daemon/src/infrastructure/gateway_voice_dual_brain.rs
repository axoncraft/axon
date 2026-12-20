//! 语音双脑编排引擎：前脑快答、主会话异步委派（`handoff`）、安全插话与 M3 优雅回退。
//!
//! - 每次语音定稿优先交给前脑（`[voice].front_model` 或回退 `agent.default_model`）流式作答：
//!   增量文本一边切句送 TTS 合成播放，一边实时以轻气泡写入会话时间线，收口时定稿为
//!   已理解交互（不进 `work_items`）；
//! - 遇到需工具执行的长流程时，前脑仅调用 `handoff_to_agent` 投递 `ExternalEventEnvelope`
//!   （带 `voice: true` / 客户端 `"voice"` / 显式 `model` 与 `reasoning_effort`）并发出
//!   `background: true` 的 `turn` 帧让桌面挂载独立运行卡；
//! - 用户点击打断或上行 `CancelReason::UserCancel` **仅**中止当前前脑与 TTS，绝不中止主会话
//!   `Agent Run`；只有用户明确提出取消且前脑调用 `cancel_handoff` 时才调用 `cancel_active_turn`。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axon_domain::DaemonSessionId;
use axum::extract::ws::WebSocket;
use tokio::sync::mpsc as tokio_mpsc;

use super::GatewayHttpState;
use super::gateway_voice_frames::StartRequest;
use super::gateway_voice_handoffs::{SafeAnnouncement, SafeAnnouncer, VoiceHandoffRegistry};
use super::gateway_voice_metrics::VoiceMetrics;
use super::gateway_voice_out_frames::state_json;
use super::gateway_voice_turn::{TurnPhase, VoiceTurn, submit_rejected_json, turn_json};
use super::gateway_voice_turn_stream::TurnSignal;
use super::gateway_voice_worker::VoiceWorker;
use super::voice_front_brain::{FrontBrainHistory, FrontBrainRequest, FrontBrainTurnOutput};
use super::voice_tone::{
    StreamingToneParser, contains_prompt_leak, scrub_prompt_leak, strip_tone_header_with_tone_tags,
};

#[path = "gateway_voice_dual_brain_handoff_events.rs"]
mod handoff_events;
#[path = "gateway_voice_dual_brain_helpers.rs"]
mod helpers;
#[path = "gateway_voice_dual_brain_tools.rs"]
mod tools;
pub(super) use helpers::{
    VoiceWorkspaceGuard, apply_turn_complete_plan, new_session_id, reject_reason, send_speaks,
    spawn_front_brain_prewarm, voice_client_channel_kind, voice_envelope,
};
use helpers::{emit_front_clean_text, send_json};
use tools::{ToolCallContext, ToolCallFeedback, execute_tool_call};

/// 前脑回合启动所需的借用集合与本次入参：socket 与 voice 分属不同字段，可同时可变借用。
struct FrontTurnInput<'a> {
    socket: &'a mut WebSocket,
    state: &'a Arc<GatewayHttpState>,
    voice: &'a mut VoiceTurn,
    metrics: &'a Arc<VoiceMetrics>,
    request: &'a StartRequest,
    prompt_text: String,
    timeline_user_text: String,
    is_announcement: bool,
}

/// 前脑回合收尾所需的借用集合与本次结果。
struct FrontTurnOutcome<'a> {
    active: ActiveFrontTurn,
    result: Result<FrontBrainTurnOutput, String>,
    state: &'a Arc<GatewayHttpState>,
    voice: &'a mut VoiceTurn,
    worker: Option<&'a Arc<VoiceWorker>>,
    metrics: &'a Arc<VoiceMetrics>,
    request: Option<&'a StartRequest>,
    connection_session_id: &'a str,
}

/// 主会话委派事件聚合通道容量。
const HANDOFF_CHANNEL_CAPACITY: usize = 128;
/// 最近一次 `partial` 之后多久没有新识别就认为用户已不在说话。
const USER_SPEAKING_STALE: Duration = Duration::from_secs(4);

/// 前脑流式线程向 WS 主循环回传的事件。
pub(super) enum FrontBrainEvent {
    /// 增量文本片段。
    Delta { epoch: u32, text: String },
    /// 本轮前脑生成收口。
    Finished {
        epoch: u32,
        result: Result<FrontBrainTurnOutput, String>,
    },
}

/// 主会话委派事件转发给双脑主循环的消息。
pub(super) struct HandoffEvent {
    interaction_id: String,
    signal: TurnSignal,
}

struct ActiveFrontTurn {
    epoch: u32,
    interaction_id: String,
    session_id: DaemonSessionId,
    utterance: String,
    accumulated: String,
    cancel: Arc<AtomicBool>,
    is_announcement: bool,
    tone_tags: Vec<String>,
    tone_parser: StreamingToneParser,
    /// 本轮前脑输出已命中内部提示词痕迹：后续片段不再进字幕与 TTS，终态用兜底语。
    prompt_leak: bool,
}

/// 单条语音 WS 会话的双脑编排状态。
pub(super) struct DualBrainSession {
    bound_session_id: Option<DaemonSessionId>,
    workspace_terms: Vec<String>,
    history: FrontBrainHistory,
    handoffs: VoiceHandoffRegistry,
    announcer: SafeAnnouncer,
    active_front: Option<ActiveFrontTurn>,
    user_speaking: bool,
    /// 最近一次非空 `partial` 的到达时刻：杂音只出 `partial` 不出 `Final` 时，据此让「正在说话」自然过期。
    last_partial_at: Option<Instant>,
    handoff_seq: u32,
    fallback_recorded: bool,
    pub(super) front_tx: tokio_mpsc::UnboundedSender<FrontBrainEvent>,
    pub(super) front_rx: tokio_mpsc::UnboundedReceiver<FrontBrainEvent>,
    pub(super) handoff_tx: tokio_mpsc::Sender<HandoffEvent>,
    pub(super) handoff_rx: tokio_mpsc::Receiver<HandoffEvent>,
}

impl DualBrainSession {
    pub(super) fn new() -> Self {
        let (front_tx, front_rx) = tokio_mpsc::unbounded_channel();
        let (handoff_tx, handoff_rx) = tokio_mpsc::channel(HANDOFF_CHANNEL_CAPACITY);
        Self {
            bound_session_id: None,
            workspace_terms: Vec::new(),
            history: FrontBrainHistory::new(),
            handoffs: VoiceHandoffRegistry::new(),
            announcer: SafeAnnouncer::new(),
            active_front: None,
            user_speaking: false,
            last_partial_at: None,
            handoff_seq: 0,
            fallback_recorded: false,
            front_tx,
            front_rx,
            handoff_tx,
            handoff_rx,
        }
    }

    /// 仍有主会话异步委派在运行：通话超时判决需豁免，避免长任务等待被强制断线。
    pub(super) fn has_active_handoff(&self) -> bool {
        self.handoffs.has_active()
    }

    /// 安全播报队列是否有待播报通知。
    pub(super) fn has_pending_announcements(&self) -> bool {
        !self.announcer.is_empty()
    }

    /// 在 `start` 阶段将当前语音 WS 不可变绑定到客户端声明的主会话标识。
    pub(super) fn bind_session(&mut self, session_id: &str) -> Result<DaemonSessionId, ()> {
        let parsed = DaemonSessionId::new(session_id.trim().to_owned()).map_err(|_| ())?;
        self.bound_session_id = Some(parsed.clone());
        Ok(parsed)
    }

    /// 返回当前语音连接绑定的主会话标识。
    pub(super) fn bound_session_id(&self) -> Option<&DaemonSessionId> {
        self.bound_session_id.as_ref()
    }

    /// 设置当前会话的工作区高频术语清单（会话启动时固定，供前脑同音纠偏并保持前缀稳定）。
    pub(super) fn set_workspace_terms(&mut self, terms: Vec<String>) {
        self.workspace_terms = terms;
    }

    /// 提供给 ASR 后处理纠错模型的最近数轮简短上下文。
    pub(super) fn recent_context_for_correction(&self) -> Option<String> {
        self.history.recent_context(3)
    }

    /// 前脑已装配且当前模型/凭据可用时返回 `true`。
    pub(super) fn is_available(state: &GatewayHttpState) -> bool {
        state
            .voice_front_brain
            .as_ref()
            .is_some_and(|brain| brain.is_available())
    }

    /// 从宿主下发 JSON 文本帧中嗅探用户是否正在开口说话（`partial` 非空）。
    pub(super) fn observe_worker_text(&mut self, text: &str) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        if value.get("type").and_then(serde_json::Value::as_str) == Some("partial") {
            let speaking = value
                .get("text")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|partial| !partial.trim().is_empty());
            if speaking {
                self.user_speaking = true;
                self.last_partial_at = Some(Instant::now());
            }
        }
    }

    /// 用户此刻是否仍在说话：超过 [`USER_SPEAKING_STALE`] 没有新 `partial` 视为杂音已结束。
    pub(super) fn user_speaking_now(&self, now: Instant) -> bool {
        self.user_speaking
            && self
                .last_partial_at
                .is_some_and(|at| now.saturating_duration_since(at) < USER_SPEAKING_STALE)
    }

    /// 有排队播报、且只因「说话标记尚未过期」而没能开口时，返回该标记过期的时刻，供主循环据此唤醒。
    pub(super) fn announce_wake_deadline(&self, now: Instant) -> Option<Instant> {
        if self.announcer.is_empty() || !self.user_speaking_now(now) {
            return None;
        }
        self.last_partial_at.map(|at| at + USER_SPEAKING_STALE)
    }

    /// 标记用户当前一句话结束（`Final` / 取消 / 切回聆听）。
    pub(super) fn clear_speaking(&mut self) {
        self.user_speaking = false;
    }

    /// 记录一次回退 M3 直投模式的指标（单会话去重记一次即可）。
    pub(super) fn record_fallback_if_configured(
        &mut self,
        state: &GatewayHttpState,
        metrics: &VoiceMetrics,
    ) {
        if state.voice_front_brain.is_some() && !self.fallback_recorded {
            self.fallback_recorded = true;
            metrics.record_front_brain_fallback();
        }
    }

    /// 取消当前正在生成的前脑与 TTS；绝不向主会话已委派 `Agent Run` 发送取消。
    pub(super) fn cancel_front_only(&mut self) {
        self.user_speaking = false;
        if let Some(active) = self.active_front.take() {
            active.cancel.store(true, Ordering::Release);
        }
    }

    /// 取消当前前脑生成并把已输出片段异步落库收口，避免时间线气泡与事件订阅悬空。
    pub(super) fn cancel_front_and_settle(&mut self, state: &Arc<GatewayHttpState>) {
        self.user_speaking = false;
        if let Some(active) = self.active_front.take() {
            active.cancel.store(true, Ordering::Release);
            let context = state.context.clone();
            let sid = active.session_id;
            let iid = active.interaction_id;
            let text = active.accumulated;
            tokio::task::spawn_blocking(move || {
                let _ = context.complete_voice_front_turn(&sid, &iid, &text);
            });
        }
    }

    /// 当前是否有尚未收口的前脑请求正在生成。
    pub(super) fn has_active_front(&self) -> bool {
        self.active_front.is_some()
    }

    /// 语音定稿进入前脑快答流；返回需要立即下发给 WS 客户端的状态/轮次帧。
    pub(super) async fn start_user_turn(
        &mut self,
        socket: &mut WebSocket,
        state: &Arc<GatewayHttpState>,
        voice: &mut VoiceTurn,
        metrics: &Arc<VoiceMetrics>,
        request: &StartRequest,
        utterance: &str,
    ) -> Vec<String> {
        self.user_speaking = false;
        let content = utterance.trim();
        if content.is_empty() {
            voice.rejected();
            return vec![
                submit_rejected_json("转写文本为空"),
                state_json(TurnPhase::Listening.as_str()),
            ];
        }
        self.start_front_turn_inner(FrontTurnInput {
            socket,
            state,
            voice,
            metrics,
            request,
            prompt_text: content.to_owned(),
            timeline_user_text: content.to_owned(),
            is_announcement: false,
        })
        .await
    }

    async fn start_front_turn_inner(&mut self, input: FrontTurnInput<'_>) -> Vec<String> {
        let FrontTurnInput {
            socket,
            state,
            voice,
            metrics,
            request,
            prompt_text,
            timeline_user_text,
            is_announcement,
        } = input;
        if self.active_front.is_some() {
            self.cancel_front_and_settle(state);
        }
        let Some(front_brain) = state.voice_front_brain.as_ref().map(Arc::clone) else {
            voice.rejected();
            return vec![state_json(TurnPhase::Listening.as_str())];
        };
        let Some(session_id) = self.bound_session_id.clone() else {
            voice.rejected();
            metrics.record_error("submit_rejected");
            return vec![
                submit_rejected_json("会话标识无效"),
                state_json(TurnPhase::Listening.as_str()),
            ];
        };
        send_json(socket, state_json(TurnPhase::Thinking.as_str())).await;

        let context = state.context.clone();
        let open_sid = session_id.clone();
        let workspace_id = request.workspace_id.clone();
        let reply_destination = request.reply_destination.clone();
        let opened = tokio::task::spawn_blocking(move || {
            context.open_voice_front_turn(
                &open_sid,
                &workspace_id,
                &reply_destination,
                &timeline_user_text,
            )
        })
        .await;

        let front_iid = match opened {
            Ok(Ok(id)) => id,
            Ok(Err(error)) => {
                voice.rejected();
                metrics.record_error("submit_rejected");
                return vec![
                    submit_rejected_json(reject_reason(&error)),
                    state_json(TurnPhase::Listening.as_str()),
                ];
            }
            Err(_) => {
                voice.rejected();
                metrics.record_error("submit_rejected");
                return vec![
                    submit_rejected_json("打开语音会话气泡失败"),
                    state_json(TurnPhase::Listening.as_str()),
                ];
            }
        };

        let assigned = voice.submitted(&front_iid);
        let turn_frame = turn_json(&front_iid, &assigned, session_id.as_str());
        let cancel = Arc::new(AtomicBool::new(false));
        let front_session_id = session_id.as_str().to_owned();
        let voice_runtime = state.voice_runtime.snapshot();
        let active_tone_tags = if request.tts {
            voice_runtime.default_tone_tags().to_vec()
        } else {
            Vec::new()
        };
        self.active_front = Some(ActiveFrontTurn {
            epoch: assigned.epoch,
            interaction_id: front_iid,
            session_id,
            utterance: prompt_text.clone(),
            accumulated: String::new(),
            cancel: Arc::clone(&cancel),
            is_announcement,
            tone_tags: active_tone_tags.clone(),
            tone_parser: StreamingToneParser::with_tone_tags(&active_tone_tags),
            prompt_leak: false,
        });

        let mut front_request = FrontBrainRequest {
            session_id: front_session_id,
            workspace_terms: self.workspace_terms.clone(),
            persona_instructions: String::new(),
            tone_tags: active_tone_tags,
            checkpoint: self.history.checkpoint().map(str::to_owned),
            history: self.history.messages(),
            active_handoffs: self.handoffs.snapshot(),
            budget_warning: self.history.budget_warning(),
            user_utterance: prompt_text,
            client_channel: helpers::voice_client_channel_kind(request),
            cancel,
        };
        let tx = self.front_tx.clone();
        let epoch = assigned.epoch;
        std::thread::spawn(move || {
            front_request.persona_instructions = voice_runtime.persona_instructions();
            let delta_tx = tx.clone();
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                front_brain.stream_turn(
                    front_request,
                    Box::new(move |delta| {
                        let _ = delta_tx.send(FrontBrainEvent::Delta {
                            epoch,
                            text: delta.to_owned(),
                        });
                    }),
                )
            })) {
                Ok(outcome) => outcome,
                Err(_) => {
                    axon_logger::error("语音前脑线程发生未捕获异常");
                    Err("语音前脑内部异常".to_owned())
                }
            };
            let _ = tx.send(FrontBrainEvent::Finished { epoch, result });
        });

        vec![turn_frame]
    }

    /// 消费来自前脑流式线程的一条事件，返回需要下发到客户端 WS 的控制帧。
    pub(super) async fn handle_front_event(
        &mut self,
        event: FrontBrainEvent,
        state: &Arc<GatewayHttpState>,
        voice: &mut VoiceTurn,
        worker: Option<&Arc<VoiceWorker>>,
        metrics: &Arc<VoiceMetrics>,
        request: Option<&StartRequest>,
        connection_session_id: &str,
    ) -> Vec<String> {
        match event {
            FrontBrainEvent::Delta { epoch, text } => {
                let Some(active) = self.active_front.as_mut() else {
                    return Vec::new();
                };
                if active.epoch != epoch || active.cancel.load(Ordering::Acquire) {
                    return Vec::new();
                }
                let (resolved, clean) = active.tone_parser.push(&text);
                if let Some(directive) = resolved {
                    voice.set_turn_style(directive.map(|item| item.instruction));
                }
                if !clean.is_empty() {
                    if contains_prompt_leak(&clean) {
                        active.prompt_leak = true;
                    }
                    if !active.prompt_leak {
                        emit_front_clean_text(
                            state,
                            voice,
                            worker,
                            &active.session_id,
                            &active.interaction_id,
                            &mut active.accumulated,
                            &clean,
                        );
                    }
                }
                Vec::new()
            }
            FrontBrainEvent::Finished { epoch, result } => {
                let Some(active) = self.active_front.take() else {
                    return Vec::new();
                };
                if active.epoch != epoch {
                    self.active_front = Some(active);
                    return Vec::new();
                }
                if active.cancel.load(Ordering::Acquire) {
                    return Vec::new();
                }
                self.finish_front_turn(FrontTurnOutcome {
                    active,
                    result,
                    state,
                    voice,
                    worker,
                    metrics,
                    request,
                    connection_session_id,
                })
                .await
            }
        }
    }

    async fn finish_front_turn(&mut self, outcome: FrontTurnOutcome<'_>) -> Vec<String> {
        let FrontTurnOutcome {
            mut active,
            result,
            state,
            voice,
            worker,
            metrics,
            request,
            connection_session_id,
        } = outcome;
        let pending_tail = active.tone_parser.finish();
        if !pending_tail.is_empty() && !active.prompt_leak {
            let tail = scrub_prompt_leak(&pending_tail);
            if !tail.is_empty() {
                emit_front_clean_text(
                    state,
                    voice,
                    worker,
                    &active.session_id,
                    &active.interaction_id,
                    &mut active.accumulated,
                    &tail,
                );
            }
        }
        let mut extra_frames = Vec::new();
        let mut compacted_in_turn = false;
        let final_spoken = match result {
            Ok(output) => {
                metrics.record_front_brain_turn(output.ttft_ms);
                let (final_directive, mut spoken) =
                    strip_tone_header_with_tone_tags(&output.spoken_text, &active.tone_tags);
                if active.prompt_leak || contains_prompt_leak(&spoken) {
                    spoken = "抱歉，刚才那句没组织好，麻烦你再说一遍。".to_owned();
                }
                if active.tone_parser.resolved_instruction().is_none()
                    && let Some(directive) = final_directive
                {
                    voice.set_turn_style(Some(directive.instruction));
                }
                let mut must_speak = Vec::new();
                let mut fallbacks = Vec::new();
                if let Some(req) = request {
                    for call in output.tool_calls {
                        match execute_tool_call(ToolCallContext {
                            dual: self,
                            call,
                            epoch: active.epoch,
                            state,
                            metrics,
                            request: req,
                            connection_session_id,
                            compacted: &mut compacted_in_turn,
                            out_frames: &mut extra_frames,
                        })
                        .await
                        {
                            Some(ToolCallFeedback::MustSpeak(text)) => must_speak.push(text),
                            Some(ToolCallFeedback::FallbackOnly(text)) => fallbacks.push(text),
                            None => {}
                        }
                    }
                }
                let append_line = if !must_speak.is_empty() {
                    Some(must_speak.join(" "))
                } else if spoken.trim().is_empty() && !fallbacks.is_empty() {
                    Some(fallbacks.join(" "))
                } else {
                    None
                };
                if let Some(extra) = append_line {
                    let delta_piece = if spoken.trim().is_empty() {
                        extra
                    } else {
                        format!("\n{extra}")
                    };
                    spoken.push_str(&delta_piece);
                    state.context.emit_voice_front_delta(
                        &active.session_id,
                        &active.interaction_id,
                        &delta_piece,
                    );
                    let speaks = voice.on_assistant_delta(&delta_piece);
                    send_speaks(worker, &speaks);
                }
                spoken
            }
            Err(error) => {
                axon_logger::warning(&format!("语音前脑请求失败：{error}"));
                metrics.record_error("internal");
                let apology = "抱歉，刚才语音助手响应失败，请再说一次。".to_owned();
                voice.set_turn_style(Some("请用温和致歉、安抚用户的口吻回答".to_owned()));
                state.context.emit_voice_front_delta(
                    &active.session_id,
                    &active.interaction_id,
                    &apology,
                );
                let speaks = voice.on_assistant_delta(&apology);
                send_speaks(worker, &speaks);
                apology
            }
        };

        // 流式正文已进入时间线但终态文本为空时，以已发增量为准继续走朗读兜底，
        // 不能因为适配器遗漏终态字段就静默丢掉这一轮的语音收口。
        let final_spoken =
            if final_spoken.trim().is_empty() && !active.accumulated.trim().is_empty() {
                active.accumulated.clone()
            } else {
                final_spoken
            };

        let context = state.context.clone();
        let complete_sid = active.session_id.clone();
        let complete_iid = active.interaction_id.clone();
        let complete_text = final_spoken.clone();
        let _ = tokio::task::spawn_blocking(move || {
            context.complete_voice_front_turn(&complete_sid, &complete_iid, &complete_text)
        })
        .await;

        // 播报轮同样写回短期历史：否则前脑刚播完委派结论，紧接着的追问就会失忆。
        let history_utterance = if active.is_announcement {
            "（进度播报）"
        } else {
            active.utterance.as_str()
        };
        if !compacted_in_turn
            && !final_spoken.trim().is_empty()
            && self.history.push_turn(history_utterance, &final_spoken)
        {
            metrics.record_front_brain_compaction();
        }

        let plan = voice.on_turn_completed(Instant::now(), Some(&final_spoken));
        let complete_frames = apply_turn_complete_plan(plan, worker, &mut None);
        extra_frames.extend(complete_frames);
        extra_frames
    }

    /// 若当前处于安静的 `Listening` 且存在排队通知，拉起一条前脑安全插话轮次。
    pub(super) async fn maybe_announce_next(
        &mut self,
        socket: &mut WebSocket,
        state: &Arc<GatewayHttpState>,
        voice: &mut VoiceTurn,
        metrics: &Arc<VoiceMetrics>,
        request: Option<&StartRequest>,
    ) -> Vec<String> {
        let Some(request) = request else {
            return Vec::new();
        };
        if !Self::is_available(state) {
            return Vec::new();
        }
        let announcement = loop {
            let Some(candidate) = self.announcer.pop_if_ready(
                voice.phase(),
                self.user_speaking_now(Instant::now()),
                self.active_front.is_some(),
            ) else {
                return Vec::new();
            };
            // 提问在排队期间已被作答（例如在界面卡片上答掉），再口头转述就是过期播报。
            if let SafeAnnouncement::Question { call_id, .. } = &candidate
                && !self.handoffs.is_question_pending(call_id)
            {
                continue;
            }
            break candidate;
        };
        self.start_front_turn_inner(FrontTurnInput {
            socket,
            state,
            voice,
            metrics,
            request,
            prompt_text: announcement.into_prompt_text(),
            timeline_user_text: "（进度播报）".to_owned(),
            is_announcement: true,
        })
        .await
    }
}

impl Drop for DualBrainSession {
    fn drop(&mut self) {
        self.cancel_front_only();
    }
}

#[cfg(test)]
#[path = "gateway_voice_dual_brain_p0_tests.rs"]
mod p0_tests;
