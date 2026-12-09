//! 移动端连续语音双脑对话命令：基于 `axon-client-core::voice` 与系统麦克风权限探测。

use std::sync::Arc;

use axon_client_core::config::VoiceAudioPayload;
use axon_client_core::voice::{self, VoiceEventSink, VoiceStartParams};
use serde::Serialize;
use serde_json::Value;
use tauri::Emitter;

/// 前端监听的语音事件名。
pub use axon_client_core::voice::VOICE_EVENT;

struct TauriVoiceSink {
    app: tauri::AppHandle,
}

impl VoiceEventSink for TauriVoiceSink {
    fn emit_json(&self, payload: Value) {
        let _ = self.app.emit(VOICE_EVENT, payload);
    }
}

/// 移动端麦克风权限探测回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileMicrophoneAccessDto {
    /// 状态枚举（`"granted"` / `"unknown"`）。
    pub state: &'static str,
    /// 是否支持拉起系统应用设置页。
    pub can_open_settings: bool,
    /// 设置按钮展示文案。
    pub settings_label: &'static str,
}

#[cfg(target_os = "android")]
fn probe_android_mic_permission() -> bool {
    use jni::objects::JValue;

    crate::android_tls::with_android_bridge(|env, handles| {
        let res = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("hasMicrophonePermission"),
            jni::jni_sig!("(Landroid/content/Context;)Z"),
            &[JValue::Object(handles.app_context.as_ref())],
        )?;
        res.z()
    })
    .unwrap_or(false)
}

#[cfg(not(target_os = "android"))]
fn probe_android_mic_permission() -> bool {
    false
}

#[cfg(target_os = "android")]
fn open_android_app_settings() -> Result<(), String> {
    use jni::objects::JValue;

    let ok = crate::android_tls::with_android_bridge(|env, handles| {
        let res = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("openAppSettings"),
            jni::jni_sig!("(Landroid/content/Context;)Z"),
            &[JValue::Object(handles.app_context.as_ref())],
        )?;
        res.z()
    })?;
    if ok {
        Ok(())
    } else {
        Err("无法打开系统应用权限设置页".to_owned())
    }
}

#[cfg(not(target_os = "android"))]
fn open_android_app_settings() -> Result<(), String> {
    Err("当前平台不支持从应用内直接跳转系统权限设置页".to_owned())
}

/// 主动停止活跃语音会话并释放后台租约。
pub fn stop_active_session() {
    voice::stop_active_session();
}

/// 开始一轮移动端连续语音对话。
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
    crate::android_tls::wait_ready();
    let client_location =
        tauri::async_runtime::spawn_blocking(crate::commands::location::capture_for_message_send)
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

/// 推入一帧 16kHz PCM 语音数据。
#[tauri::command]
pub async fn voice_audio(request: tauri::ipc::Request<'_>) -> Result<(), String> {
    match request.body() {
        tauri::ipc::InvokeBody::Raw(bytes) => voice::voice_audio(bytes),
        // Android WebView 走 postMessage IPC，二进制会被 JSON 化成数字数组，
        // 这里还原后交给同一条上行通道。
        tauri::ipc::InvokeBody::Json(value) => {
            let bytes = voice::voice_audio_bytes_from_json(value)?;
            voice::voice_audio(&bytes)
        }
    }
}

/// 结束当前句发言，等待服务端回传定稿与播报。
#[tauri::command]
pub fn voice_stop() -> Result<(), String> {
    voice::voice_stop()
}

/// 取消当前轮或主动收线（`reason` 为 `"user_cancel"` 或 `"client_close"`）。
#[tauri::command]
pub fn voice_cancel(reason: Option<String>) -> Result<(), String> {
    voice::voice_cancel(reason)
}

/// 上报本轮下行语音播放排空完毕。
#[tauri::command]
pub fn voice_playback_drained(epoch: u32) -> Result<(), String> {
    voice::voice_playback_drained(epoch)
}

/// 查询远端语音与朗读配置可用性。
#[tauri::command(async)]
pub fn voice_runtime_status() -> Result<Value, String> {
    crate::android_tls::wait_ready();
    axon_client_core::config::voice_runtime_status()
}

/// 经远端网关执行单句语音合成朗读。
#[tauri::command(async)]
pub async fn voice_tts(text: String) -> Result<VoiceAudioPayload, String> {
    crate::android_tls::wait_ready();
    tauri::async_runtime::spawn_blocking(move || axon_client_core::config::synthesize(text))
        .await
        .map_err(|error| format!("朗读任务失败：{error}"))?
}

/// 探测系统麦克风授权状态。
#[tauri::command(async)]
pub fn voice_microphone_status() -> MobileMicrophoneAccessDto {
    let granted = probe_android_mic_permission();
    MobileMicrophoneAccessDto {
        state: if granted { "granted" } else { "unknown" },
        can_open_settings: cfg!(target_os = "android"),
        settings_label: "打开应用权限设置",
    }
}

/// 打开系统应用设置以开启麦克风或相机权限。
#[tauri::command(async)]
pub fn voice_open_microphone_settings() -> Result<(), String> {
    open_android_app_settings()
}
