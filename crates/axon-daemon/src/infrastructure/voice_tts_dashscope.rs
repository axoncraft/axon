//! 阿里百炼（DashScope）流式语音合成：一条 WebSocket，`run-task` / `continue-task` / `finish-task` 产出 WAV。
//!
//! 下行请求裸 24 kHz 单声道 16-bit PCM，收齐后在本地补齐标准 44 字节 RIFF/WAVE 头，
//! 避免多帧二进制分片直接拼接 WAV 头造成的格式错位；如果服务端直接返回 RIFF WAV，
//! 则回填长度头后原样下发。

use std::time::Duration;

use axon_rustls_provider::ensure_rustls_crypto_provider;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::tungstenite::protocol::Message;
use uuid::Uuid;

use super::voice_tts_volc::TtsError;

/// 默认合成端点：阿里百炼实时推理 WebSocket 通道。
pub(super) const DEFAULT_DASHSCOPE_TTS_ENDPOINT: &str =
    "wss://dashscope.aliyuncs.com/api-ws/v1/inference";
/// 合成采样率：24 kHz 单声道 16-bit PCM。
const SAMPLE_RATE: u32 = 24_000;
/// WebSocket 建连超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// 单次合成总超时。
const SYNTH_TIMEOUT: Duration = Duration::from_secs(30);
/// 首包音频限时：与火山合成对齐。
const FIRST_AUDIO_TIMEOUT: Duration = Duration::from_secs(3);

/// 阿里百炼合成配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashscopeTtsConfig {
    /// 完整 WS 地址。
    pub endpoint: String,
    /// `Authorization: bearer` 凭据。
    pub api_key: String,
    /// 语音合成模型 ID（如 `qwen-audio-3.1-tts-plus` / `cosyvoice-v3-flash`）。
    pub model: String,
    /// 音色标识（如 `Cherry` / `longanlingxin_v3.1`）。
    pub speaker: String,
    /// 语速，统一口径 `-50..=100`，发送前映射为百炼倍率 `0.5..=2.0`。
    pub speech_rate: i32,
}

impl DashscopeTtsConfig {
    /// 补齐缺省端点。
    #[must_use]
    pub fn new(
        endpoint: impl Into<String>,
        token: impl Into<String>,
        model: impl Into<String>,
        speaker: impl Into<String>,
        speech_rate: i32,
    ) -> Self {
        let endpoint = endpoint.into();
        let endpoint = if endpoint.trim().is_empty() {
            DEFAULT_DASHSCOPE_TTS_ENDPOINT.to_owned()
        } else {
            endpoint.trim().to_owned()
        };
        Self {
            endpoint,
            api_key: token.into(),
            model: model.into().trim().to_owned(),
            speaker: speaker.into().trim().to_owned(),
            speech_rate,
        }
    }
}

/// 将 Axon 统一语速 `-50..=100` 换算为百炼语速倍率 `0.5..=2.0`（保留两位十进制精度，消除 `f32` 序列化尾差）。
#[must_use]
fn dashscope_rate(speech_rate: i32) -> f64 {
    f64::from(100 + speech_rate.clamp(-50, 100)) / 100.0
}

/// 合成一段文本，返回可直接下发的 WAV 字节。
///
/// # Errors
///
/// 握手失败、服务端报错、首包/整体超时或未产出音频时返回对应错误码。
pub(super) async fn synth_wav(cfg: &DashscopeTtsConfig, text: &str) -> Result<Vec<u8>, TtsError> {
    let request = build_request(cfg)?;
    ensure_rustls_crypto_provider();
    let (mut socket, _) = tokio::time::timeout(
        CONNECT_TIMEOUT,
        axon_proxy::tokio_net::connect_websocket(request, None, false, None),
    )
    .await
    .map_err(|_| TtsError::Timeout)?
    .map_err(|_| TtsError::Transport)?;

    const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);
    const WS_CLOSE_TIMEOUT: Duration = Duration::from_millis(800);
    let task_id = Uuid::new_v4().simple().to_string();
    let run_task = run_task_payload(&task_id, cfg, None);
    tokio::time::timeout(WS_SEND_TIMEOUT, socket.send(Message::Text(run_task.into())))
        .await
        .map_err(|_| TtsError::Timeout)?
        .map_err(|_| TtsError::Transport)?;

    let deadline = tokio::time::Instant::now() + SYNTH_TIMEOUT;
    let first_audio_deadline = tokio::time::Instant::now() + FIRST_AUDIO_TIMEOUT;
    await_task_started(&mut socket, first_audio_deadline.min(deadline)).await?;

    tokio::time::timeout(
        WS_SEND_TIMEOUT,
        socket.send(Message::Text(continue_task_payload(&task_id, text).into())),
    )
    .await
    .map_err(|_| TtsError::Timeout)?
    .map_err(|_| TtsError::Transport)?;
    tokio::time::timeout(
        WS_SEND_TIMEOUT,
        socket.send(Message::Text(finish_task_payload(&task_id).into())),
    )
    .await
    .map_err(|_| TtsError::Timeout)?
    .map_err(|_| TtsError::Transport)?;

    let mut audio: Vec<u8> = Vec::new();
    loop {
        let limit = if audio.is_empty() {
            first_audio_deadline.min(deadline)
        } else {
            deadline
        };
        let remaining = limit.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(TtsError::Timeout);
        }
        let next = tokio::time::timeout(remaining, socket.next())
            .await
            .map_err(|_| TtsError::Timeout)?;
        match next {
            Some(Ok(Message::Binary(bytes))) => audio.extend_from_slice(&bytes),
            Some(Ok(Message::Text(raw))) => match parse_event_kind(&raw) {
                EventKind::Finished => break,
                EventKind::Failed => return Err(TtsError::Provider),
                EventKind::Started | EventKind::Other => {}
            },
            Some(Ok(Message::Close(_))) | None => break,
            Some(Ok(_)) => {}
            Some(Err(_)) => return Err(TtsError::Transport),
        }
    }
    let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, socket.close(None)).await;
    if audio.is_empty() {
        return Err(TtsError::Empty);
    }
    Ok(finalize_wav(audio))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EventKind {
    Started,
    Finished,
    Failed,
    Other,
}

pub(super) fn parse_event_kind(raw: &str) -> EventKind {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return EventKind::Other;
    };
    match value
        .pointer("/header/event")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
    {
        "task-started" => EventKind::Started,
        "task-finished" => EventKind::Finished,
        "task-failed" => EventKind::Failed,
        _ => EventKind::Other,
    }
}

async fn await_task_started(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    deadline: tokio::time::Instant,
) -> Result<(), TtsError> {
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(TtsError::Timeout);
        }
        match tokio::time::timeout(remaining, socket.next()).await {
            Ok(Some(Ok(Message::Text(raw)))) => match parse_event_kind(&raw) {
                EventKind::Started => return Ok(()),
                EventKind::Failed => return Err(TtsError::Provider),
                EventKind::Finished | EventKind::Other => {}
            },
            Ok(Some(Ok(Message::Close(_))) | None) | Ok(Some(Err(_))) => {
                return Err(TtsError::Transport);
            }
            Ok(Some(Ok(_))) => {}
            Err(_) => return Err(TtsError::Timeout),
        }
    }
}

pub(super) fn build_request(
    cfg: &DashscopeTtsConfig,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, TtsError> {
    let mut request = cfg
        .endpoint
        .as_str()
        .into_client_request()
        .map_err(|_| TtsError::Transport)?;
    let auth = HeaderValue::from_str(&format!("bearer {}", cfg.api_key))
        .map_err(|_| TtsError::Transport)?;
    request.headers_mut().insert(AUTHORIZATION, auth);
    Ok(request)
}

pub(super) fn run_task_payload(
    task_id: &str,
    cfg: &DashscopeTtsConfig,
    style: Option<&str>,
) -> String {
    let mut parameters = serde_json::json!({
        "text_type": "PlainText",
        "voice": cfg.speaker,
        "format": "pcm",
        "sample_rate": SAMPLE_RATE,
        "rate": dashscope_rate(cfg.speech_rate),
    });
    if let Some(hint) = style.map(str::trim).filter(|value| !value.is_empty()) {
        parameters["instruction"] = serde_json::Value::String(hint.to_owned());
    }
    serde_json::json!({
        "header": {
            "action": "run-task",
            "task_id": task_id,
            "streaming": "duplex",
        },
        "payload": {
            "task_group": "audio",
            "task": "tts",
            "function": "SpeechSynthesizer",
            "model": cfg.model,
            "parameters": parameters,
            "input": {},
        },
    })
    .to_string()
}

pub(super) fn continue_task_payload(task_id: &str, text: &str) -> String {
    serde_json::json!({
        "header": {
            "action": "continue-task",
            "task_id": task_id,
            "streaming": "duplex",
        },
        "payload": {
            "input": {
                "text": text,
            },
        },
    })
    .to_string()
}

pub(super) fn finish_task_payload(task_id: &str) -> String {
    serde_json::json!({
        "header": {
            "action": "finish-task",
            "task_id": task_id,
            "streaming": "duplex",
        },
        "payload": {
            "input": {},
        },
    })
    .to_string()
}

/// 若已带 RIFF 头则回填长度，否则把 24 kHz 单声道 s16le PCM 封装成标准 WAV。
fn finalize_wav(audio: Vec<u8>) -> Vec<u8> {
    if audio.len() >= 12 && &audio[0..4] == b"RIFF" && &audio[8..12] == b"WAVE" {
        return super::voice_tts_volc::repair_wav(audio);
    }
    let data_len = audio.len() as u32;
    let riff_len = 36u32.saturating_add(data_len);
    let channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let byte_rate: u32 = SAMPLE_RATE * u32::from(channels) * u32::from(bits_per_sample / 8);
    let block_align: u16 = channels * (bits_per_sample / 8);

    let mut wav = Vec::with_capacity(44 + audio.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_len.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&audio);
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashscope_rate_maps_axon_range_into_provider_bounds() {
        assert!((dashscope_rate(-50) - 0.5).abs() < 1e-6);
        assert!((dashscope_rate(0) - 1.0).abs() < 1e-6);
        assert!((dashscope_rate(15) - 1.15).abs() < 1e-12);
        assert!((dashscope_rate(100) - 2.0).abs() < 1e-6);
        assert!((dashscope_rate(-99) - 0.5).abs() < 1e-6);
        assert!((dashscope_rate(200) - 2.0).abs() < 1e-6);
        let cfg = DashscopeTtsConfig::new("", "k", "qwen-audio-3.1-tts-plus", "Cherry", 15);
        assert!(run_task_payload("t-15", &cfg, None).contains("\"rate\":1.15"));
    }

    #[test]
    fn dashscope_tts_payloads_carry_model_speaker_and_text() {
        let cfg = DashscopeTtsConfig::new("", "k", "qwen-audio-3.1-tts-plus", "Cherry", 20);
        assert_eq!(cfg.endpoint, DEFAULT_DASHSCOPE_TTS_ENDPOINT);
        let run: serde_json::Value =
            serde_json::from_str(&run_task_payload("t-9", &cfg, None)).expect("合法 JSON");
        assert_eq!(run["payload"]["model"], "qwen-audio-3.1-tts-plus");
        assert_eq!(run["payload"]["parameters"]["voice"], "Cherry");
        assert_eq!(run["payload"]["parameters"]["format"], "pcm");
        assert!(run["payload"]["parameters"]["instruction"].is_null());

        let styled: serde_json::Value =
            serde_json::from_str(&run_task_payload("t-10", &cfg, Some("请用温和亲切的口吻")))
                .expect("合法 JSON");
        assert_eq!(
            styled["payload"]["parameters"]["instruction"],
            "请用温和亲切的口吻"
        );

        let cont: serde_json::Value =
            serde_json::from_str(&continue_task_payload("t-9", "你好")).expect("合法 JSON");
        assert_eq!(cont["header"]["action"], "continue-task");
        assert_eq!(cont["payload"]["input"]["text"], "你好");
    }

    #[test]
    fn finalize_wav_wraps_raw_pcm_with_valid_riff_header() {
        let pcm = vec![0x01, 0x02, 0x03, 0x04];
        let wav = finalize_wav(pcm.clone());
        assert_eq!(wav.len(), 48);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 40);
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 4);
        assert_eq!(&wav[44..], &pcm);

        // 若上游自带 RIFF 容器且长度为占位 0，则修复 RIFF 与 data 长度字段。
        let mut raw_wav = b"RIFF\x00\x00\x00\x00WAVEfmt ".to_vec();
        raw_wav.extend_from_slice(&16u32.to_le_bytes());
        raw_wav.extend_from_slice(&[0u8; 16]);
        raw_wav.extend_from_slice(b"data");
        raw_wav.extend_from_slice(&0u32.to_le_bytes());
        raw_wav.extend_from_slice(&[9u8; 6]);
        let repaired = finalize_wav(raw_wav);
        assert_eq!(u32::from_le_bytes(repaired[4..8].try_into().unwrap()), 42);
        assert_eq!(u32::from_le_bytes(repaired[40..44].try_into().unwrap()), 6);
    }
}
