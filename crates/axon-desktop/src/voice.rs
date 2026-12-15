//! 桌面端语音会话：基于 `axon-client-core::voice` 的 Tauri IPC 壳。
//!
//! 桌面端同时存在主窗口（`main`）与独立灵动岛（`companion-island`）两个 WebView，
//! 本模块维护带单调代次的窗口归属（`VOICE_OWNER`）：
//! - 下行语音事件只经 `emit_to` 投递给当前归属窗口，避免双窗重复播放与跨窗 IPC 音频洪峰；
//! - 每次建连分配单调递增的代次（`generation`），旧会话迟到的 `closed` 帧一律丢弃，
//!   杜绝同窗快速重连或唤醒校验切换通话时旧收尾帧误杀新会话或清空归属；
//! - 新窗口接管语音时向旧归属窗口补发 `closed` 帧，确保旧窗口界面干净落回待机；
//! - 非归属窗口的延迟清理/卸载调用不会误杀另一窗口正在进行的语音通话；
//! - 归属变化同步通知灵动岛，便于主窗通话期自动暂停唤醒词监听。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use axon_client_core::voice::{self, VoiceEventSink, VoiceStartParams};
use serde_json::{Value, json};
use tauri::{Emitter, Manager};

/// 前端监听的语音事件名。
pub use axon_client_core::voice::VOICE_EVENT;

/// 语音会话归属窗口变化事件（定向推给独立灵动岛协调唤醒监听）。
pub const VOICE_OWNER_EVENT: &str = "axon://voice-owner-changed";

/// 语音归属记录：同时绑定窗口标签与会话代次，防止同窗重连时旧代次误清归属。
#[derive(Debug, Clone, PartialEq, Eq)]
struct VoiceOwner {
    label: String,
    generation: u64,
}

/// 单调递增会话代次。
static VOICE_GENERATION: AtomicU64 = AtomicU64::new(0);
/// 当前持有语音会话的窗口与代次（`main` / `companion-island`）。
static VOICE_OWNER: OnceLock<Mutex<Option<VoiceOwner>>> = OnceLock::new();
/// 应用句柄缓存，供无窗口上下文的收线路径通知旧归属窗口。
static VOICE_APP: OnceLock<tauri::AppHandle> = OnceLock::new();

fn owner_slot() -> &'static Mutex<Option<VoiceOwner>> {
    VOICE_OWNER.get_or_init(|| Mutex::new(None))
}

/// 读取当前持有活跃语音会话的窗口标签。
#[must_use]
pub fn current_owner() -> Option<String> {
    owner_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map(|entry| entry.label.clone())
}

fn is_owner(label: &str) -> bool {
    owner_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|entry| entry.label == label)
}

fn is_active_generation(generation: u64) -> bool {
    owner_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|entry| entry.generation == generation)
}

fn notify_owner_changed(app: &tauri::AppHandle, owner: Option<&str>) {
    if app
        .get_webview_window(crate::companion_island::ISLAND_WINDOW_LABEL)
        .is_none()
    {
        return;
    }
    let payload = owner.map_or(Value::Null, |label| Value::String(label.to_owned()));
    let _ = app.emit_to(
        crate::companion_island::ISLAND_WINDOW_LABEL,
        VOICE_OWNER_EVENT,
        payload,
    );
}

fn claim_owner_inner(next_owner: &str) -> (u64, Option<String>) {
    let generation = VOICE_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let previous = {
        let mut guard = owner_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .replace(VoiceOwner {
                label: next_owner.to_owned(),
                generation,
            })
            .map(|entry| entry.label)
    };
    (generation, previous)
}

fn claim_owner(app: &tauri::AppHandle, next_owner: &str) -> u64 {
    let (generation, previous) = claim_owner_inner(next_owner);
    if let Some(prev) = previous
        && prev != next_owner
    {
        let _ = app.emit_to(
            &prev,
            VOICE_EVENT,
            json!({ "type": "closed", "reason": "replaced" }),
        );
    }
    notify_owner_changed(app, Some(next_owner));
    generation
}

fn release_owner_if_generation(app: Option<&tauri::AppHandle>, generation: u64) -> bool {
    let cleared = {
        let mut guard = owner_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard
            .as_ref()
            .is_some_and(|entry| entry.generation == generation)
        {
            *guard = None;
            true
        } else {
            false
        }
    };
    if cleared && let Some(handle) = app.or_else(|| VOICE_APP.get()) {
        notify_owner_changed(handle, None);
    }
    cleared
}

fn release_owner_if_label(app: Option<&tauri::AppHandle>, label: &str) -> bool {
    let cleared = {
        let mut guard = owner_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref().is_some_and(|entry| entry.label == label) {
            *guard = None;
            true
        } else {
            false
        }
    };
    if cleared && let Some(handle) = app.or_else(|| VOICE_APP.get()) {
        notify_owner_changed(handle, None);
    }
    cleared
}

/// Tauri 事件接收端实现：把语音协议事件定向推送给持有本代次会话的前端窗口。
struct TauriVoiceSink {
    app: tauri::AppHandle,
    target_window: String,
    generation: u64,
}

impl VoiceEventSink for TauriVoiceSink {
    fn emit_json(&self, payload: Value) {
        // 旧代次会话被新会话顶替后，任何迟到事件（尤其 `closed`）一律静默丢弃。
        if !is_active_generation(self.generation) {
            return;
        }
        let closed = payload.get("type").and_then(Value::as_str) == Some("closed");
        let _ = self.app.emit_to(&self.target_window, VOICE_EVENT, payload);
        if closed {
            let _ = release_owner_if_generation(Some(&self.app), self.generation);
        }
    }
}

/// 窗口隐藏或应用退出时主动收线，释放麦克风与后端工作区租约。
pub fn stop_active_session() {
    let previous = owner_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .map(|entry| entry.label);
    voice::stop_active_session();
    if let Some(app) = VOICE_APP.get() {
        if let Some(prev) = previous {
            let _ = app.emit_to(
                &prev,
                VOICE_EVENT,
                json!({ "type": "closed", "reason": "client_close" }),
            );
        }
        notify_owner_changed(app, None);
    }
}

/// 仅当活跃语音会话属于指定窗口时收线（避免关闭某一窗口时误杀另一窗口通话）。
pub fn stop_session_for_owner(owner: &str) {
    if !is_owner(owner) {
        return;
    }
    stop_active_session();
}

/// Tauri IPC 命令：查询当前持有语音会话的窗口标签（空值表示空闲）。
#[tauri::command]
pub fn voice_active_owner() -> Option<String> {
    current_owner()
}

/// 开始一轮语音会话：建连、发送 `start` 并等首个 `ready`。
///
/// # Errors
///
/// 缺少工作区、回复目的地或会话标识、网关不可达、鉴权失败或就绪超时。
#[tauri::command]
pub async fn voice_start(
    window: tauri::WebviewWindow,
    workspace_id: String,
    reply_destination: String,
    session_id: String,
    tts: Option<bool>,
    submit: Option<bool>,
    model: Option<String>,
    reasoning_effort: Option<String>,
) -> Result<(), String> {
    let app = window.app_handle().clone();
    let _ = VOICE_APP.set(app.clone());
    let caller = window.label().to_owned();
    let generation = claim_owner(&app, &caller);
    let client_location =
        tauri::async_runtime::spawn_blocking(crate::location::capture_for_message_send)
            .await
            .ok()
            .flatten();
    if !is_active_generation(generation) {
        return Err("语音会话已被新请求接管".to_owned());
    }
    let sink: Arc<dyn VoiceEventSink> = Arc::new(TauriVoiceSink {
        app: app.clone(),
        target_window: caller.clone(),
        generation,
    });
    let result = voice::voice_start(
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
    .await;
    if result.is_err() {
        let _ = release_owner_if_generation(Some(&app), generation);
    }
    result
}

/// 推入一帧 PCM：原始字节来自 Tauri 的 raw body，核心库补协议帧头。
///
/// # Errors
///
/// 请求不是二进制、帧为空或当前没有语音会话。
#[tauri::command]
pub async fn voice_audio(
    window: tauri::WebviewWindow,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    if !is_owner(window.label()) {
        return Ok(());
    }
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
pub fn voice_stop(window: tauri::WebviewWindow) -> Result<(), String> {
    if !is_owner(window.label()) {
        return Ok(());
    }
    voice::voice_stop()
}

/// 取消当前轮或主动收线（`reason` 只允许 `"user_cancel"` 或 `"client_close"`）。
///
/// # Errors
///
/// 原因取值非法。
#[tauri::command]
pub fn voice_cancel(window: tauri::WebviewWindow, reason: Option<String>) -> Result<(), String> {
    let caller = window.label();
    if !is_owner(caller) {
        return Ok(());
    }
    let closing = reason.as_deref().map(str::trim) == Some("client_close");
    let result = voice::voice_cancel(reason);
    if closing && result.is_ok() {
        let _ = release_owner_if_label(Some(window.app_handle()), caller);
    }
    result
}

/// 上报该轮下行音频已播放完毕或已清空队列（与服务端 `stopAudio` 闭环）。
///
/// # Errors
///
/// 会话已关闭时静默忽略并返回成功，避免收尾竞态报错。
#[tauri::command]
pub fn voice_playback_drained(window: tauri::WebviewWindow, epoch: u32) -> Result<(), String> {
    if !is_owner(window.label()) {
        return Ok(());
    }
    voice::voice_playback_drained(epoch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_generation_cannot_release_newer_same_window_session() {
        let (gen1, _) = claim_owner_inner("companion-island");
        assert!(is_active_generation(gen1));
        assert_eq!(current_owner().as_deref(), Some("companion-island"));

        let (gen2, prev) = claim_owner_inner("companion-island");
        assert_eq!(prev.as_deref(), Some("companion-island"));
        assert!(!is_active_generation(gen1), "旧代次必须立即失效");
        assert!(is_active_generation(gen2), "新代次必须生效");

        assert!(
            !release_owner_if_generation(None, gen1),
            "旧代次迟到的 closed 不得释放同窗口新会话的归属"
        );
        assert_eq!(current_owner().as_deref(), Some("companion-island"));

        assert!(release_owner_if_generation(None, gen2));
        assert_eq!(current_owner(), None);
    }
}
