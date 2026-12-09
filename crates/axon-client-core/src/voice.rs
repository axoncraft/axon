//! 实时双向语音会话状态机：麦克风上行与朗读音频下行。
//!
//! 不绑定特定 UI 宿主框架（通过 [`VoiceEventSink`] 下发事件，通过自有 `tokio` 运行时
//! 驱动连接），因此桌面端与移动端共用同一份建连、帧协议、超时与代次清理逻辑。

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[cfg(test)]
use crate::voice_wire::decode_downlink_audio;
use crate::voice_wire::{
    StartFrameParams, audio_frame, cancel_frame, closed_frame, decode_downlink_audio_into,
    is_listening_state_frame, now_nanos, playback_drained_frame, start_frame, stop_frame,
    update_utterance,
};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::protocol::Message;

use crate::gateway;
use crate::identity;
use crate::voice_transport::{VoiceSender, connect};

/// 前端监听的语音事件名。
pub const VOICE_EVENT: &str = "axon://voice";
/// 等待服务端进入 `listening` 就绪态的超时。
const READY_TIMEOUT: Duration = Duration::from_secs(12);
/// 主动停话时留给 `client_close` 帧出港的宽限窗口，超时后再兜底中止任务。
const GRACEFUL_CLOSE_TIMEOUT: Duration = Duration::from_millis(250);
/// 往网关 WS 的有界上行音频通道容量；满时直接丢帧让出带宽，不影响控制指令。
const OUTBOUND_AUDIO_CAPACITY: usize = 32;

/// 单调递增的语音会话代次，用于隔离迟到的旧任务事件与槽位清理。
static NEXT_SESSION_GEN: AtomicU64 = AtomicU64::new(1);

/// 语音下行事件接收端（由桌面或移动宿主实现）。
pub trait VoiceEventSink: Send + Sync {
    /// 向宿主前端投递一条 JSON 语音事件帧。
    fn emit_json(&self, payload: Value);
}

/// 一路语音会话：代次、音频通道、专用控制通道、连接任务与当前句序号。
struct VoiceSession {
    generation: u64,
    audio_tx: mpsc::Sender<Message>,
    control_tx: mpsc::UnboundedSender<Message>,
    task: tokio::task::JoinHandle<()>,
    utterance_seq: Arc<AtomicU32>,
}

/// 语音状态机自有的异步运行时。
fn voice_runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    let result = RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_io()
            .enable_time()
            .build()
            .map_err(|error| format!("建立语音运行时失败：{error}"))
    });
    match result {
        Ok(runtime) => Ok(runtime),
        Err(message) => Err(message.clone()),
    }
}

/// 进程内唯一的语音会话槽；同一时刻只允许一路语音。
fn session_slot() -> &'static Mutex<Option<VoiceSession>> {
    static SLOT: OnceLock<Mutex<Option<VoiceSession>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn is_current_session(generation: u64) -> bool {
    session_slot().lock().ok().is_some_and(|slot| {
        slot.as_ref()
            .is_some_and(|session| session.generation == generation)
    })
}

fn clear_session_if_current(generation: u64) {
    let stale = session_slot().lock().ok().and_then(|mut slot| {
        if slot
            .as_ref()
            .is_some_and(|session| session.generation == generation)
        {
            slot.take()
        } else {
            None
        }
    });
    drop(stale);
}

/// 发送 `client_close` 后关闭发送端，让连接任务刷完收尾帧并自然退出，超时再兜底中止。
fn retire_session(session: VoiceSession) {
    let _ = session
        .control_tx
        .send(Message::Text(cancel_frame("client_close").into()));
    drop(session.audio_tx);
    drop(session.control_tx);
    let task = session.task;
    if let Ok(runtime) = voice_runtime() {
        runtime.spawn(async move {
            tokio::time::sleep(GRACEFUL_CLOSE_TIMEOUT).await;
            task.abort();
        });
    } else {
        task.abort();
    }
}

/// 窗口隐藏或应用退出时主动收线，释放麦克风与后端工作区租约。
pub fn stop_active_session() {
    stop_current_session();
}

fn abort_session_if_current(generation: u64) {
    let stale = session_slot().lock().ok().and_then(|mut slot| {
        if slot
            .as_ref()
            .is_some_and(|session| session.generation == generation)
        {
            slot.take()
        } else {
            None
        }
    });
    if let Some(session) = stale {
        retire_session(session);
    }
}

/// 发起语音会话的入参。
#[derive(Debug, Clone)]
pub struct VoiceStartParams {
    /// 目标工作区标识。
    pub workspace_id: String,
    /// 回复目的地。
    pub reply_destination: String,
    /// 会话标识。
    pub session_id: String,
    /// 是否启用 TTS 合成。
    pub tts: Option<bool>,
    /// 是否提交为主会话回合。
    pub submit: Option<bool>,
    /// 显式选定模型。
    pub model: Option<String>,
    /// 显式选定思考强度。
    pub reasoning_effort: Option<String>,
    /// 本轮附带的客户端地理位置采样（可选）。
    pub client_location: Option<crate::location::ClientLocationSubmission>,
}

/// 开始一轮语音会话：建连、发送 `start` 并等首个 `ready`。
///
/// # Errors
///
/// 缺少工作区、回复目的地或会话标识、网关不可达、鉴权失败或就绪超时。
pub async fn voice_start(
    sink: Arc<dyn VoiceEventSink>,
    params: VoiceStartParams,
) -> Result<(), String> {
    let workspace_id = params.workspace_id.trim();
    let reply_destination = params.reply_destination.trim();
    let session_id = params.session_id.trim();
    if workspace_id.is_empty() {
        return Err("当前会话缺少工作区，无法开始语音输入".to_owned());
    }
    if reply_destination.is_empty() {
        return Err("当前会话缺少回复目的地，无法开始语音输入".to_owned());
    }
    if session_id.is_empty() {
        return Err("当前会话缺少会话标识，无法开始语音输入".to_owned());
    }
    stop_current_session();
    let url = gateway::voice_websocket_url()?;
    let client_prefix = identity::client_identity().client_name;
    let client_session_id = format!("{client_prefix}-{}", now_nanos());
    let start = start_frame(StartFrameParams {
        workspace_id,
        reply_destination,
        session_id,
        client_session_id: &client_session_id,
        tts: params.tts.unwrap_or(false),
        submit: params.submit.unwrap_or(false),
        model: params.model.as_deref(),
        reasoning_effort: params.reasoning_effort.as_deref(),
        client_location: params.client_location.as_ref(),
    });
    let runtime = voice_runtime()?;
    let generation = NEXT_SESSION_GEN.fetch_add(1, Ordering::Relaxed);
    let (audio_tx, audio_rx) = mpsc::channel(OUTBOUND_AUDIO_CAPACITY);
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let (ready_tx, ready_rx) = oneshot::channel::<Result<(), String>>();
    let utterance_seq = Arc::new(AtomicU32::new(1));
    {
        let mut slot = session_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let task = runtime.spawn(run_session(VoiceSessionTask {
            sink,
            url,
            start,
            audio_rx,
            control_rx,
            ready: ready_tx,
            utterance_seq: Arc::clone(&utterance_seq),
            generation,
        }));
        *slot = Some(VoiceSession {
            generation,
            audio_tx,
            control_tx,
            task,
            utterance_seq,
        });
    }
    match tokio::time::timeout(READY_TIMEOUT, ready_rx).await {
        Ok(Ok(Ok(()))) => {
            if is_current_session(generation) {
                Ok(())
            } else {
                Err("语音会话已取消".to_owned())
            }
        }
        Ok(Ok(Err(message))) => {
            abort_session_if_current(generation);
            Err(message)
        }
        Ok(Err(_)) => {
            abort_session_if_current(generation);
            Err("语音会话在就绪前结束".to_owned())
        }
        Err(_) => {
            abort_session_if_current(generation);
            Err("语音会话就绪超时".to_owned())
        }
    }
}

/// 把 JSON 形式的语音上行载荷还原为 PCM 字节。
///
/// Android WebView 不支持 Tauri 的自定义协议 IPC（读不到请求体），二进制 payload
/// 会被序列化成数字数组或字节容器对象，因此这里兼容这两种形状。
///
/// # Errors
///
/// 载荷不是字节序列、元素越界或帧为空。
pub fn voice_audio_bytes_from_json(value: &Value) -> Result<Vec<u8>, String> {
    let items = match value {
        Value::Array(items) => items.as_slice(),
        Value::Object(map) => match map.get("pcm").or_else(|| map.get("bytes")) {
            Some(Value::Array(items)) => items.as_slice(),
            _ => return Err("语音上行只接受二进制帧或字节数组".to_owned()),
        },
        _ => return Err("语音上行只接受二进制帧或字节数组".to_owned()),
    };
    if items.is_empty() {
        return Err("语音上行收到空帧".to_owned());
    }
    let mut bytes = Vec::with_capacity(items.len());
    for item in items {
        let Some(number) = item.as_u64() else {
            return Err("语音上行帧含非法字节值".to_owned());
        };
        if number > u8::MAX as u64 {
            return Err("语音上行帧含非法字节值".to_owned());
        }
        bytes.push(number as u8);
    }
    Ok(bytes)
}

/// 推入一帧 PCM 音频数据。
///
/// # Errors
///
/// 帧为空或当前没有活跃语音会话。
pub fn voice_audio(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("语音上行收到空帧".to_owned());
    }
    forward_audio(Message::Binary(audio_frame(bytes).into()))
}

/// 结束当前句：会话保持，服务端回 `final` 后前端把定稿写入正文。
///
/// # Errors
///
/// 语音连接已断开。
pub fn voice_stop() -> Result<(), String> {
    let sequence = session_slot().lock().ok().and_then(|slot| {
        slot.as_ref()
            .map(|session| session.utterance_seq.load(Ordering::Relaxed))
    });
    let Some(sequence) = sequence else {
        return Ok(());
    };
    forward_control(Message::Text(stop_frame(sequence).into()))
}

/// 取消当前轮或主动收线（`reason` 只允许 `"user_cancel"` 或 `"client_close"`）。
///
/// # Errors
///
/// 原因取值非法。
pub fn voice_cancel(reason: Option<String>) -> Result<(), String> {
    let normalized = match reason.as_deref().map(str::trim) {
        None | Some("") | Some("user_cancel") => "user_cancel",
        Some("client_close") => "client_close",
        Some(other) => return Err(format!("不支持的取消原因：{other}")),
    };
    if normalized == "client_close" {
        stop_current_session();
        return Ok(());
    }
    let _ = forward_control(Message::Text(cancel_frame(normalized).into()));
    Ok(())
}

/// 上报该轮下行音频已播放完毕或已清空队列（与服务端 `stopAudio` 闭环）。
///
/// # Errors
///
/// 当前实现不会返回错误；保留 `Result` 以对齐调用契约。
pub fn voice_playback_drained(epoch: u32) -> Result<(), String> {
    if epoch == 0 {
        return Ok(());
    }
    let _ = forward_control(Message::Text(playback_drained_frame(epoch).into()));
    Ok(())
}

/// 结束上一路会话；没有会话时是幂等的。
fn stop_current_session() {
    let previous = session_slot()
        .lock()
        .map(|mut slot| slot.take())
        .unwrap_or(None);
    if let Some(session) = previous {
        retire_session(session);
    }
}

/// 把一帧上行音频交给连接任务；通道满时直接丢弃该帧，永不挤占控制通道。
fn forward_audio(message: Message) -> Result<(), String> {
    let slot = session_slot()
        .lock()
        .map_err(|_| "语音会话状态不可用".to_owned())?;
    let Some(session) = slot.as_ref() else {
        return Err("语音会话尚未开始".to_owned());
    };
    match session.audio_tx.try_send(message) {
        Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => Ok(()),
        Err(mpsc::error::TrySendError::Closed(_)) => Err("语音连接已断开".to_owned()),
    }
}

/// 把一条控制消息交给连接任务（独占专用控制通道，不受音频背压阻塞）。
fn forward_control(message: Message) -> Result<(), String> {
    let slot = session_slot()
        .lock()
        .map_err(|_| "语音会话状态不可用".to_owned())?;
    let Some(session) = slot.as_ref() else {
        return Err("语音会话尚未开始".to_owned());
    };
    session
        .control_tx
        .send(message)
        .map_err(|_| "语音连接已断开".to_owned())
}

/// 语音会话任务的启动部件：连接参数、双向通道与就绪信号在 spawn 时一次性移交。
struct VoiceSessionTask {
    sink: Arc<dyn VoiceEventSink>,
    url: String,
    start: String,
    audio_rx: mpsc::Receiver<Message>,
    control_rx: mpsc::UnboundedReceiver<Message>,
    ready: oneshot::Sender<Result<(), String>>,
    utterance_seq: Arc<AtomicU32>,
    generation: u64,
}

/// 连接、发送首帧并持续转发事件，直到连接结束。
async fn run_session(task: VoiceSessionTask) {
    let VoiceSessionTask {
        sink: event_sink,
        url,
        start,
        audio_rx,
        mut control_rx,
        ready,
        utterance_seq,
        generation,
    } = task;
    struct SessionSlotGuard(u64);
    impl Drop for SessionSlotGuard {
        fn drop(&mut self) {
            clear_session_if_current(self.0);
        }
    }

    let _slot_guard = SessionSlotGuard(generation);
    let mut ready = Some(ready);
    let (mut sender, mut receiver) = match connect(&url).await {
        Ok(pair) => pair,
        Err(message) => {
            fail_ready(&mut ready, message);
            return;
        }
    };
    if let Err(error) = sender.send(Message::Text(start.into())).await {
        fail_ready(&mut ready, format!("发送语音会话首帧失败：{error}"));
        return;
    }
    let mut b64_buf = String::with_capacity(9_000);
    let mut audio_rx = Some(audio_rx);
    loop {
        tokio::select! {
            biased;
            message = control_rx.recv() => {
                let Some(message) = message else {
                    if ready.is_some() {
                        fail_ready(&mut ready, "语音控制通道已关闭".to_owned());
                    }
                    break;
                };
                if !send_outbound_or_close(&mut sender, message, event_sink.as_ref(), generation, &mut ready).await {
                    break;
                }
            }
            message = async {
                match audio_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some(message) = message else {
                    audio_rx = None;
                    continue;
                };
                if !send_outbound_or_close(&mut sender, message, event_sink.as_ref(), generation, &mut ready).await {
                    break;
                }
            }
            incoming = receiver.recv() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                            continue;
                        };
                        let kind = value
                            .get("type")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        if kind == "ready" {
                            emit_if_current(event_sink.as_ref(), generation, value);
                            continue;
                        }
                        if kind == "error" && ready.is_some() {
                            let message = value
                                .get("message")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("语音会话启动失败")
                                .to_owned();
                            fail_ready(&mut ready, message);
                            break;
                        }
                        if is_listening_state_frame(&value)
                            && let Some(sender) = ready.take()
                        {
                            let _ = sender.send(Ok(()));
                        }
                        if kind == "final"
                            && let Some(seq) = value
                                .get("utteranceSeq")
                                .and_then(serde_json::Value::as_u64)
                        {
                            update_utterance(&utterance_seq, seq);
                        }
                        if kind == "closed" {
                            if ready.is_some() {
                                let message = value
                                    .get("message")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("语音服务在就绪前关闭了连接")
                                    .to_owned();
                                fail_ready(&mut ready, message);
                            } else {
                                emit_if_current(event_sink.as_ref(), generation, value);
                            }
                            break;
                        }
                        if matches!(
                            kind,
                            "state" | "partial" | "final" | "turn" | "stopAudio" | "error"
                        ) {
                            emit_if_current(event_sink.as_ref(), generation, value);
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        if let Some(frame) = decode_downlink_audio_into(&bytes, &mut b64_buf)
                            && let Ok(payload) = serde_json::to_value(frame)
                        {
                            emit_if_current(event_sink.as_ref(), generation, payload);
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = sender.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Pong(_) | Message::Frame(_))) => {}
                    Some(Ok(Message::Close(_))) | None => {
                        if ready.is_some() {
                            fail_ready(&mut ready, "语音服务在就绪前关闭了连接".to_owned());
                        } else {
                            emit_if_current(event_sink.as_ref(), generation, closed_frame("语音服务已关闭连接"));
                        }
                        break;
                    }
                    Some(Err(error)) => {
                        if ready.is_some() {
                            fail_ready(&mut ready, format!("语音连接中断：{error}"));
                        } else {
                            emit_if_current(
                                event_sink.as_ref(),
                                generation,
                                closed_frame(&format!("语音连接中断：{error}")),
                            );
                        }
                        break;
                    }
                }
            }
        }
    }
    sender.close().await;
}

/// 发送一帧上行消息；断连时清理就绪等待并向当前代次界面投递 `closed` 事件。
async fn send_outbound_or_close(
    sender: &mut VoiceSender,
    message: Message,
    event_sink: &dyn VoiceEventSink,
    generation: u64,
    ready: &mut Option<oneshot::Sender<Result<(), String>>>,
) -> bool {
    if sender.send(message).await.is_ok() {
        return true;
    }
    if ready.is_some() {
        fail_ready(ready, "语音连接已断开".to_owned());
    } else {
        emit_if_current(event_sink, generation, closed_frame("语音连接已断开"));
    }
    false
}

/// 仅当该代次仍为当前活跃会话时，把一帧事件下发给宿主。
fn emit_if_current(event_sink: &dyn VoiceEventSink, generation: u64, payload: Value) {
    if is_current_session(generation) {
        event_sink.emit_json(payload);
    }
}

/// 就绪前的失败交给等待方；已经就绪后不再重复通知。
fn fail_ready(ready: &mut Option<oneshot::Sender<Result<(), String>>>, message: String) {
    if let Some(sender) = ready.take() {
        let _ = sender.send(Err(message));
    }
}

#[cfg(test)]
#[path = "voice_tests.rs"]
mod tests;
