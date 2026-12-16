//! 火山方舟 Agent Plan 的流式识别：把二进制帧协议翻译成 [`HostTransport`]。
//!
//! 上层 `VoiceBridge` 只认 `Control` / `Frame`，本模块负责三件事：
//!
//! 1. **下行翻译**：`Warmup` 只做就绪确认、`SessionStart` 发首帧（含语言与音频
//!    参数）、`UtteranceEnd` 发末帧收尾、`Cancel` / `Close` 收线；
//! 2. **上行拆帧**：`send_bytes` 收到的是管道帧（`kind + len + PCM`），拆出裸
//!    PCM 后按火山的 gzip 二进制帧重新编码；
//! 3. **结果回译**：服务端的 JSON 结果翻回 `Partial` / `Final`，回合编排零改动。
//!
//! 传输是**同步**契约（worker 跑在 `std::thread` 上），而 `tokio-tungstenite`
//! 是异步的：这里持有一个单线程 runtime，每次 `block_on` 一小段，不引入第二个
//! 线程，也不改上层的同步循环。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[path = "voice_asr_volc_codec.rs"]
mod codec;
use codec::*;

use axon_rustls_provider::ensure_rustls_crypto_provider;
use axon_voice_bridge::axon_voice_protocol::{
    Control, ErrorMsg, Final, Frame, Partial, Warm, decode_audio_in_slice,
};
use axon_voice_bridge::{HostTransport, TransportError};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::HeaderName;
use tokio_tungstenite::tungstenite::protocol::Message;

/// 默认识别端点：Agent Plan 双向流式优化版通道（仅用于手动 live 冒烟测试）。
#[cfg(test)]
pub(super) const DEFAULT_ASR_ENDPOINT: &str =
    "wss://openspeech.bytedance.com/api/v3/plan/sauc/bigmodel_async";
/// 默认资源 ID：流式识别按时长计费。
#[cfg(test)]
pub(super) const DEFAULT_ASR_RESOURCE_ID: &str = "volc.seedasr.sauc.duration";
/// 默认模型：产品口径的标识，只用于上报与日志，协议里仍发 `bigmodel`。
pub(super) const DEFAULT_ASR_MODEL: &str = "doubao-seed-asr-2.0";
/// 默认语言：跟随配置，缺省中文。
pub(super) const DEFAULT_ASR_LANGUAGE: &str = "zh";

/// 建连超时：与预热合同值一致。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// WebSocket 上行帧发送超时，避免弱网黑洞阻塞线程。
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// WebSocket 关闭帧发送超时。
const WS_CLOSE_TIMEOUT: Duration = Duration::from_millis(800);
/// 服务端 VAD 静音判停窗口默认值（ms）：略宽松以减少句中停顿被提前切碎。
const DEFAULT_END_WINDOW_MS: u32 = 1_100;
/// 首帧占用的序号；音频从它加一开始。
const FIRST_AUDIO_SEQ: i32 = 2;
/// 服务端「等待音频包超时」错误码：连接空闲（客户端在播报期间不上行）时由服务端主动给出。
const ASR_WAIT_PACKET_TIMEOUT_CODE: u32 = 45_000_081;

/// 附加头：凭据。
const HEADER_API_KEY: HeaderName = HeaderName::from_static("x-api-key");
/// 附加头：资源 ID。
const HEADER_RESOURCE_ID: HeaderName = HeaderName::from_static("x-api-resource-id");
/// 附加头：连接标识。
const HEADER_CONNECT_ID: HeaderName = HeaderName::from_static("x-api-connect-id");

/// 一次识别所需的渠道参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolcAsrConfig {
    /// 完整 WS 地址。
    pub endpoint: String,
    /// `X-Api-Key` 凭据。
    pub api_key: String,
    /// `X-Api-Resource-Id` 资源标识。
    pub resource_id: String,
    /// 上报给运行态的模型标识。
    pub model: String,
    /// 转写语言，`auto` 表示由服务端判定。
    pub language: String,
    /// 句末静音判停窗口（毫秒）。
    pub end_window_ms: u32,
    /// 云端热词表 ID（可选）。
    pub boosting_table_id: Option<String>,
    /// 云端替换纠错表 ID（可选）。
    pub correct_table_id: Option<String>,
}

impl VolcAsrConfig {
    /// 补齐空字段：语言缺省中文，模型缺省产品口径。
    #[must_use]
    pub fn new(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        resource_id: impl Into<String>,
        model: impl Into<String>,
        language: impl Into<String>,
    ) -> Self {
        let model = model.into();
        let model = if model.trim().is_empty() {
            DEFAULT_ASR_MODEL.to_owned()
        } else {
            model
        };
        let language = language.into();
        let language = if language.trim().is_empty() {
            DEFAULT_ASR_LANGUAGE.to_owned()
        } else {
            language
        };
        Self {
            endpoint: endpoint.into(),
            api_key: api_key.into(),
            resource_id: resource_id.into(),
            model,
            language,
            end_window_ms: DEFAULT_END_WINDOW_MS,
            boosting_table_id: None,
            correct_table_id: None,
        }
    }

    /// 覆盖句末静音判停窗口（毫秒）。
    #[must_use]
    pub fn with_end_window_ms(mut self, end_window_ms: u32) -> Self {
        self.end_window_ms = end_window_ms;
        self
    }

    /// 配置可选的云端热词表与替换纠错表 ID。
    #[must_use]
    pub fn with_tables(
        mut self,
        boosting_table_id: Option<String>,
        correct_table_id: Option<String>,
    ) -> Self {
        self.boosting_table_id = boosting_table_id
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        self.correct_table_id = correct_table_id
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        self
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// 火山双向流式识别通道：把二进制帧协议包装成同步传输。
///
/// 边上行 PCM 边接收服务端流式 `Partial` 中间结果；每句末帧（负序号）后服务端返回
/// 二遍精修的 `Final` 并关闭该请求流，随后由本模块退役旧连接，下一句开头按同一配置重连。
pub(super) struct VolcAsrTransport {
    /// 单线程 runtime：只用来驱动 WS 读写，不并发。
    runtime: tokio::runtime::Runtime,
    /// 建连参数：请求收尾后按同一份配置重连。
    config: VolcAsrConfig,
    /// 当前连接；两句之间为空，下一句开头再连。
    socket: Option<Socket>,
    /// 待交付给上层的本地帧（预热回执、连续定稿等）。
    pending: VecDeque<Frame>,
    /// 下一个音频帧序号。
    next_seq: i32,
    /// 下一句定稿序号（会话内从 1 单调递增）。
    next_utterance_seq: u32,
    /// 显式 `UtteranceEnd` 指定的句序号。
    pending_stop_seq: Option<u32>,
    /// 当前 WS 请求内已按 `definite: true` 定稿的分句数。
    committed_utterances: usize,
    /// 最近一次发出的中间文本，用于去重。
    last_partial: String,
    /// 上一次未定稿前是否推送过上行音频（区分静默断连与说完中断）。
    has_uncommitted_audio: bool,
    /// 上行二进制帧预分配复用缓冲区。
    frame_buf: Vec<u8>,
    /// 首帧要带的语言，来自 `SessionStart`。
    language: String,
    /// 会话级热词（来自 `SessionStart.hot_words`），注入 `corpus.context`。
    hot_words: Vec<String>,
    /// 当前是否有未收尾的请求（已发首帧、未发末帧）。
    request_open: bool,
    /// 当前连接是否已发送负序号末帧（等待收尾中，不可复发首帧）。
    socket_finalized: bool,
    /// 是否已收线。
    closed: bool,
}

impl VolcAsrTransport {
    /// 建立连接；凭据错误会在握手期暴露，不拖到首帧。
    ///
    /// # Errors
    ///
    /// 端点非法、握手失败或超时。
    pub(super) fn open(config: &VolcAsrConfig) -> Result<Self, TransportError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| TransportError::Write(format!("创建识别运行时失败：{error}")))?;
        let mut transport = Self {
            runtime,
            config: config.clone(),
            socket: None,
            pending: VecDeque::new(),
            next_seq: FIRST_AUDIO_SEQ,
            next_utterance_seq: 1,
            pending_stop_seq: None,
            committed_utterances: 0,
            last_partial: String::new(),
            has_uncommitted_audio: false,
            frame_buf: Vec::with_capacity(4096),
            language: config.language.clone(),
            hot_words: Vec::new(),
            request_open: false,
            socket_finalized: false,
            closed: false,
        };
        transport.connect()?;
        Ok(transport)
    }

    /// 按配置建连；已有连接会被替换。
    fn connect(&mut self) -> Result<(), TransportError> {
        ensure_rustls_crypto_provider();
        let mut request = self
            .config
            .endpoint
            .as_str()
            .into_client_request()
            .map_err(|error| TransportError::Write(format!("识别端点非法：{error}")))?;
        {
            let headers = request.headers_mut();
            let key = HeaderValue::from_str(&self.config.api_key)
                .map_err(|_| TransportError::Write("识别凭据含非法字符".to_owned()))?;
            headers.insert(HEADER_API_KEY, key);
            let resource = HeaderValue::from_str(&self.config.resource_id)
                .map_err(|_| TransportError::Write("识别资源标识含非法字符".to_owned()))?;
            headers.insert(HEADER_RESOURCE_ID, resource);
            let connect_id = HeaderValue::from_str(&uuid::Uuid::new_v4().to_string())
                .map_err(|_| TransportError::Write("连接标识生成失败".to_owned()))?;
            headers.insert(HEADER_CONNECT_ID, connect_id);
        }
        let connected = self
            .runtime
            .block_on(async {
                tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    axon_proxy::tokio_net::connect_websocket(request, None, false, None),
                )
                .await
            })
            .map_err(|_| TransportError::Timeout)?
            .map_err(|error| TransportError::Write(format!("识别握手失败：{error}")))?;
        self.socket = Some(connected.0);
        self.socket_finalized = false;
        Ok(())
    }

    /// 开一次识别请求：无连接或旧连接已发末帧时先收尾重连，再发首帧。
    fn begin_request(&mut self) -> Result<(), TransportError> {
        if self.socket.is_none() || self.socket_finalized {
            if self.socket_finalized {
                self.close_socket();
                self.retire_socket();
            }
            self.connect()?;
        }
        self.next_seq = FIRST_AUDIO_SEQ;
        self.committed_utterances = 0;
        self.last_partial.clear();
        let language = self.language.clone();
        self.send_full_request(&language)?;
        self.request_open = true;
        Ok(())
    }

    fn alloc_seq(&mut self) -> u32 {
        let seq = self.next_utterance_seq;
        self.next_utterance_seq = self.next_utterance_seq.saturating_add(1);
        seq
    }

    /// 退役当前连接：一次请求到此为止，下一句按需重新建连。
    fn retire_socket(&mut self) {
        self.socket = None;
        self.request_open = false;
        self.socket_finalized = false;
        self.committed_utterances = 0;
        self.last_partial.clear();
        self.has_uncommitted_audio = false;
    }

    /// 读一帧服务端消息；`Ok(None)` 表示对端正常关流。
    fn next_message(&mut self, timeout: Duration) -> Result<Option<Message>, TransportError> {
        let Some(socket) = self.socket.as_mut() else {
            return Err(TransportError::Timeout);
        };
        let runtime = &self.runtime;
        // `timeout` 的构造要用到 Tokio 定时器，必须发生在 `block_on` 内部：
        // 在实参位置构造会因缺 reactor 而 panic。
        let waited = runtime.block_on(async { tokio::time::timeout(timeout, socket.next()).await });
        match waited {
            Ok(Some(Ok(message))) => Ok(Some(message)),
            Ok(Some(Err(error))) => Err(TransportError::Read(format!("识别下行失败：{error}"))),
            Ok(None) => Ok(None),
            Err(_) => Err(TransportError::Timeout),
        }
    }

    /// 发关闭帧并丢弃连接；连接已为空时什么都不做。
    fn close_socket(&mut self) {
        if let Some(mut socket) = self.socket.take() {
            let runtime = &self.runtime;
            let _ = runtime.block_on(async {
                tokio::time::timeout(WS_CLOSE_TIMEOUT, socket.send(Message::Close(None))).await
            });
        }
    }

    /// 发送首帧：语言、音频参数、VAD 断句窗口与语料热词都在这里配置。
    fn send_full_request(&mut self, language: &str) -> Result<(), TransportError> {
        let payload = build_full_request_payload(
            language,
            self.config.end_window_ms,
            &self.hot_words,
            self.config.boosting_table_id.as_deref(),
            self.config.correct_table_id.as_deref(),
        );
        let encoded = serde_json::to_vec(&payload)
            .map_err(|error| TransportError::Write(format!("识别首帧序列化失败：{error}")))?;
        let body = gzip(&encoded)?;
        let mut frame = header(
            MT_FULL_REQUEST,
            FLAG_POSITIVE_SEQ,
            SERIALIZATION_JSON,
            COMPRESSION_GZIP,
        );
        frame.extend_from_slice(&1i32.to_be_bytes());
        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
        frame.extend_from_slice(&body);
        self.send_binary(frame)
    }

    /// 发送一片上行音频；`last` 为末帧标记。
    fn send_audio(&mut self, pcm: &[u8], last: bool) -> Result<(), TransportError> {
        // 末帧用负序号标记，与服务端约定一致。
        let seq = if last { -self.next_seq } else { self.next_seq };
        self.next_seq = self.next_seq.saturating_add(1);
        let mut buf = std::mem::take(&mut self.frame_buf);
        let res = audio_frame_into(&mut buf, pcm, seq, last);
        let send_res = match res {
            Ok(()) => self.send_binary_slice(&buf),
            Err(error) => Err(error),
        };
        self.frame_buf = buf;
        send_res
    }

    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), TransportError> {
        let Some(socket) = self.socket.as_mut() else {
            return Err(TransportError::Closed);
        };
        let runtime = &self.runtime;
        runtime
            .block_on(async {
                tokio::time::timeout(WS_SEND_TIMEOUT, socket.send(Message::Binary(bytes.into())))
                    .await
            })
            .map_err(|_| TransportError::Timeout)?
            .map_err(|error| TransportError::Write(format!("识别上行失败：{error}")))
    }

    fn send_binary_slice(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        let Some(socket) = self.socket.as_mut() else {
            return Err(TransportError::Closed);
        };
        let payload = tokio_tungstenite::tungstenite::Bytes::copy_from_slice(bytes);
        self.runtime
            .block_on(async {
                tokio::time::timeout(WS_SEND_TIMEOUT, socket.send(Message::Binary(payload))).await
            })
            .map_err(|_| TransportError::Timeout)?
            .map_err(|error| TransportError::Write(format!("识别上行失败：{error}")))
    }

    /// 解析一帧服务端消息；无事件可交付时返回 `None`。
    fn parse_server(&mut self, bytes: &[u8]) -> Result<Option<Frame>, TransportError> {
        match decode_server_packet(bytes)? {
            ParsedServerPacket::Ack | ParsedServerPacket::Ignored => Ok(None),
            ParsedServerPacket::Error(code) => {
                self.retire_socket();
                if code == ASR_WAIT_PACKET_TIMEOUT_CODE {
                    // 等包超时说明这条连接已有一段时间没有上行：退役连接，下一句开口时按需重连。
                    return Ok(None);
                }
                Ok(Some(Frame::Control(Control::Error(ErrorMsg {
                    code: format!("asr_{code}"),
                    stage: "listening".to_owned(),
                    retryable: false,
                    detail: None,
                }))))
            }
            ParsedServerPacket::Response { value, is_last } => {
                self.ingest_server_json(&value, is_last);
                Ok(self.pending.pop_front())
            }
        }
    }

    /// 消费服务端 JSON：`definite: true` 分句在流中立即定稿且保持长连；末帧按未提交残余兜底。
    pub(super) fn ingest_server_json(&mut self, value: &serde_json::Value, is_last: bool) {
        let utterances = value
            .pointer("/result/utterances")
            .and_then(serde_json::Value::as_array);
        if !is_last {
            if let Some(items) = utterances {
                for item in items.iter().skip(self.committed_utterances) {
                    if item.get("definite").and_then(serde_json::Value::as_bool) != Some(true) {
                        break;
                    }
                    self.committed_utterances += 1;
                    let text = item
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .unwrap_or_default();
                    if text.is_empty() {
                        continue;
                    }
                    let start_ms = item.get("start_time").and_then(|v| v.as_u64()).unwrap_or(0);
                    let end_ms = item
                        .get("end_time")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(start_ms);
                    let seq = self.alloc_seq();
                    self.last_partial.clear();
                    self.has_uncommitted_audio = false;
                    self.pending.push_back(Frame::Control(Control::Final(Final {
                        utterance_seq: seq,
                        text: text.to_owned(),
                        start_ms,
                        end_ms,
                        finalize_ms: end_ms,
                    })));
                }
                let partial: String = items
                    .iter()
                    .skip(self.committed_utterances)
                    .filter_map(|item| item.get("text").and_then(serde_json::Value::as_str))
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if !partial.is_empty() && partial != self.last_partial {
                    self.last_partial = partial.clone();
                    self.pending
                        .push_back(Frame::Control(Control::Partial(Partial {
                            utterance_seq: self.next_utterance_seq,
                            text: partial,
                        })));
                }
                return;
            }
            let text = result_text(value);
            if !text.is_empty() && text != self.last_partial {
                self.last_partial = text.clone();
                self.pending
                    .push_back(Frame::Control(Control::Partial(Partial {
                        utterance_seq: self.next_utterance_seq,
                        text,
                    })));
            }
            return;
        }
        let text = if let Some(items) = utterances {
            if self.committed_utterances < items.len() {
                items
                    .iter()
                    .skip(self.committed_utterances)
                    .filter_map(|item| item.get("text").and_then(serde_json::Value::as_str))
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            } else if self.committed_utterances == 0 {
                result_text(value)
            } else {
                String::new()
            }
        } else if self.committed_utterances == 0 {
            result_text(value)
        } else {
            String::new()
        };
        let (start_ms, end_ms) = utterance_span(value);
        let should_emit = !text.is_empty() || self.committed_utterances == 0;
        self.retire_socket();
        if should_emit {
            let utterance_seq = self
                .pending_stop_seq
                .take()
                .unwrap_or_else(|| self.alloc_seq());
            self.pending.push_back(Frame::Control(Control::Final(Final {
                utterance_seq,
                text,
                start_ms,
                end_ms,
                finalize_ms: end_ms,
            })));
        }
    }
}

impl HostTransport for VolcAsrTransport {
    fn send_control(&mut self, control: &Control) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        match control {
            // 建连在 `open` 完成，预热只需回执；回执由 `recv` 交付。
            Control::Warmup(warmup) => {
                self.pending.push_back(Frame::Control(Control::Warm(Warm {
                    family: warmup.family.clone(),
                    model: warmup.model.clone(),
                    rtf_p50: 0.0,
                    rss_kb: 0,
                })));
                Ok(())
            }
            Control::SessionStart(start) => {
                if !start.lang.trim().is_empty() {
                    self.language = start.lang.clone();
                }
                self.hot_words = start.hot_words.clone();
                self.next_utterance_seq = 1;
                self.pending_stop_seq = None;
                self.has_uncommitted_audio = false;
                // 会话一开始就发首帧：连接是 `open` 时建好的，中间不留空闲窗口。
                self.begin_request()
            }
            Control::UtteranceEnd(end) => {
                self.pending_stop_seq = Some(end.utterance_seq);
                self.next_utterance_seq = self
                    .next_utterance_seq
                    .max(end.utterance_seq.saturating_add(1));
                self.has_uncommitted_audio = false;
                if !self.request_open {
                    return Ok(());
                }
                self.send_audio(&[], true)?;
                // 请求已收尾，连接留给 `recv` 收结果，但不可再复发首帧。
                self.request_open = false;
                self.socket_finalized = true;
                Ok(())
            }
            Control::Cancel(cancel) => {
                self.last_partial.clear();
                self.pending_stop_seq = None;
                self.has_uncommitted_audio = false;
                if cancel.reason == "user_cancel" {
                    self.pending.clear();
                }
                // `barge` 只打断下行 TTS 播报，保留长连 ASR 温连接承接连续说话。
                Ok(())
            }
            Control::Close => {
                if self.request_open {
                    self.send_audio(&[], true).ok();
                }
                self.close_socket();
                self.closed = true;
                Ok(())
            }
            // 其余控制（问候、心跳、朗读稿、会话结束）与识别服务无关。
            _ => Ok(()),
        }
    }

    fn send_bytes(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        let pcm = decode_audio_in_slice(bytes)
            .map_err(|error| TransportError::Write(format!("管道帧非法：{error}")))?;
        if pcm.is_empty() {
            return Ok(());
        }
        // 上一句已收尾时先开新请求：无感重连服务下一轮。
        if !self.request_open {
            self.begin_request()?;
        }
        self.has_uncommitted_audio = true;
        self.send_audio(pcm, false)
    }

    fn recv(&mut self, timeout: Duration) -> Result<Frame, TransportError> {
        if let Some(frame) = self.pending.pop_front() {
            return Ok(frame);
        }
        if self.closed {
            return Err(TransportError::Closed);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(TransportError::Timeout);
            }
            let message = match self.next_message(remaining) {
                Ok(Some(message)) => message,
                Ok(None) => {
                    // 仅当有未定稿音频进行中对端断开才判中断；静默间隙断开则退役等待下轮重连。
                    if self.has_uncommitted_audio {
                        self.closed = true;
                        return Ok(Frame::Control(Control::Closed));
                    }
                    self.retire_socket();
                    return Err(TransportError::Timeout);
                }
                Err(TransportError::Timeout) => return Err(TransportError::Timeout),
                Err(error) => {
                    if !self.has_uncommitted_audio {
                        self.retire_socket();
                        return Err(TransportError::Timeout);
                    }
                    self.closed = true;
                    return Err(error);
                }
            };
            match message {
                Message::Binary(bytes) => {
                    if let Some(frame) = self.parse_server(&bytes)? {
                        return Ok(frame);
                    }
                }
                Message::Close(_) => {
                    if self.has_uncommitted_audio {
                        self.closed = true;
                        return Ok(Frame::Control(Control::Closed));
                    }
                    self.retire_socket();
                    return Err(TransportError::Timeout);
                }
                _ => {}
            }
        }
    }

    fn heartbeat_ok(&self, _now: Instant) -> bool {
        !self.closed
    }

    fn alive(&mut self) -> bool {
        !self.closed
    }

    fn terminate(&mut self) -> Option<i32> {
        None
    }

    fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        if self.request_open {
            self.send_audio(&[], true).ok();
        }
        self.close_socket();
        self.closed = true;
    }
}

#[cfg(test)]
#[path = "voice_asr_volc_tests.rs"]
mod tests;
