//! `/api/v1/voice` WS 辅助处理与 RAII 生命周期守卫（从 `gateway_voice.rs` 拆出）。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use axon_domain::DaemonSessionId;
use axum::extract::ws::{Message, WebSocket};
use tokio::sync::mpsc as tokio_mpsc;

use super::super::gateway_voice_dual_brain::{
    apply_turn_complete_plan, reject_reason, send_speaks, voice_envelope,
};
use super::super::gateway_voice_frames::StartRequest;
use super::super::gateway_voice_metrics::VoiceMetrics;
use super::super::gateway_voice_out_frames::{error_json, error_json_with_family, state_json};
use super::super::gateway_voice_turn::{
    TurnPhase, VoiceTurn, drain_timeout_json, submit_rejected_json, turn_json,
};
use super::super::gateway_voice_turn_stream::{TurnSignal, spawn_turn_subscription};
use super::super::gateway_voice_worker::VoiceWorker;
use super::GatewayHttpState;

/// RAII 活跃会话计数守卫：确保 `session_started()` 后任意路径退出（含 panic unwind）必递减。
pub(super) struct ActiveSessionGuard {
    metrics: Arc<VoiceMetrics>,
}

impl ActiveSessionGuard {
    pub(super) fn new(metrics: Arc<VoiceMetrics>) -> Self {
        Self { metrics }
    }
}

impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        self.metrics.session_finished();
    }
}

/// 定稿提交所需的借用集合与本次定稿入参。
///
/// socket / voice 与订阅、通道分属不同字段，打包后仍可同时可变借用。
pub(super) struct FinalTurn<'a> {
    pub socket: &'a mut WebSocket,
    pub state: &'a Arc<GatewayHttpState>,
    pub voice: &'a mut VoiceTurn,
    pub subscription: &'a mut Option<Arc<AtomicBool>>,
    pub turn_tx: &'a tokio_mpsc::Sender<TurnSignal>,
    pub metrics: &'a Arc<VoiceMetrics>,
    pub request: &'a StartRequest,
    pub bound_sid: &'a DaemonSessionId,
    pub connection_session_id: &'a str,
    pub utterance_seq: u32,
    pub text: &'a str,
}

/// 提交定稿并为成功的一轮分配 epoch；返回还需要下发的状态帧。
pub(super) async fn handle_final(turn: FinalTurn<'_>) -> Vec<String> {
    let FinalTurn {
        socket,
        state,
        voice,
        subscription,
        turn_tx,
        metrics,
        request,
        bound_sid,
        connection_session_id,
        utterance_seq,
        text,
    } = turn;
    let content = text.trim();
    if content.is_empty() {
        voice.rejected();
        return vec![
            submit_rejected_json("转写文本为空"),
            state_json(TurnPhase::Listening.as_str()),
        ];
    }
    send_json(socket, state_json(TurnPhase::Thinking.as_str())).await;
    let envelope = voice_envelope(
        request,
        bound_sid,
        connection_session_id,
        utterance_seq,
        content,
    );
    let context = state.context.clone();
    let submitted =
        tokio::task::spawn_blocking(move || context.submit_external_event(envelope)).await;
    match submitted {
        Ok(Ok(receipt)) => {
            let interaction_id = receipt.interaction_id.as_str().to_owned();
            let assigned = voice.submitted(&interaction_id);
            let frame = turn_json(&interaction_id, &assigned, bound_sid.as_str());
            let stop = Arc::new(AtomicBool::new(false));
            if let Some(previous) = subscription.replace(Arc::clone(&stop)) {
                previous.store(true, Ordering::Relaxed);
            }
            spawn_turn_subscription(
                state.context.clone(),
                request.workspace_id.clone(),
                interaction_id,
                assigned.epoch,
                turn_tx.clone(),
                stop,
            );
            vec![frame]
        }
        Ok(Err(error)) => {
            voice.rejected();
            metrics.record_error("submit_rejected");
            vec![
                submit_rejected_json(reject_reason(&error)),
                state_json(TurnPhase::Listening.as_str()),
            ]
        }
        Err(_) => {
            voice.rejected();
            metrics.record_error("submit_rejected");
            vec![
                submit_rejected_json("提交任务未能完成"),
                state_json(TurnPhase::Listening.as_str()),
            ]
        }
    }
}

/// 处理订阅线程投递的助手增量、工具调用与终态；返回还需要下发的帧。
pub(super) fn handle_turn_signal(
    signal: &TurnSignal,
    voice: &mut VoiceTurn,
    subscription: &mut Option<Arc<AtomicBool>>,
    worker: Option<&Arc<VoiceWorker>>,
) -> Vec<String> {
    match signal {
        TurnSignal::Delta { epoch, text } => {
            if *epoch != voice.epoch() {
                return Vec::new();
            }
            let speaks = voice.on_assistant_delta(text);
            send_speaks(worker, &speaks);
            Vec::new()
        }
        TurnSignal::ToolCall { epoch } => {
            if *epoch == voice.epoch() {
                voice.on_tool_call(Instant::now());
            }
            Vec::new()
        }
        TurnSignal::Question { .. } => Vec::new(),
        TurnSignal::Completed { epoch, response } => {
            if *epoch != voice.epoch() {
                return Vec::new();
            }
            let plan = voice.on_turn_completed(Instant::now(), response.as_deref());
            apply_turn_complete_plan(plan, worker, subscription)
        }
        TurnSignal::Failed { epoch, .. }
        | TurnSignal::Interrupted { epoch }
        | TurnSignal::Closed { epoch } => {
            if *epoch != voice.epoch() {
                return Vec::new();
            }
            // 异常结束、中断或订阅断开后不会再有增量：按本轮结束收口，避免相位永久卡死。
            let plan = voice.on_turn_completed(Instant::now(), None);
            apply_turn_complete_plan(plan, worker, subscription)
        }
    }
}

pub(super) fn stop_subscription(slot: &mut Option<Arc<AtomicBool>>) {
    if let Some(stop) = slot.take() {
        stop.store(true, Ordering::Relaxed);
    }
}

pub(super) fn encode_audio_frame_into(frame: &mut Vec<u8>, epoch: u32, seq: u32, pcm: &[u8]) {
    frame.clear();
    frame.reserve(9 + pcm.len());
    frame.push(0x02);
    frame.extend_from_slice(&epoch.to_be_bytes());
    frame.extend_from_slice(&seq.to_be_bytes());
    frame.extend_from_slice(pcm);
}

pub(super) async fn reject(socket: &mut WebSocket, code: &str) {
    send_json(socket, error_json(code, "connect")).await;
    close(socket).await;
}

/// 停播回执超时：记 `internal` 并强制清理一侧的可见动作。
pub(super) async fn force_drain_cleanup(
    socket: &mut WebSocket,
    metrics: &Arc<VoiceMetrics>,
    subscription: &mut Option<Arc<AtomicBool>>,
) {
    metrics.record_error("internal");
    metrics.record_drain_timeout();
    send_json(socket, drain_timeout_json()).await;
    send_json(socket, state_json(TurnPhase::Listening.as_str())).await;
    stop_subscription(subscription);
}

pub(super) async fn send_json(socket: &mut WebSocket, payload: String) {
    let _ = socket.send(Message::Text(payload.into())).await;
}

/// 解析下行错误帧的 `detail.family`；非错误帧返回 `None`。
///
/// 返回值区分「不是错误」与「是错误但没有 family」，供调用方分别维护去重标志。
pub(super) fn error_family(text: &str) -> Option<Option<String>> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    if value.get("type").and_then(serde_json::Value::as_str) != Some("error") {
        return None;
    }
    let family = value
        .get("detail")
        .and_then(|detail| detail.get("family"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    Some(family)
}

/// 本轮最多下发一次 `tts_failed`：既不让失败静默，也不让错误帧洪泛挤占下行。
pub(super) async fn send_tts_failure_once(
    socket: &mut WebSocket,
    metrics: &VoiceMetrics,
    sent: &mut bool,
) {
    if *sent {
        return;
    }
    *sent = true;
    metrics.record_error("tts_failed");
    send_json(
        socket,
        error_json_with_family("tts_failed", "speaking", Some("tts")),
    )
    .await;
}

pub(super) async fn close(socket: &mut WebSocket) {
    let _ = socket.send(Message::Close(None)).await;
}
