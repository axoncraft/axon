//! 桌面端语音会话：基于 `axon-client-core::voice` 的 Tauri IPC 壳。

use std::sync::Arc;

use axon_client_core::voice::{self, VoiceEventSink, VoiceStartParams};
use serde_json::Value;
use tauri::Emitter;

/// 前端监听的语音事件名。
pub use axon_client_core::voice::VOICE_EVENT;

/// Tauri 事件接收端实现：把语音协议事件直接推送给桌面前端窗口。
struct TauriVoiceSink {
    app: tauri::AppHandle,
}

impl VoiceEventSink for TauriVoiceSink {
    fn emit_json(&self, payload: Value) {
        let _ = self.app.emit(VOICE_EVENT, payload);
    }
}

/// 窗口隐藏或应用退出时主动收线，释放麦克风与后端工作区租约。
pub fn stop_active_session() {
    voice::stop_active_session();
}

/// 开始一轮语音会话：建连、发送 `start` 并等首个 `ready`。
///
/// # Errors
///
/// 缺少工作区、回复目的地或会话标识、网关不可达、鉴权失败或就绪超时。
#[tauri::command]
pub async fn voice_start(
    app: tauri::AppHandle,
    workspace_id: String,
    reply_destination: String,
    session_id: String,
    tts: Option<bool>,
    submit: Option<bool>,
    model: Option<String>,
    reasoning_effort: Option<String>,
) -> Result<(), String> {
    let client_location =
        tauri::async_runtime::spawn_blocking(crate::location::capture_for_message_send)
            .await
            .ok()
            .flatten();
    let sink: Arc<dyn VoiceEventSink> = Arc::new(TauriVoiceSink { app });
    voice::voice_start(
        sink,
        VoiceStartParams {
            workspace_id,
            reply_destination,
            session_id,
            tts,
            submit,
            model,
            reasoning_effort,
            client_location,
        },
    )
    .await
}

/// 推入一帧 PCM：原始字节来自 Tauri 的 raw body，核心库补协议帧头。
///
/// # Errors
///
/// 请求不是二进制、帧为空或当前没有语音会话。
#[tauri::command]
pub async fn voice_audio(request: tauri::ipc::Request<'_>) -> Result<(), String> {
    match request.body() {
        tauri::ipc::InvokeBody::Raw(bytes) => voice::voice_audio(bytes),
        // 自定义协议不可用时 Tauri 会回落到 postMessage IPC，二进制同样被 JSON 化。
        tauri::ipc::InvokeBody::Json(value) => {
            let bytes = voice::voice_audio_bytes_from_json(value)?;
            voice::voice_audio(&bytes)
        }
    }
}

/// 结束当前句：会话保持，服务端回 `final` 后前端把定稿写入正文。
///
/// # Errors
///
/// 语音连接已断开。
#[tauri::command]
pub fn voice_stop() -> Result<(), String> {
    voice::voice_stop()
}

/// 取消当前轮或主动收线（`reason` 只允许 `"user_cancel"` 或 `"client_close"`）。
///
/// # Errors
///
/// 原因取值非法。
#[tauri::command]
pub fn voice_cancel(reason: Option<String>) -> Result<(), String> {
    voice::voice_cancel(reason)
}

/// 上报该轮下行音频已播放完毕或已清空队列（与服务端 `stopAudio` 闭环）。
///
/// # Errors
///
/// 会话已关闭时静默忽略并返回成功，避免收尾竞态报错。
#[tauri::command]
pub fn voice_playback_drained(epoch: u32) -> Result<(), String> {
    voice::voice_playback_drained(epoch)
}
