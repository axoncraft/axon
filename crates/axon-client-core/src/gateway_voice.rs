//! 语音合成与会话连接的网关调用。
//!
//! 与 [`crate::gateway`] 的读写请求分开：朗读合成带独立超时，失败分类也各自成域
//! （409 与 503 是「提供方没就绪」，不是「请求错了」）。音色直接由 `[voice.models[].voice]`
//! 指定官方音色标识，不再经由预设或试听路由。

use std::time::Duration;

use crate::connection::endpoint;
use crate::gateway::{
    agent_with_timeout, api_token, endpoint, gateway_status_message, get_json,
    transport_failure_message,
};

/// 朗读合成的总超时。
const VOICE_TTS_TIMEOUT: Duration = Duration::from_secs(60);
/// 实时语音 WebSocket 路径；直连与穿透两条链路共用同一事实。
pub(crate) const VOICE_WS_PATH: &str = "/api/v1/voice";

/// 语音合成失败分类：409 / 503 归为运行时不可用，其余归为请求失败。
#[derive(Debug)]
pub enum VoiceTtsError {
    /// 语音提供方未就绪。
    Unavailable(String),
    /// 其它失败。
    Failed(String),
}

impl std::fmt::Display for VoiceTtsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(reason) | Self::Failed(reason) => f.write_str(reason),
        }
    }
}

/// 调用网关按当前生效的 TTS 模型及官方音色合成一段朗读音频，返回 WAV 字节。
///
/// # Errors
///
/// 网关不可达、鉴权失败、语音提供方未就绪或合成失败。
pub fn post_voice_tts(text: &str) -> Result<Vec<u8>, VoiceTtsError> {
    let url = endpoint("/voice/tts").map_err(VoiceTtsError::Failed)?;
    let mut request = agent_with_timeout(VOICE_TTS_TIMEOUT)
        .post(&url)
        .header("accept", "audio/wav")
        .header("content-type", "application/json");
    if let Some(token) = api_token() {
        request = request.header("authorization", &format!("Bearer {token}"));
    }
    let payload = serde_json::json!({ "text": text });
    let response = match request.send(payload.to_string()) {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(status)) => {
            return Err(classify_voice_status(status, String::new()));
        }
        Err(ureq::Error::Timeout(_)) => {
            return Err(VoiceTtsError::Failed(
                "朗读合成超时：这段文字较长，稍后重试或缩短内容".to_owned(),
            ));
        }
        Err(error) => return Err(VoiceTtsError::Failed(transport_failure_message(&error))),
    };
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let body = response.into_body().read_to_string().unwrap_or_default();
        return Err(classify_voice_status(status, body));
    }
    let mut body = response.into_body();
    body.read_to_vec()
        .map_err(|error| VoiceTtsError::Failed(format!("读取音频失败：{error}")))
}

fn classify_voice_status(status: u16, body: String) -> VoiceTtsError {
    let reason = gateway_status_message(status, &body);
    if status == 409 || status == 503 {
        VoiceTtsError::Unavailable(reason)
    } else {
        VoiceTtsError::Failed(reason)
    }
}

/// 读取语音提供方状态：是否可用、降级原因与已配置的 TTS 模型读数。
///
/// 与 `/api/v1/voice` 建连时给出的 `ready` 共用同一判据，因此「唤醒语音之前」
/// 就能知道语音提供方是否就绪。
///
/// # Errors
///
/// 网关不可达、鉴权失败或响应不是合法 JSON。
pub fn get_voice_runtime_status() -> Result<serde_json::Value, String> {
    get_json("/voice/status")
}

/// 语音 WebSocket 地址：与工作台 HTTP 面同端口，凭据走握手头 `Authorization: Bearer`。
///
/// 浏览器 WebSocket 不能携带握手头，因此语音上行由宿主建立连接；
/// 地址解析集中在这里，命令里不另拼一份。
pub fn voice_websocket_url() -> Result<String, String> {
    let http_base = endpoint::http_base();
    let ws_base = if let Some(rest) = http_base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = http_base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        endpoint::websocket_base()
    };
    let url = url::Url::parse(&format!("{ws_base}{VOICE_WS_PATH}"))
        .map_err(|error| format!("构造语音连接地址失败：{error}"))?;
    Ok(url.to_string())
}
