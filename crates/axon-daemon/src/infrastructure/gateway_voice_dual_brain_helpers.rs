//! 语音双脑编排辅助：后台订阅转发、TTS 帧发送、语音信封与会话标识生成。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axon_domain::DaemonSessionId;
use axum::extract::ws::{Message, WebSocket};
use tokio::sync::mpsc as tokio_mpsc;

use super::super::gateway_voice_frames::StartRequest;
use super::super::gateway_voice_metrics::VoiceMetrics;
use super::super::gateway_voice_turn::{SpeakFrame, TurnCompletePlan, VoiceTurn};
use super::super::gateway_voice_turn_stream::{TurnSignal, spawn_turn_subscription};
use super::super::gateway_voice_worker::VoiceWorker;
use super::{GatewayHttpState, HandoffEvent};
use crate::application::ExternalEventEnvelope;
use crate::infrastructure::gateway_kernel::{GatewayContext, GatewayKernelError};

/// 语音事件的存活上限：超过这个时长的转写不再进入 turn。
const VOICE_EVENT_TTL_MS: u64 = 60_000;

/// 从语音会话请求解析发起端渠道枚举（移动端 `app-*` 走 `App`，其余走 `Desktop`）。
pub(in crate::infrastructure::gateway_http) fn voice_client_channel_kind(
    request: &StartRequest,
) -> axon_client_identity::ClientChannel {
    if request.client_session_id.starts_with("app-") {
        axon_client_identity::ClientChannel::App
    } else {
        axon_client_identity::ClientChannel::Desktop
    }
}

/// 从语音会话请求解析持久化与委派渠道记号（`"app"` 或 `"desktop"`）。
pub(in crate::infrastructure::gateway_http) fn voice_client_channel(
    request: &StartRequest,
) -> &'static str {
    voice_client_channel_kind(request).as_str()
}

/// RAII 工作区语音互斥锁：同工作区同一时刻只允许一路活跃语音会话。
pub(in crate::infrastructure::gateway_http) struct VoiceWorkspaceGuard {
    workspaces: Arc<Mutex<HashSet<String>>>,
    workspace_id: String,
}

impl VoiceWorkspaceGuard {
    /// 尝试占用工作区语音互斥名额；已被占用时返回 `None`。
    pub(in crate::infrastructure::gateway_http) fn try_acquire(
        workspaces: &Arc<Mutex<HashSet<String>>>,
        workspace_id: &str,
    ) -> Option<Self> {
        let mut guard = workspaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.insert(workspace_id.to_owned()) {
            return None;
        }
        Some(Self {
            workspaces: Arc::clone(workspaces),
            workspace_id: workspace_id.to_owned(),
        })
    }
}

impl Drop for VoiceWorkspaceGuard {
    fn drop(&mut self) {
        let mut guard = self
            .workspaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&self.workspace_id);
    }
}

pub(super) fn spawn_handoff_subscription(
    context: GatewayContext,
    workspace_id: String,
    interaction_id: String,
    epoch: u32,
    handoff_tx: tokio_mpsc::Sender<HandoffEvent>,
    stop: Arc<AtomicBool>,
) {
    let (sig_tx, mut sig_rx) = tokio_mpsc::channel(64);
    let iid_for_sub = interaction_id.clone();
    spawn_turn_subscription(context, workspace_id, iid_for_sub, epoch, sig_tx, stop);
    tokio::spawn(async move {
        while let Some(signal) = sig_rx.recv().await {
            let terminal = matches!(
                signal,
                TurnSignal::Completed { .. } | TurnSignal::Closed { .. }
            );
            if handoff_tx
                .send(HandoffEvent {
                    interaction_id: interaction_id.clone(),
                    signal,
                })
                .await
                .is_err()
            {
                break;
            }
            if terminal {
                break;
            }
        }
    });
}

pub(in crate::infrastructure::gateway_http) fn send_speaks(
    worker: Option<&Arc<VoiceWorker>>,
    speaks: &[SpeakFrame],
) {
    let Some(worker) = worker else {
        return;
    };
    for speak in speaks {
        worker.speak(
            &speak.turn_id,
            speak.epoch,
            speak.seq,
            &speak.text,
            speak.style.as_deref(),
        );
    }
}

pub(super) fn emit_front_clean_text(
    state: &Arc<GatewayHttpState>,
    voice: &mut VoiceTurn,
    worker: Option<&Arc<VoiceWorker>>,
    session_id: &DaemonSessionId,
    interaction_id: &str,
    accumulated: &mut String,
    piece: &str,
) {
    accumulated.push_str(piece);
    state
        .context
        .emit_voice_front_delta(session_id, interaction_id, piece);
    let speaks = voice.on_assistant_delta(piece);
    send_speaks(worker, &speaks);
}

pub(in crate::infrastructure::gateway_http) fn apply_turn_complete_plan(
    plan: TurnCompletePlan,
    worker: Option<&Arc<VoiceWorker>>,
    subscription: &mut Option<Arc<AtomicBool>>,
) -> Vec<String> {
    send_speaks(worker, &plan.speaks);
    if let Some(stop) = subscription.take() {
        stop.store(true, Ordering::Relaxed);
    }
    if let Some(epoch) = plan.finish_speak_epoch {
        if let Some(worker) = worker {
            worker.finish_speak(epoch);
        }
        return Vec::new();
    }
    plan.stop
        .map(|stop| vec![super::super::gateway_voice_turn::stop_audio_json(&stop)])
        .unwrap_or_default()
}

pub(super) async fn send_json(socket: &mut WebSocket, json: String) {
    let _ = socket.send(Message::Text(json.into())).await;
}

/// 语音转写提交到既有外部事件端口；渠道、车道键与文本入口一致（INV-1/INV-13）。
pub(in crate::infrastructure::gateway_http) fn voice_envelope(
    request: &StartRequest,
    session_id: &DaemonSessionId,
    connection_session_id: &str,
    seq: u32,
    content: &str,
) -> ExternalEventEnvelope {
    let now_ms = system_now_ms();
    let channel = voice_client_channel(request);
    ExternalEventEnvelope {
        client: Some("voice".to_owned()),
        source_channel: channel.to_owned(),
        event_id: format!("voice-{connection_session_id}-{seq}"),
        session_id: Some(session_id.clone()),
        workspace_id: request.workspace_id.clone(),
        observed_at_ms: now_ms,
        expires_at_ms: now_ms.saturating_add(VOICE_EVENT_TTL_MS),
        content: content.to_owned(),
        title: None,
        correlation_key: None,
        reply_channel: channel.to_owned(),
        reply_destination: request.reply_destination.clone(),
        attachments: Vec::new(),
        model: request.model.clone(),
        reasoning_effort: request.reasoning_effort.clone(),
        voice: true,
        client_location: request.client_location.clone(),
    }
}

/// 网关拒绝原因的中文稳定说法；不把内部错误原文透给客户端。
pub(in crate::infrastructure::gateway_http) fn reject_reason(
    error: &GatewayKernelError,
) -> &'static str {
    match error {
        GatewayKernelError::Ingress(_) | GatewayKernelError::IngressRejected { .. } => {
            "事件被网关拒绝"
        }
        GatewayKernelError::NotFound(_) => "目标不存在",
        GatewayKernelError::InvalidQuery(_) => "请求参数不合法",
        GatewayKernelError::Preparation(_) => "事件预处理失败",
        GatewayKernelError::InvalidLifecycle(_) => "网关正在停止",
        GatewayKernelError::ConnectionLimitReached(_) => "网关繁忙",
        GatewayKernelError::Adapter { .. }
        | GatewayKernelError::DuplicateAdapter(_)
        | GatewayKernelError::EmptyAdapterId => "网关内部错误",
    }
}

pub(in crate::infrastructure::gateway_http) fn new_session_id() -> String {
    static NEXT_WS_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = NEXT_WS_SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("ws-{nanos}-{seq}")
}

/// 在独立后台线程预热前脑模型连接与静态前缀（与语音 worker 预热并行）。
pub(in crate::infrastructure::gateway_http) fn spawn_front_brain_prewarm(
    state: &Arc<GatewayHttpState>,
    metrics: &Arc<VoiceMetrics>,
    client_channel: axon_client_identity::ClientChannel,
) {
    let Some(front_brain) = state.voice_front_brain.as_ref().map(Arc::clone) else {
        return;
    };
    let runtime = state.voice_runtime.snapshot();
    metrics.record_front_brain_prewarm();
    std::thread::spawn(move || {
        let persona = runtime.persona_instructions();
        let tone_tags = runtime.default_tone_tags().to_vec();
        front_brain.prewarm_for_channel(client_channel, &persona, &tone_tags);
    });
}

fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::{StartRequest, voice_client_channel, voice_client_channel_kind, voice_envelope};
    use axon_client_identity::ClientChannel;
    use axon_domain::DaemonSessionId;

    fn sample_request(client_session_id: &str) -> StartRequest {
        StartRequest {
            client_session_id: client_session_id.to_owned(),
            workspace_id: "ws-voice".to_owned(),
            reply_destination: "dest-voice".to_owned(),
            session_id: "sess-voice".to_owned(),
            lang: "zh-CN".to_owned(),
            tts: false,
            submit: true,
            model: None,
            reasoning_effort: None,
            client_location: None,
        }
    }

    #[test]
    fn voice_helpers_derive_client_channel_from_session_prefix() {
        let session_id = DaemonSessionId::new("01J8Z0000000000000000000V1").expect("合法会话 ID");

        let app_req = sample_request("app-123");
        assert_eq!(voice_client_channel_kind(&app_req), ClientChannel::App);
        assert_eq!(voice_client_channel(&app_req), "app");
        let app_env = voice_envelope(&app_req, &session_id, "conn-app", 1, "你好");
        assert_eq!(app_env.source_channel, "app");
        assert_eq!(app_env.reply_channel, "app");
        assert_eq!(app_env.client.as_deref(), Some("voice"));
        assert!(app_env.voice);

        let desktop_req = sample_request("desktop-123");
        assert_eq!(
            voice_client_channel_kind(&desktop_req),
            ClientChannel::Desktop
        );
        assert_eq!(voice_client_channel(&desktop_req), "desktop");
        let desktop_env = voice_envelope(&desktop_req, &session_id, "conn-desktop", 2, "测试");
        assert_eq!(desktop_env.source_channel, "desktop");
        assert_eq!(desktop_env.reply_channel, "desktop");
        assert_eq!(desktop_env.client.as_deref(), Some("voice"));
        assert!(desktop_env.voice);
    }
}
