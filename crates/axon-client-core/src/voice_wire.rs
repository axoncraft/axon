//! 桌面端语音 WebSocket 线协议帧构造与二进制音频编解码（从 `voice.rs` 拆出）。

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// 上行音频帧头：与 PROTOCOL 的 `0x01` 一致。
const AUDIO_FRAME_KIND: u8 = 0x01;
/// 下行对话音频帧头：与 PROTOCOL 的 `0x02`（`[0x02][u32be epoch][u32be seq][s16le]`）一致。
const AUDIO_OUT_FRAME_KIND: u8 = 0x02;
/// 下行音频帧的最小头部长度（1 字节类型 + 4 字节 epoch + 4 字节 seq）。
const AUDIO_OUT_HEADER_LEN: usize = 9;

/// 记录下一句序号：服务端 `final` 的序号决定下一次 `stop` 带什么。
pub(super) fn update_utterance(current: &Arc<AtomicU32>, final_seq: u64) {
    let next = u32::try_from(final_seq)
        .unwrap_or(u32::MAX)
        .saturating_add(1);
    current.store(next, Ordering::Relaxed);
}

/// `start` 首帧的输入字段：与 PROTOCOL 2.1 一一对应。
pub(super) struct StartFrameParams<'a> {
    pub workspace_id: &'a str,
    pub reply_destination: &'a str,
    pub session_id: &'a str,
    pub client_session_id: &'a str,
    pub tts: bool,
    pub submit: bool,
    pub model: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
    pub client_location: Option<&'a crate::location::ClientLocationSubmission>,
}

/// `start` 首帧：字段与 PROTOCOL 2.1 一一对应。
pub(super) fn start_frame(params: StartFrameParams<'_>) -> String {
    let StartFrameParams {
        workspace_id,
        reply_destination,
        session_id,
        client_session_id,
        tts,
        submit,
        model,
        reasoning_effort,
        client_location,
    } = params;
    let mut payload = serde_json::json!({
        "type": "start",
        "protocolVersion": 1,
        "clientSessionId": client_session_id,
        "workspaceId": workspace_id,
        "replyDestination": reply_destination,
        /*
         * 目标会话标识：语音入站与文本入口写进同一条会话。
         * 网关按它落信封，缺省即拒，因此这里不省略、也不回落到「最近一条」。
         */
        "sessionId": session_id,
        "mode": if submit { "full_duplex" } else { "push_to_talk" },
        "lang": "zh",
        "tts": tts,
        /*
         * 定稿的去向由调用方声明：连续语音对话传 true（由网关提交成一轮并双工续话），
         * 听写传 false（只回文本）。
         */
        "submit": submit,
    });
    if let Some(model) = model.map(str::trim).filter(|value| !value.is_empty()) {
        payload["model"] = serde_json::Value::String(model.to_owned());
    }
    if let Some(effort) = reasoning_effort
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        payload["reasoningEffort"] = serde_json::Value::String(effort.to_owned());
    }
    if let Some(location) = client_location
        && let Ok(encoded) = serde_json::to_value(location)
    {
        payload["clientLocation"] = encoded;
    }
    payload.to_string()
}

/// `stop` 帧：只结束当前句，会话保持。
pub(super) fn stop_frame(utterance_seq: u32) -> String {
    serde_json::json!({
        "type": "stop",
        "utteranceSeq": utterance_seq,
    })
    .to_string()
}

/// `cancel` 帧：用于打断当前说话轮次或通知服务端收线。
pub(super) fn cancel_frame(reason: &str) -> String {
    serde_json::json!({
        "type": "cancel",
        "reason": reason,
    })
    .to_string()
}

/// `playbackDrained` 帧：通知服务端该轮音频已播完或清空。
pub(super) fn playback_drained_frame(epoch: u32) -> String {
    serde_json::json!({
        "type": "playbackDrained",
        "epoch": epoch,
    })
    .to_string()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DownlinkAudioFrame<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    epoch: u32,
    seq: u32,
    pcm_base64: &'a str,
}

/// 解码服务端下行的 `0x02` 音频帧（`[0x02][u32be epoch][u32be seq][s16le]`），复用 base64 编码缓冲，避免构造 `serde_json::Value`。
pub(super) fn decode_downlink_audio_into<'a>(
    bytes: &[u8],
    b64_buf: &'a mut String,
) -> Option<DownlinkAudioFrame<'a>> {
    use base64::Engine as _;

    if bytes.len() <= AUDIO_OUT_HEADER_LEN || bytes.first().copied() != Some(AUDIO_OUT_FRAME_KIND) {
        return None;
    }
    let epoch = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let seq = u32::from_be_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]);
    let pcm = &bytes[AUDIO_OUT_HEADER_LEN..];
    if pcm.is_empty() || !pcm.len().is_multiple_of(2) {
        return None;
    }
    b64_buf.clear();
    base64::engine::general_purpose::STANDARD.encode_string(pcm, b64_buf);
    Some(DownlinkAudioFrame {
        kind: "audio",
        epoch,
        seq,
        pcm_base64: b64_buf.as_str(),
    })
}

#[cfg(test)]
pub(super) fn decode_downlink_audio(bytes: &[u8]) -> Option<serde_json::Value> {
    let mut b64_buf = String::with_capacity(bytes.len() * 2);
    decode_downlink_audio_into(bytes, &mut b64_buf)
        .and_then(|frame| serde_json::to_value(frame).ok())
}

/// 上行音频帧：协议要求首字节为 `0x01`，其后是 s16le PCM。
pub(super) fn audio_frame(pcm: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(pcm.len() + 1);
    frame.push(AUDIO_FRAME_KIND);
    frame.extend_from_slice(pcm);
    frame
}

/// 连接主动收口时下发给前端的一帧，界面据此把入口复位。
pub(super) fn closed_frame(reason: &str) -> serde_json::Value {
    serde_json::json!({ "type": "closed", "reason": reason })
}

/// 判定服务端下行 JSON 帧是否为 `listening` 就绪状态帧（兼容 `phase` 与历史 `state` 字段）。
pub(super) fn is_listening_state_frame(value: &serde_json::Value) -> bool {
    value.get("type").and_then(serde_json::Value::as_str) == Some("state")
        && value
            .get("phase")
            .or_else(|| value.get("state"))
            .and_then(serde_json::Value::as_str)
            == Some("listening")
}

/// 单调纳秒时间戳，用作客户端会话标识。
pub(super) fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default()
}
