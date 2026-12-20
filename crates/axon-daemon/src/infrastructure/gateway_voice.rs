//! `/api/v1/voice` 的 WebSocket 入口：鉴权、升级、会话循环、超时与背压判决。
//!
//! 分工：本模块只管连接与编排；帧解析在 `gateway_voice_frames`，回合状态在
//! `gateway_voice_turn`，事件订阅在 `gateway_voice_turn_stream`，提供方工作线程与
//! 有界上行队列在 `gateway_voice_worker`，指标在 `gateway_voice_metrics`。

use super::GatewayHttpState;
use super::gateway_http_response::{bearer, unauthorized};
use super::gateway_voice_dual_brain::{
    DualBrainSession, VoiceWorkspaceGuard, new_session_id, spawn_front_brain_prewarm,
    voice_client_channel_kind,
};
use super::gateway_voice_frames::{CancelReason, Classified, StartRequest, classify};
use super::gateway_voice_metrics::VoiceMetrics;
use super::gateway_voice_out_frames::{backpressure_json, error_json, state_json};
use super::gateway_voice_ready::ready_json;
use super::gateway_voice_turn::{
    CancelOutcome, DrainedOutcome, TurnPhase, VoiceTurn, final_json, stop_audio_json,
    submit_rejected_json,
};
use super::gateway_voice_turn_stream::TurnSignal;
use super::gateway_voice_worker::{
    MAX_AUDIO_FRAME_BYTES, PushOutcome, VoiceOut, VoiceOutSender, VoiceWorker, WorkerSessionOptions,
};
use crate::infrastructure::gateway_auth::query_token;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Uri};
use axum::response::Response;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use tokio::sync::mpsc as tokio_mpsc;

#[path = "gateway_voice_helpers.rs"]
mod helpers;
pub use helpers::should_skip_asr_correction;
use helpers::{
    ActiveSessionGuard, FinalTurn, close, collect_session_hot_words, encode_audio_frame_into,
    error_family, force_drain_cleanup, handle_final, handle_turn_signal, maybe_correct_final_text,
    reject, send_json, send_tts_failure_once, stop_subscription,
};

/// 连续超限多久后断连（PROTOCOL §4.2 的 `backpressure` 条件）。
#[derive(Debug, Clone, Copy)]
pub struct VoiceTimeouts {
    /// 连接后无有效帧即关闭。
    pub idle: Duration,
    /// 单次会话最长时长。
    pub session: Duration,
    /// `start` 到提供方 `warm`。
    pub warmup: Duration,
    /// `stopAudio` 到客户端 `playbackDrained` 的回执上限（PROTOCOL §5）。
    pub drained: Duration,
}

impl VoiceTimeouts {
    /// 合同值：30 s 空闲、120 s 会话、10 s 预热、10 s 停播回执（PROTOCOL §5）。
    pub const fn production() -> Self {
        Self {
            idle: Duration::from_secs(30),
            session: Duration::from_secs(120),
            warmup: Duration::from_secs(10),
            drained: Duration::from_secs(10),
        }
    }
}

impl Default for VoiceTimeouts {
    fn default() -> Self {
        Self::production()
    }
}

/// 连续超限多久后断连（PROTOCOL §4.2 的 `backpressure` 条件）。
const BACKPRESSURE_DISCONNECT_AFTER: Duration = Duration::from_secs(10);
/// 下行输出有界通道容量：覆盖前脑流式与后脑直通播报叠加时的帧峰值，压低背压断连概率。
const VOICE_OUT_CAPACITY: usize = 256;
/// 回合事件订阅有界通道容量。
const TURN_SIGNAL_CAPACITY: usize = 128;

/// 超时判定：返回触发关闭的阶段；`idle` 仅在建连前或无排空等待的 `listening` 期生效。
fn timeout_stage(
    idle: Duration,
    idle_applies: bool,
    session: Option<Duration>,
    timeouts: &VoiceTimeouts,
) -> Option<&'static str> {
    if idle_applies && idle >= timeouts.idle {
        return Some("connect");
    }
    if session.is_some_and(|elapsed| elapsed >= timeouts.session) {
        return Some("listening");
    }
    None
}

/// WS 入口。
pub(super) async fn voice_ws(
    State(state): State<Arc<GatewayHttpState>>,
    headers: HeaderMap,
    uri: Uri,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !state.context.authorize_request(
        bearer(&headers),
        query_token(
            uri.path_and_query()
                .map(|value| value.as_str())
                .unwrap_or("/"),
        ),
    ) {
        return unauthorized();
    }
    let timeouts = state.voice_timeouts;
    let metrics = Arc::clone(&state.voice_metrics);
    upgrade.on_upgrade(move |socket| session(socket, state, timeouts, metrics))
}

async fn session(
    socket: WebSocket,
    state: Arc<GatewayHttpState>,
    timeouts: VoiceTimeouts,
    metrics: Arc<VoiceMetrics>,
) {
    serve_session(socket, &state, &timeouts, &metrics).await;
}

/// 会话主体；通过 RAII 守卫保证 `sessionsActive` 任何退出路径（含 unwind）均严格平衡。
async fn serve_session(
    mut socket: WebSocket,
    state: &Arc<GatewayHttpState>,
    timeouts: &VoiceTimeouts,
    metrics: &Arc<VoiceMetrics>,
) {
    let initial_runtime = state.voice_runtime.snapshot();
    send_json(&mut socket, ready_json(&initial_runtime)).await;
    let mut started = false;
    let mut request: Option<StartRequest> = None;
    let mut session_hot_words: Vec<String> = Vec::new();
    let mut connection_session_id = String::new();
    let mut last_activity = Instant::now();
    // 120 s 上限只约束单轮连续收音阶段，多轮连续对话切回 listening 时清零重计。
    let mut listening_started: Option<Instant> = None;
    let mut worker: Option<Arc<VoiceWorker>> = None;
    let mut worker_error_sent = false;
    let mut tts_error_sent = false;
    let (out_tx, mut out_rx) = tokio_mpsc::channel::<VoiceOut>(VOICE_OUT_CAPACITY);
    let mut out_sender = Some(VoiceOutSender::new(out_tx, Arc::clone(metrics)));
    let (turn_tx, mut turn_rx) = tokio_mpsc::channel::<TurnSignal>(TURN_SIGNAL_CAPACITY);
    let mut downlink_buf = Vec::with_capacity(9 + 6_400);
    let mut voice = VoiceTurn::new(timeouts.drained);
    let mut dual = DualBrainSession::new();
    let mut _workspace_guard: Option<VoiceWorkspaceGuard> = None;
    let mut _active_session_guard: Option<ActiveSessionGuard> = None;
    // 当前轮的事件订阅；换轮或收线时置位停止标志。
    let mut subscription: Option<Arc<AtomicBool>> = None;

    loop {
        let now = Instant::now();
        let idle = now.saturating_duration_since(last_activity);
        let idle_applies =
            !started || (voice.phase() == TurnPhase::Listening && voice.drain_deadline().is_none());
        let listening = listening_started
            .filter(|_| voice.phase() == TurnPhase::Listening)
            .map(|s| now.saturating_duration_since(s));
        if let Some(stage) = timeout_stage(idle, idle_applies, listening, timeouts)
            && !(stage == "listening" && dual.has_active_handoff())
        {
            send_json(&mut socket, error_json("session_idle", stage)).await;
            close(&mut socket).await;
            break;
        }
        // 安静 Listening 时主动排空待播报结果/过程句，交由前脑按人格、情绪标签与长度设定组织播报。
        if voice.phase() == TurnPhase::Listening
            && !dual.user_speaking_now(now)
            && dual.has_pending_announcements()
        {
            for frame in dual
                .maybe_announce_next(&mut socket, state, &mut voice, metrics, request.as_ref())
                .await
            {
                send_json(&mut socket, frame).await;
            }
        }
        // 回执超时与慢工具/TTS 收尾必须在循环开头判定：持续有帧时不一定走到超时分支。
        if voice.on_drain_timeout(now) {
            force_drain_cleanup(&mut socket, metrics, &mut subscription).await;
            dual.clear_speaking();
            listening_started = Some(Instant::now());
            for frame in dual
                .maybe_announce_next(&mut socket, state, &mut voice, metrics, request.as_ref())
                .await
            {
                send_json(&mut socket, frame).await;
            }
            continue;
        }
        if let Some(stop) = voice.on_audio_end_timeout(now) {
            send_tts_failure_once(&mut socket, metrics, &mut tts_error_sent).await;
            send_json(&mut socket, stop_audio_json(&stop)).await;
            continue;
        }
        if let Some(cue) = voice.take_due_cue(now)
            && let Some(handle) = worker.as_ref()
        {
            handle.cue_speak(cue.cue_id, 1, cue.kind, cue.text);
            continue;
        }
        // 空闲、单轮收音、停播回执、TTS 结束与慢工具 cue 取最小等待上限。
        let mut wait = if idle_applies {
            timeouts.idle.saturating_sub(idle)
        } else {
            Duration::from_secs(60)
        };
        if let Some(elapsed) = listening {
            wait = wait.min(timeouts.session.saturating_sub(elapsed));
        }
        if let Some(deadline) = voice.drain_deadline() {
            wait = wait.min(deadline.saturating_duration_since(now));
        }
        if let Some(deadline) = voice.audio_end_deadline() {
            wait = wait.min(deadline.saturating_duration_since(now));
        }
        if let Some(deadline) = voice.cue_deadline() {
            wait = wait.min(deadline.saturating_duration_since(now));
        }
        if let Some(deadline) = dual.announce_wake_deadline(now) {
            wait = wait.min(deadline.saturating_duration_since(now));
        }
        if let Some(handle) = worker.as_ref()
            && handle
                .overload_for()
                .is_some_and(|elapsed| elapsed >= BACKPRESSURE_DISCONNECT_AFTER)
        {
            let (frames, bytes) = handle.dropped_totals();
            send_json(&mut socket, backpressure_json(frames, bytes)).await;
            metrics.record_error("backpressure");
            handle.shutdown();
            close(&mut socket).await;
            break;
        }
        tokio::select! {
            message = tokio::time::timeout(wait, socket.recv()) => {
                let Ok(message) = message else {
                    let now = Instant::now();
                    if voice.on_drain_timeout(now) {
                        force_drain_cleanup(&mut socket, metrics, &mut subscription).await;
                        dual.clear_speaking();
                        listening_started = Some(Instant::now());
                        for frame in dual
                            .maybe_announce_next(
                                &mut socket,
                                state,
                                &mut voice,
                                metrics,
                                request.as_ref(),
                            )
                            .await
                        {
                            send_json(&mut socket, frame).await;
                        }
                        continue;
                    }
                    if let Some(stop) = voice.on_audio_end_timeout(now) {
                        send_tts_failure_once(&mut socket, metrics, &mut tts_error_sent).await;
                        send_json(&mut socket, stop_audio_json(&stop)).await;
                        continue;
                    }
                    if let Some(cue) = voice.take_due_cue(now)
                        && let Some(handle) = worker.as_ref()
                    {
                        handle.cue_speak(cue.cue_id, 1, cue.kind, cue.text);
                        continue;
                    }
                    let listening = listening_started
                        .filter(|_| voice.phase() == TurnPhase::Listening)
                        .map(|s| now.saturating_duration_since(s));
                    let idle_applies = !started
                        || (voice.phase() == TurnPhase::Listening && voice.drain_deadline().is_none());
                    if let Some(stage) = timeout_stage(
                        now.saturating_duration_since(last_activity),
                        idle_applies,
                        listening,
                        timeouts,
                    ) {
                        send_json(&mut socket, error_json("session_idle", stage)).await;
                        close(&mut socket).await;
                        break;
                    }
                    // 说话标记自然过期后补一次安全插话：杂音 partial 不再把排队播报永久锁死。
                    for frame in dual
                        .maybe_announce_next(&mut socket, state, &mut voice, metrics, request.as_ref())
                        .await
                    {
                        send_json(&mut socket, frame).await;
                    }
                    continue;
                };
                let Some(Ok(message)) = message else { break };
                match message {
                    Message::Text(text) => {
                        last_activity = Instant::now();
                        match classify(started, &text) {
                            Ok(Classified::Start(request_wire)) => {
                                if dual.bind_session(&request_wire.session_id).is_err() {
                                    reject(&mut socket, "protocol_sequence").await;
                                    break;
                                }
                                let Some(guard) = VoiceWorkspaceGuard::try_acquire(
                                    &state.active_voice_workspaces,
                                    &request_wire.workspace_id,
                                ) else {
                                    metrics.record_error("voice_busy");
                                    reject(&mut socket, "voice_busy").await;
                                    break;
                                };
                                _workspace_guard = Some(guard);
                                started = true;
                                listening_started = Some(Instant::now());
                                metrics.session_started();
                                _active_session_guard = Some(ActiveSessionGuard::new(Arc::clone(metrics)));
                                voice.set_read_aloud(request_wire.tts);
                                connection_session_id = new_session_id();
                                let session_id = connection_session_id.clone();
                                let worker_lang = request_wire.lang.clone();
                                let worker_tts = request_wire.tts;
                                let worker_submit = request_wire.submit;
                                session_hot_words =
                                    collect_session_hot_words(state, &request_wire.workspace_id)
                                        .await;
                                dual.set_workspace_terms(session_hot_words.clone());
                                let prewarm_channel = voice_client_channel_kind(&request_wire);
                                request = Some(request_wire);
                                spawn_front_brain_prewarm(state, metrics, prewarm_channel);
                                let Some(sender) = out_sender.take() else {
                                    reject(&mut socket, "protocol_sequence").await;
                                    break;
                                };
                                match state.spawn_voice_worker(
                                    WorkerSessionOptions {
                                        session_id: &session_id,
                                        lang: &worker_lang,
                                        hot_words: session_hot_words.clone(),
                                        tts_enabled: worker_tts,
                                        auto_endpoint: worker_submit,
                                    },
                                    sender,
                                    timeouts.warmup,
                                    Arc::clone(metrics),
                                ) {
                                    Ok(handle) => worker = Some(handle),
                                    Err((error, ready)) => {
                                        send_json(&mut socket, error).await;
                                        if !ready {
                                            close(&mut socket).await;
                                            return;
                                        }
                                    }
                                }
                            }
                            Ok(Classified::Stop(utterance_seq)) => {
                                if let Some(handle) = worker.as_ref() {
                                    handle.stop(utterance_seq);
                                }
                            }
                            Ok(Classified::Cancel(CancelReason::ClientClose)) => {
                                dual.cancel_front_and_settle(state);
                                if let CancelOutcome::StopAudio(stop) =
                                    voice.on_client_cancel(Instant::now())
                                {
                                    send_json(&mut socket, stop_audio_json(&stop)).await;
                                    if let Some(handle) = worker.as_ref() {
                                        handle.cancel(stop.reason);
                                    }
                                }
                                stop_subscription(&mut subscription);
                                if let Some(handle) = worker.as_ref() {
                                    handle.shutdown();
                                }
                                close(&mut socket).await;
                                break;
                            }
                            Ok(Classified::Cancel(CancelReason::UserCancel)) => {
                                // 打断仅作用于前脑响应与 TTS，绝不中止后台已委派 Agent Run。
                                dual.cancel_front_and_settle(state);
                                if let Some(handle) = worker.as_ref() {
                                    handle.cancel("user_cancel");
                                }
                                match voice.on_client_cancel(Instant::now()) {
                                    CancelOutcome::StopAudio(stop) => {
                                        send_json(&mut socket, stop_audio_json(&stop)).await;
                                        stop_subscription(&mut subscription);
                                    }
                                    CancelOutcome::ClearedToListening => {
                                        stop_subscription(&mut subscription);
                                        listening_started = Some(Instant::now());
                                        send_json(
                                            &mut socket,
                                            state_json(TurnPhase::Listening.as_str()),
                                        )
                                        .await;
                                        for frame in dual
                                            .maybe_announce_next(
                                                &mut socket,
                                                state,
                                                &mut voice,
                                                metrics,
                                                request.as_ref(),
                                            )
                                            .await
                                        {
                                            send_json(&mut socket, frame).await;
                                        }
                                    }
                                    CancelOutcome::Idle => {}
                                }
                            }
                            Ok(Classified::PlaybackDrained(epoch)) => {
                                if voice.on_playback_drained(epoch) == DrainedOutcome::Accepted {
                                    metrics.record_audio_flushed();
                                    dual.clear_speaking();
                                    listening_started = Some(Instant::now());
                                    send_json(&mut socket, state_json(TurnPhase::Listening.as_str()))
                                        .await;
                                    for frame in dual
                                        .maybe_announce_next(
                                            &mut socket,
                                            state,
                                            &mut voice,
                                            metrics,
                                            request.as_ref(),
                                        )
                                        .await
                                    {
                                        send_json(&mut socket, frame).await;
                                    }
                                }
                            }
                            Ok(Classified::Ignored) => {}
                            Err(()) => {
                                reject(&mut socket, "protocol_sequence").await;
                                break;
                            }
                        }
                    }
                    Message::Binary(payload) => {
                        last_activity = Instant::now();
                        if !started || payload.first() != Some(&0x01) {
                            reject(&mut socket, "protocol_sequence").await;
                            break;
                        }
                        if payload.len() > MAX_AUDIO_FRAME_BYTES {
                            reject(&mut socket, "frame_oversize").await;
                            break;
                        }
                        if let Some(handle) = worker.as_ref()
                            && handle.push_audio(payload.slice(1..)) == PushOutcome::Queued
                        {
                            continue;
                        }
                        if let Some(handle) = worker.as_ref()
                            && handle.should_report_backpressure()
                        {
                            let (frames, bytes) = handle.dropped_totals();
                            send_json(&mut socket, backpressure_json(frames, bytes)).await;
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => {
                        last_activity = Instant::now();
                    }
                }
            }
            out = out_rx.recv(), if worker.is_some() => {
                let Some(out) = out else {
                    if !worker_error_sent {
                        metrics.record_error("worker_crashed");
                        send_json(&mut socket, error_json("worker_crashed", "worker")).await;
                    }
                    close(&mut socket).await;
                    break;
                };
                last_activity = Instant::now();
                match out {
                    VoiceOut::Text(text) => {
                        if let Some(family) = error_family(&text) {
                            worker_error_sent = true;
                            if family.as_deref() == Some("tts") {
                                tts_error_sent = true;
                            }
                        }
                        dual.observe_worker_text(&text);
                        send_json(&mut socket, text).await;
                    }
                    VoiceOut::Final {
                        utterance_seq,
                        text,
                        start_ms,
                        end_ms,
                        finalize_ms,
                    } => {
                        let dual_brain_active = request.as_ref().is_some_and(|req| req.submit)
                            && DualBrainSession::is_available(state);
                        /*
                         * 先停播、再纠错。
                         *
                         * 这一段只看「当前是否在播 / 前脑是否活跃」，与纠错结果无关。此前它排在
                         * `maybe_correct_final_text` 之后，而纠错要等云端 ASR 收尾加内部重试，最长能拖到
                         * 数秒；这段时间 `tokio::select!` 停摆，用户再说一句也停不下来，表现为 TTS 卡着不停。
                         */
                        if request.as_ref().is_some_and(|req| req.submit)
                            && (voice.phase() != TurnPhase::Listening || dual.has_active_front())
                        {
                            dual.cancel_front_and_settle(state);
                            stop_subscription(&mut subscription);
                            if let Some(handle) = worker.as_ref() {
                                handle.cancel("barge");
                            }
                            if let CancelOutcome::StopAudio(stop) =
                                voice.on_client_cancel(Instant::now())
                            {
                                send_json(&mut socket, stop_audio_json(&stop)).await;
                            }
                        }
                        // 双脑对话由前脑结合 workspace_terms 直接还原意图，仅听写或 M3 直投再走前置纠错。
                        let text = if dual_brain_active {
                            text
                        } else {
                            maybe_correct_final_text(
                                state,
                                &session_hot_words,
                                dual.recent_context_for_correction(),
                                &text,
                                request.as_ref(),
                            )
                            .await
                        };
                        dual.clear_speaking();
                        send_json(
                            &mut socket,
                            final_json(utterance_seq, &text, start_ms, end_ms, finalize_ms),
                        )
                        .await;
                        if let Some(request) = request.as_ref() {
                            if !request.submit {
                                listening_started = Some(Instant::now());
                                send_json(&mut socket, state_json(TurnPhase::Listening.as_str()))
                                    .await;
                                continue;
                            }
                            let phase_events = if DualBrainSession::is_available(state) {
                                dual.start_user_turn(
                                    &mut socket,
                                    state,
                                    &mut voice,
                                    metrics,
                                    request,
                                    &text,
                                )
                                .await
                            } else if let Some(bound_sid) = dual.bound_session_id().cloned() {
                                dual.record_fallback_if_configured(state, metrics);
                                handle_final(FinalTurn {
                                    socket: &mut socket,
                                    state,
                                    voice: &mut voice,
                                    subscription: &mut subscription,
                                    turn_tx: &turn_tx,
                                    metrics,
                                    request,
                                    bound_sid: &bound_sid,
                                    connection_session_id: &connection_session_id,
                                    utterance_seq,
                                    text: &text,
                                })
                                .await
                            } else {
                                voice.rejected();
                                metrics.record_error("submit_rejected");
                                vec![submit_rejected_json("会话标识无效"), state_json(TurnPhase::Listening.as_str())]
                            };
                            listening_started = (voice.phase() == TurnPhase::Listening)
                                .then(Instant::now);
                            for event in phase_events {
                                send_json(&mut socket, event).await;
                            }
                        }
                    }
                    VoiceOut::Audio { epoch, seq, pcm } => {
                        if voice.accepts_audio(epoch) {
                            voice.record_audio_sent(epoch, pcm.len(), Instant::now());
                            encode_audio_frame_into(&mut downlink_buf, epoch, seq, &pcm);
                            let _ = socket
                                .send(Message::Binary(axum::body::Bytes::copy_from_slice(
                                    &downlink_buf,
                                )))
                                .await;
                        }
                    }
                    VoiceOut::CueAudio { cue_id, seq, pcm } => {
                        if voice.accepts_audio(cue_id) {
                            if seq == 1 {
                                metrics.record_cue_emitted();
                            }
                            encode_audio_frame_into(
                                &mut downlink_buf,
                                cue_id,
                                seq | 0x8000_0000,
                                &pcm,
                            );
                            let _ = socket
                                .send(Message::Binary(axum::body::Bytes::copy_from_slice(
                                    &downlink_buf,
                                )))
                                .await;
                        }
                    }
                    VoiceOut::AudioEnd { epoch } => {
                        let missing_audio =
                            voice.accepts_audio(epoch) && !voice.has_audio_sent(epoch);
                        if let Some(stop) = voice.on_audio_end(Instant::now(), epoch) {
                            if missing_audio {
                                send_tts_failure_once(&mut socket, metrics, &mut tts_error_sent)
                                    .await;
                            }
                            send_json(&mut socket, stop_audio_json(&stop)).await;
                        }
                    }
                }
            }
            Some(front_event) = dual.front_rx.recv() => {
                last_activity = Instant::now();
                let phase_before = voice.phase();
                let events = dual
                    .handle_front_event(
                        front_event,
                        state,
                        &mut voice,
                        worker.as_ref(),
                        metrics,
                        request.as_ref(),
                        &connection_session_id,
                    )
                    .await;
                for event in events {
                    send_json(&mut socket, event).await;
                }
                if phase_before != TurnPhase::Speaking && voice.phase() == TurnPhase::Speaking {
                    send_json(&mut socket, state_json(TurnPhase::Speaking.as_str())).await;
                }
                if voice.phase() == TurnPhase::Listening {
                    for frame in dual
                        .maybe_announce_next(&mut socket, state, &mut voice, metrics, request.as_ref())
                        .await
                    {
                        send_json(&mut socket, frame).await;
                    }
                }
            }
            Some(handoff_event) = dual.handoff_rx.recv() => {
                last_activity = Instant::now();
                dual.handle_handoff_event(handoff_event, Instant::now(), metrics);
                for frame in dual
                    .maybe_announce_next(
                        &mut socket,
                        state,
                        &mut voice,
                        metrics,
                        request.as_ref(),
                    )
                    .await
                {
                    send_json(&mut socket, frame).await;
                }
            }
            Some(signal) = turn_rx.recv() => {
                last_activity = Instant::now();
                let phase_before = voice.phase();
                let events = handle_turn_signal(
                    &signal,
                    &mut voice,
                    &mut subscription,
                    worker.as_ref(),
                );
                for event in events {
                    send_json(&mut socket, event).await;
                }
                if phase_before != TurnPhase::Speaking && voice.phase() == TurnPhase::Speaking {
                    send_json(&mut socket, state_json(TurnPhase::Speaking.as_str())).await;
                }
                // 回合在无朗读（关闭朗读或空回复）时直接回到聆听，这里是唯一的空闲返回点，必须补一次插话。
                if voice.phase() == TurnPhase::Listening {
                    for frame in dual
                        .maybe_announce_next(&mut socket, state, &mut voice, metrics, request.as_ref())
                        .await
                    {
                        send_json(&mut socket, frame).await;
                    }
                }
            }
            else => break,
        }
    }
    stop_subscription(&mut subscription);
    if let Some(handle) = worker {
        handle.shutdown();
    }
}

#[cfg(test)]
#[path = "gateway_voice_tests.rs"]
mod tests;
