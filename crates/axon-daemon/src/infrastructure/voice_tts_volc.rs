//! 火山方舟 Agent Plan 的双向流式合成（V3 BidirectionalTTS）：一条 WebSocket，文本进、WAV 出。
//!
//! 协议是二进制事件帧（`FLAG_EVENT = 0x04`）：
//! 1. `StartConnection` (event=1) → `ConnectionStarted` (event=50)；
//! 2. `StartSession` (event=100, 携带 `session_id` 与音色/采样率/语速参数) → `SessionStarted` (event=150)；
//! 3. `TaskRequest` (event=200, 携带待合成文本) → 下行 `TTSResponse` (event=352, 裸 PCM 音频分片)；
//! 4. `FinishSession` (event=102) → `SessionFinished` (event=152)；
//! 5. `FinishConnection` (event=2) 收线。
//!
//! 下行请求 24 kHz 单声道 16-bit PCM，收齐后在本地封装标准 44 字节 RIFF/WAVE 头；
//! 若上游直接返回 RIFF 容器则回填真实长度字段。

use axon_rustls_provider::ensure_rustls_crypto_provider;
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::HeaderName;
use tokio_tungstenite::tungstenite::protocol::Message;

/// 默认合成端点：Agent Plan 双向流式通道（仅用于手动 live 冒烟测试）。
#[cfg(test)]
pub(super) const DEFAULT_TTS_ENDPOINT: &str =
    "wss://openspeech.bytedance.com/api/v3/plan/tts/bidirection";
/// 默认资源 ID：seed-tts 2.0（仅用于手动 live 冒烟测试）。
#[cfg(test)]
pub(super) const DEFAULT_TTS_RESOURCE_ID: &str = "seed-tts-2.0";
/// 默认音色（仅用于手动 live 冒烟测试）。
#[cfg(test)]
pub(super) const DEFAULT_TTS_SPEAKER: &str = "zh_female_shuangkuaisisi_uranus_bigtts";

/// 合成采样率：24 kHz 单声道 16-bit PCM。
const SAMPLE_RATE: u32 = 24_000;
/// WebSocket 建连超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// 一次性合成的整体超时。
const SYNTH_TIMEOUT: Duration = Duration::from_secs(30);
/// 首包超时：3 秒内收不到音频即快速失败，避免把凭据或链路问题拖满整体超时。
const FIRST_AUDIO_TIMEOUT: Duration = Duration::from_secs(3);

/// 带事件号的客户端请求帧头：version 1、header size 4、full client request、flag=event(0x04)、JSON + 无压缩。
const EVENT_REQUEST_HEADER: [u8; 4] = [0x11, 0x14, 0x10, 0x00];
/// 上行事件：建连初始化。
const EVENT_START_CONNECTION: i32 = 1;
/// 上行事件：结束连接。
const EVENT_FINISH_CONNECTION: i32 = 2;
/// 下行事件：连接就绪。
pub(super) const EVENT_CONNECTION_STARTED: i32 = 50;
/// 下行事件：连接失败。
pub(super) const EVENT_CONNECTION_FAILED: i32 = 51;
/// 上行事件：开启合成会话。
const EVENT_START_SESSION: i32 = 100;
/// 上行事件：结束合成会话。
const EVENT_FINISH_SESSION: i32 = 102;
/// 下行事件：会话就绪。
pub(super) const EVENT_SESSION_STARTED: i32 = 150;
/// 下行事件：会话完成。
pub(super) const EVENT_SESSION_FINISHED: i32 = 152;
/// 下行事件：会话失败。
pub(super) const EVENT_SESSION_FAILED: i32 = 153;
/// 上行事件：推送待合成文本任务。
const EVENT_TASK_REQUEST: i32 = 200;

/// 双向流式命名空间。
const NAMESPACE_BIDIRECTIONAL_TTS: &str = "BidirectionalTTS";

/// 消息类型：音频分片。
const MT_AUDIO_ONLY: u8 = 0x0B;
/// 消息类型：JSON 载荷。
const MT_FULL_RESPONSE: u8 = 0x09;
/// 消息类型：错误。
const MT_ERROR: u8 = 0x0F;
/// 标志位：带序列号。
const FLAG_SEQUENCE: u8 = 0x01;
/// 标志位：带事件号。
const FLAG_EVENT: u8 = 0x04;
/// 附加头：资源 ID。
const HEADER_RESOURCE_ID: HeaderName = HeaderName::from_static("x-api-resource-id");
/// 附加头：凭据。
const HEADER_API_KEY: HeaderName = HeaderName::from_static("x-api-key");
/// 附加头：连接标识。
const HEADER_CONNECT_ID: HeaderName = HeaderName::from_static("x-api-connect-id");

/// 一次合成所需的渠道参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolcTtsConfig {
    /// 完整 WS 地址。
    pub endpoint: String,
    /// `X-Api-Key` 凭据。
    pub api_key: String,
    /// `X-Api-Resource-Id` 资源标识。
    pub resource_id: String,
    /// 音色标识。
    pub speaker: String,
    /// 语速，`-50..=100`，0 表示服务端默认。
    pub speech_rate: i32,
}

/// 合成失败的原因；上层按码映射成对外错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TtsError {
    /// 连不上或中途断开。
    Transport,
    /// 服务端明确报错。
    Provider,
    /// 超时。
    Timeout,
    /// 一帧音频都没收到。
    Empty,
}

impl TtsError {
    /// 对外错误码。
    pub(super) const fn code(self) -> &'static str {
        match self {
            Self::Transport | Self::Timeout => "worker_unavailable",
            Self::Provider | Self::Empty => "tts_failed",
        }
    }
}

type WsStream = futures_util::stream::SplitStream<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
>;

/// 合成一段文本，返回可直接下发的 WAV 字节。
///
/// # Errors
///
/// 连接失败、服务端报错、超时或未产出音频时返回对应原因。
pub(super) async fn synth_wav(cfg: &VolcTtsConfig, text: &str) -> Result<Vec<u8>, TtsError> {
    let request = build_request(cfg)?;
    ensure_rustls_crypto_provider();
    let connected = tokio::time::timeout(
        CONNECT_TIMEOUT,
        axon_proxy::tokio_net::connect_websocket(request, None, false, None),
    )
    .await
    .map_err(|_| TtsError::Timeout)?;
    let (socket, _) = connected.map_err(|_| TtsError::Transport)?;
    let (mut sink, mut stream) = socket.split();

    let deadline = tokio::time::Instant::now() + SYNTH_TIMEOUT;
    let first_audio_deadline = tokio::time::Instant::now() + FIRST_AUDIO_TIMEOUT;
    const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);
    const WS_CLOSE_TIMEOUT: Duration = Duration::from_millis(800);

    // 1. StartConnection -> ConnectionStarted
    tokio::time::timeout(
        WS_SEND_TIMEOUT,
        sink.send(Message::Binary(start_connection_frame().into())),
    )
    .await
    .map_err(|_| TtsError::Timeout)?
    .map_err(|_| TtsError::Transport)?;
    await_event(
        &mut stream,
        EVENT_CONNECTION_STARTED,
        first_audio_deadline.min(deadline),
    )
    .await?;

    // 2. StartSession -> SessionStarted
    let session_id = uuid::Uuid::new_v4().simple().to_string();
    tokio::time::timeout(
        WS_SEND_TIMEOUT,
        sink.send(Message::Binary(
            start_session_frame(&session_id, &cfg.speaker, cfg.speech_rate, None).into(),
        )),
    )
    .await
    .map_err(|_| TtsError::Timeout)?
    .map_err(|_| TtsError::Transport)?;
    await_event(
        &mut stream,
        EVENT_SESSION_STARTED,
        first_audio_deadline.min(deadline),
    )
    .await?;

    // 3. TaskRequest + FinishSession
    tokio::time::timeout(
        WS_SEND_TIMEOUT,
        sink.send(Message::Binary(
            task_request_frame(&session_id, text).into(),
        )),
    )
    .await
    .map_err(|_| TtsError::Timeout)?
    .map_err(|_| TtsError::Transport)?;
    tokio::time::timeout(
        WS_SEND_TIMEOUT,
        sink.send(Message::Binary(finish_session_frame(&session_id).into())),
    )
    .await
    .map_err(|_| TtsError::Timeout)?
    .map_err(|_| TtsError::Transport)?;

    // 4. 接收音频分片直到 SessionFinished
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
        let next = tokio::time::timeout(remaining, stream.next())
            .await
            .map_err(|_| TtsError::Timeout)?;
        let frame = match next {
            Some(Ok(Message::Binary(bytes))) => bytes,
            Some(Ok(Message::Close(_))) | None => break,
            Some(Ok(_)) => continue,
            Some(Err(_)) => return Err(TtsError::Transport),
        };
        match parse_frame(&frame) {
            ServerFrame::Audio(chunk) => audio.extend_from_slice(&chunk),
            ServerFrame::Error(_)
            | ServerFrame::Event(EVENT_SESSION_FAILED | EVENT_CONNECTION_FAILED) => {
                return Err(TtsError::Provider);
            }
            ServerFrame::Event(EVENT_SESSION_FINISHED) => break,
            ServerFrame::Event(_) | ServerFrame::Other => {}
        }
    }

    // 5. 优雅收线
    let _ = tokio::time::timeout(
        WS_CLOSE_TIMEOUT,
        sink.send(Message::Binary(finish_connection_frame().into())),
    )
    .await;
    let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, sink.close()).await;
    if audio.is_empty() {
        return Err(TtsError::Empty);
    }
    Ok(finalize_wav(audio))
}

async fn await_event(
    stream: &mut WsStream,
    expected: i32,
    deadline: tokio::time::Instant,
) -> Result<(), TtsError> {
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(TtsError::Timeout);
        }
        let next = tokio::time::timeout(remaining, stream.next())
            .await
            .map_err(|_| TtsError::Timeout)?;
        let frame = match next {
            Some(Ok(Message::Binary(bytes))) => bytes,
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return Err(TtsError::Transport),
            Some(Ok(_)) => continue,
        };
        match parse_frame(&frame) {
            ServerFrame::Event(event) if event == expected => return Ok(()),
            ServerFrame::Error(_)
            | ServerFrame::Event(EVENT_CONNECTION_FAILED | EVENT_SESSION_FAILED) => {
                return Err(TtsError::Provider);
            }
            ServerFrame::Audio(_) | ServerFrame::Event(_) | ServerFrame::Other => {}
        }
    }
}

/// 一帧服务端消息的归类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ServerFrame {
    /// 音频分片。
    Audio(Vec<u8>),
    /// 带事件号的 JSON 帧。
    Event(i32),
    /// 错误帧。
    Error(i32),
    /// 其它帧。
    Other,
}

/// 构造连接级事件帧（无 `session_id`）。
fn connection_frame(event: i32, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(EVENT_REQUEST_HEADER.len() + 4 + 4 + payload.len());
    frame.extend_from_slice(&EVENT_REQUEST_HEADER);
    frame.extend_from_slice(&event.to_be_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// 构造会话级事件帧（带 `session_id` 长度前缀与内容）。
fn session_frame(event: i32, session_id: &str, payload: &[u8]) -> Vec<u8> {
    let sid = session_id.as_bytes();
    let mut frame =
        Vec::with_capacity(EVENT_REQUEST_HEADER.len() + 4 + 4 + sid.len() + 4 + payload.len());
    frame.extend_from_slice(&EVENT_REQUEST_HEADER);
    frame.extend_from_slice(&event.to_be_bytes());
    frame.extend_from_slice(&(sid.len() as u32).to_be_bytes());
    frame.extend_from_slice(sid);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

pub(super) fn start_connection_frame() -> Vec<u8> {
    connection_frame(EVENT_START_CONNECTION, b"{}")
}

pub(super) fn finish_connection_frame() -> Vec<u8> {
    connection_frame(EVENT_FINISH_CONNECTION, b"{}")
}

pub(super) fn start_session_frame(
    session_id: &str,
    speaker: &str,
    speech_rate: i32,
    style: Option<&str>,
) -> Vec<u8> {
    let mut audio_params = serde_json::json!({
        "format": "pcm",
        "sample_rate": SAMPLE_RATE,
    });
    if speech_rate != 0 {
        audio_params["speech_rate"] = serde_json::json!(speech_rate);
    }
    let mut req_params = serde_json::json!({
        "speaker": speaker,
        "audio_params": audio_params,
    });
    if let Some(hint) = style.map(str::trim).filter(|value| !value.is_empty()) {
        req_params["additions"] =
            serde_json::Value::String(serde_json::json!({ "context_texts": [hint] }).to_string());
    }
    let payload = serde_json::json!({
        "user": { "uid": "axon" },
        "event": EVENT_START_SESSION,
        "namespace": NAMESPACE_BIDIRECTIONAL_TTS,
        "req_params": req_params,
    })
    .to_string();
    session_frame(EVENT_START_SESSION, session_id, payload.as_bytes())
}

pub(super) fn task_request_frame(session_id: &str, text: &str) -> Vec<u8> {
    let payload = serde_json::json!({
        "user": { "uid": "axon" },
        "event": EVENT_TASK_REQUEST,
        "namespace": NAMESPACE_BIDIRECTIONAL_TTS,
        "req_params": {
            "text": text,
        },
    })
    .to_string();
    session_frame(EVENT_TASK_REQUEST, session_id, payload.as_bytes())
}

pub(super) fn finish_session_frame(session_id: &str) -> Vec<u8> {
    session_frame(EVENT_FINISH_SESSION, session_id, b"{}")
}

/// 解析一帧服务端消息；字段不足或长度溢出时按「其它」处理，不 panic。
pub(super) fn parse_frame(frame: &[u8]) -> ServerFrame {
    if frame.len() < 4 {
        return ServerFrame::Other;
    }
    let header_size = usize::from(frame[0] & 0x0F) * 4;
    let message_type = frame[1] >> 4;
    let flags = frame[1] & 0x0F;
    if header_size < 4 || header_size > frame.len() {
        return ServerFrame::Other;
    }
    let mut offset = header_size;
    if flags & FLAG_SEQUENCE != 0 {
        let Some(next) = offset.checked_add(4) else {
            return ServerFrame::Other;
        };
        offset = next;
    }
    let event = if flags & FLAG_EVENT != 0 {
        let Some(value) = read_i32(frame, offset) else {
            return ServerFrame::Other;
        };
        let Some(next) = offset.checked_add(4) else {
            return ServerFrame::Other;
        };
        offset = next;
        Some(value)
    } else {
        None
    };
    match message_type {
        MT_AUDIO_ONLY => {
            let Some(session_len) = read_u32(frame, offset) else {
                return ServerFrame::Other;
            };
            let Some(after_session) = offset
                .checked_add(4)
                .and_then(|pos| pos.checked_add(session_len as usize))
            else {
                return ServerFrame::Other;
            };
            let Some(audio_len) = read_u32(frame, after_session) else {
                return ServerFrame::Other;
            };
            let Some(audio_start) = after_session.checked_add(4) else {
                return ServerFrame::Other;
            };
            let Some(end) = audio_start.checked_add(audio_len as usize) else {
                return ServerFrame::Other;
            };
            let Some(slice) = frame.get(audio_start..end) else {
                return ServerFrame::Other;
            };
            ServerFrame::Audio(slice.to_vec())
        }
        MT_ERROR => read_i32(frame, offset).map_or(ServerFrame::Other, ServerFrame::Error),
        MT_FULL_RESPONSE => event.map_or(ServerFrame::Other, ServerFrame::Event),
        _ => event.map_or(ServerFrame::Other, ServerFrame::Event),
    }
}

fn read_u32(frame: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = frame.get(offset..end)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32(frame: &[u8], offset: usize) -> Option<i32> {
    let end = offset.checked_add(4)?;
    let slice = frame.get(offset..end)?;
    Some(i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 若已带 RIFF 头则回填长度，否则将 24 kHz 单声道 s16le PCM 封装成标准 WAV。
pub(super) fn finalize_wav(audio: Vec<u8>) -> Vec<u8> {
    if audio.len() >= 12 && &audio[0..4] == b"RIFF" && &audio[8..12] == b"WAVE" {
        return repair_wav(audio);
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
    wav.extend_from_slice(&1u16.to_le_bytes());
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

/// 回填流式 WAV 的长度字段。
pub(super) fn repair_wav(mut wav: Vec<u8>) -> Vec<u8> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return wav;
    }
    let total = wav.len() as u32;
    wav[4..8].copy_from_slice(&(total.saturating_sub(8)).to_le_bytes());
    let mut offset = 12usize;
    while offset + 8 <= wav.len() {
        let id = [
            wav[offset],
            wav[offset + 1],
            wav[offset + 2],
            wav[offset + 3],
        ];
        let size = u32::from_le_bytes([
            wav[offset + 4],
            wav[offset + 5],
            wav[offset + 6],
            wav[offset + 7],
        ]);
        if &id == b"data" {
            let real = (wav.len() - offset - 8) as u32;
            wav[offset + 4..offset + 8].copy_from_slice(&real.to_le_bytes());
            return wav;
        }
        // RIFF 子块按偶数字节对齐；奇数长度块末尾带 1 字节填充。
        let padded = (size as usize).saturating_add((size as usize) & 1);
        offset = offset.saturating_add(8).saturating_add(padded);
    }
    wav
}

/// 构造握手请求。
pub(super) fn build_request(
    cfg: &VolcTtsConfig,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, TtsError> {
    let mut request = cfg
        .endpoint
        .as_str()
        .into_client_request()
        .map_err(|_| TtsError::Transport)?;
    let headers = request.headers_mut();
    let key = HeaderValue::from_str(&cfg.api_key).map_err(|_| TtsError::Transport)?;
    headers.insert(HEADER_API_KEY, key);
    let resource = HeaderValue::from_str(&cfg.resource_id).map_err(|_| TtsError::Transport)?;
    headers.insert(HEADER_RESOURCE_ID, resource);
    let connect_id = HeaderValue::from_str(&uuid::Uuid::new_v4().to_string())
        .map_err(|_| TtsError::Transport)?;
    headers.insert(HEADER_CONNECT_ID, connect_id);
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::{
        EVENT_FINISH_CONNECTION, EVENT_FINISH_SESSION, EVENT_REQUEST_HEADER,
        EVENT_START_CONNECTION, EVENT_START_SESSION, EVENT_TASK_REQUEST, ServerFrame, finalize_wav,
        finish_connection_frame, finish_session_frame, parse_frame, repair_wav,
        start_connection_frame, start_session_frame, task_request_frame,
    };

    fn text_frame(event: i32) -> Vec<u8> {
        let mut frame = vec![0x11, 0x94, 0x10, 0x00];
        frame.extend_from_slice(&event.to_be_bytes());
        frame.extend_from_slice(&4u32.to_be_bytes());
        frame.extend_from_slice(&0u32.to_be_bytes());
        frame
    }

    #[test]
    fn connection_lifecycle_frames_carry_event_ids_without_session() {
        let start = start_connection_frame();
        assert_eq!(&start[..4], &EVENT_REQUEST_HEADER);
        assert_eq!(
            i32::from_be_bytes(start[4..8].try_into().unwrap()),
            EVENT_START_CONNECTION
        );
        assert_eq!(u32::from_be_bytes(start[8..12].try_into().unwrap()), 2);
        assert_eq!(&start[12..], b"{}");

        let finish = finish_connection_frame();
        assert_eq!(
            i32::from_be_bytes(finish[4..8].try_into().unwrap()),
            EVENT_FINISH_CONNECTION
        );
    }

    #[test]
    fn session_frames_carry_session_id_speaker_rate_and_text() {
        let start = start_session_frame("sid-1", "speaker", 0, None);
        assert_eq!(&start[..4], &EVENT_REQUEST_HEADER);
        assert_eq!(
            i32::from_be_bytes(start[4..8].try_into().unwrap()),
            EVENT_START_SESSION
        );
        assert_eq!(u32::from_be_bytes(start[8..12].try_into().unwrap()), 5);
        assert_eq!(&start[12..17], b"sid-1");
        let payload_len = u32::from_be_bytes(start[17..21].try_into().unwrap()) as usize;
        assert_eq!(payload_len, start.len() - 21);
        let body = String::from_utf8(start[21..].to_vec()).expect("UTF-8 JSON");
        assert!(body.contains("\"BidirectionalTTS\""));
        assert!(body.contains("\"speaker\""));
        assert!(body.contains("\"pcm\""));
        assert!(!body.contains("speech_rate"), "0 语速不写进请求");
        assert!(!body.contains("additions"), "无风格提示不写进 additions");

        let rated = start_session_frame("sid-1", "speaker", 20, Some("请用轻快语气"));
        let rated_json: serde_json::Value =
            serde_json::from_slice(&rated[21..]).expect("UTF-8 JSON");
        assert_eq!(rated_json["req_params"]["audio_params"]["speech_rate"], 20);
        let additions_str = rated_json["req_params"]["additions"]
            .as_str()
            .expect("additions 必须是 JSON 字符串");
        let additions: serde_json::Value = serde_json::from_str(additions_str).expect("合法 JSON");
        assert_eq!(additions["context_texts"][0], "请用轻快语气");

        let task = task_request_frame("sid-1", "你好");
        assert_eq!(
            i32::from_be_bytes(task[4..8].try_into().unwrap()),
            EVENT_TASK_REQUEST
        );
        let task_body = String::from_utf8(task[21..].to_vec()).expect("UTF-8 JSON");
        assert!(task_body.contains("\"你好\""));

        let finish = finish_session_frame("sid-1");
        assert_eq!(
            i32::from_be_bytes(finish[4..8].try_into().unwrap()),
            EVENT_FINISH_SESSION
        );
    }

    #[test]
    fn parse_frame_reads_audio_chunk() {
        let mut frame = vec![0x11, 0xB4, 0x10, 0x00];
        frame.extend_from_slice(&352i32.to_be_bytes());
        frame.extend_from_slice(&0u32.to_be_bytes());
        frame.extend_from_slice(&3u32.to_be_bytes());
        frame.extend_from_slice(&[1, 2, 3]);
        assert_eq!(parse_frame(&frame), ServerFrame::Audio(vec![1, 2, 3]));
    }

    #[test]
    fn parse_frame_reads_finished_event() {
        assert_eq!(parse_frame(&text_frame(152)), ServerFrame::Event(152));
    }

    #[test]
    fn parse_frame_reads_error_code() {
        let mut frame = vec![0x11, 0xF0, 0x10, 0x00];
        frame.extend_from_slice(&ERROR_CODE.to_be_bytes());
        assert_eq!(parse_frame(&frame), ServerFrame::Error(ERROR_CODE));
    }

    #[test]
    fn parse_frame_ignores_truncated_input() {
        assert_eq!(parse_frame(&[]), ServerFrame::Other);
        assert_eq!(parse_frame(&[0x11, 0xB4]), ServerFrame::Other);
        assert_eq!(parse_frame(&[0x11, 0xB4, 0x10, 0x00]), ServerFrame::Other);
        // `header_size < 4`（低四位为 0）及超大 `session_len` 均安全返回 Other。
        assert_eq!(parse_frame(&[0x10, 0xB0, 0x00, 0x00]), ServerFrame::Other);
        let mut overflow = vec![0x11, 0xB0, 0x00, 0x00];
        overflow.extend_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(parse_frame(&overflow), ServerFrame::Other);
    }

    #[test]
    fn finalize_wav_wraps_pcm_and_repairs_riff() {
        let pcm = vec![1, 2, 3, 4];
        let wrapped = finalize_wav(pcm.clone());
        assert_eq!(wrapped.len(), 48);
        assert_eq!(&wrapped[0..4], b"RIFF");
        assert_eq!(&wrapped[8..12], b"WAVE");
        assert_eq!(&wrapped[44..], &pcm);

        let mut wav = b"RIFF\xff\xff\xff\xffWAVEfmt ".to_vec();
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&[0u8; 16]);
        // 奇数长度 RIFF 块后按规范带 1 字节填充：不得错位跳过后续 `data` 块。
        wav.extend_from_slice(b"JUNK");
        wav.extend_from_slice(&3u32.to_le_bytes());
        wav.extend_from_slice(&[1, 2, 3, 0]);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        wav.extend_from_slice(&[7u8; 10]);
        let fixed = repair_wav(wav);
        let riff = u32::from_le_bytes([fixed[4], fixed[5], fixed[6], fixed[7]]);
        assert_eq!(riff as usize, fixed.len() - 8);
        let data_offset = fixed.windows(4).position(|w| w == b"data").unwrap();
        let data_len =
            u32::from_le_bytes(fixed[data_offset + 4..data_offset + 8].try_into().unwrap());
        assert_eq!(data_len, 10);
    }

    const ERROR_CODE: i32 = 45_000_000;

    /// 真实双向流式合成冒烟：需要本机 `ARK_KEY` 与出网，默认跳过。
    ///
    /// 手动执行：`cargo test -p axon-daemon --lib live_synthesis -- --ignored`
    #[tokio::test]
    #[ignore = "需要 ARK_KEY 与网络，按需手动执行"]
    async fn live_synthesis_returns_playable_wav() {
        let Ok(api_key) = std::env::var("ARK_KEY") else {
            return;
        };
        let config = super::VolcTtsConfig {
            endpoint: super::DEFAULT_TTS_ENDPOINT.to_owned(),
            api_key,
            resource_id: super::DEFAULT_TTS_RESOURCE_ID.to_owned(),
            speaker: super::DEFAULT_TTS_SPEAKER.to_owned(),
            speech_rate: 0,
        };
        let wav = super::synth_wav(&config, "你好，这是语音合成测试。")
            .await
            .expect("合成应当成功");
        assert_eq!(&wav[0..4], b"RIFF", "必须是 RIFF 容器");
        assert_eq!(&wav[8..12], b"WAVE", "必须是 WAVE 格式");
        let riff = u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]) as usize;
        assert_eq!(riff, wav.len() - 8, "RIFF 长度必须是真实文件长度");
        assert!(wav.len() > 10_000, "音频太短，可能没真正合成");
    }
}
