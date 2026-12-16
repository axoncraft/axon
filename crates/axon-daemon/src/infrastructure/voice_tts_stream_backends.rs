//! 双向流式 TTS 后端会话适配器（火山 `BidirectionalTTS` 与阿里百炼 `duplex`）。
//!
//! 统一封装建连预热、热连接复用、会话级多句推送与事件解码，供 `voice_tts_stream` 主循环零重复驱动。

use std::time::{Duration, Instant};

use axon_rustls_provider::ensure_rustls_crypto_provider;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use uuid::Uuid;

use super::super::gateway_voice_provider::VoiceTtsConfig;
use super::super::voice_pcm_resample::Resampler24kTo16k;
use super::super::voice_tts_dashscope::{
    DashscopeTtsConfig, EventKind, build_request as build_ds_request, continue_task_payload,
    finish_task_payload, parse_event_kind, run_task_payload,
};
use super::super::voice_tts_volc::{
    EVENT_CONNECTION_FAILED, EVENT_CONNECTION_STARTED, EVENT_SESSION_FAILED,
    EVENT_SESSION_FINISHED, EVENT_SESSION_STARTED, ServerFrame, VolcTtsConfig,
    build_request as build_volc_request, finish_connection_frame, finish_session_frame,
    parse_frame, start_connection_frame, start_session_frame, task_request_frame,
};
use super::{TtsSignal, wait_cancelled, wait_shutdown};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const EVENT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const FIRST_AUDIO_TIMEOUT: Duration = Duration::from_secs(5);
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);
const WS_CLOSE_TIMEOUT: Duration = Duration::from_millis(800);

async fn send_with_timeout<S>(sink: &mut S, msg: Message) -> Result<(), ()>
where
    S: futures_util::Sink<Message> + Unpin,
{
    tokio::time::timeout(WS_SEND_TIMEOUT, sink.send(msg))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

async fn close_sink_timeout(sink: &mut WsSink) {
    let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, sink.close()).await;
}

async fn close_sock_timeout(sock: &mut WsSocket) {
    let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, sock.close(None)).await;
}

type WsSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type WsSink = SplitSink<WsSocket, Message>;
type WsStream = SplitStream<WsSocket>;

pub(super) struct VolcConn {
    sink: WsSink,
    stream: WsStream,
}

pub(super) enum BackendEvent {
    Audio(Vec<u8>),
    Finished,
    Failed,
    Closed,
}

pub(super) enum ActiveTtsSession {
    Volc {
        conn: VolcConn,
        session_id: String,
    },
    Dashscope {
        sock: Box<WsSocket>,
        task_id: String,
    },
}

impl ActiveTtsSession {
    pub(super) async fn send_text(&mut self, text: &str) -> Result<(), ()> {
        match self {
            Self::Volc { conn, session_id } => {
                send_with_timeout(
                    &mut conn.sink,
                    Message::Binary(task_request_frame(session_id, text).into()),
                )
                .await
            }
            Self::Dashscope { sock, task_id } => {
                send_with_timeout(
                    &mut **sock,
                    Message::Text(continue_task_payload(task_id, text).into()),
                )
                .await
            }
        }
    }

    pub(super) async fn send_finish(&mut self) -> Result<(), ()> {
        match self {
            Self::Volc { conn, session_id } => {
                send_with_timeout(
                    &mut conn.sink,
                    Message::Binary(finish_session_frame(session_id).into()),
                )
                .await
            }
            Self::Dashscope { sock, task_id } => {
                send_with_timeout(
                    &mut **sock,
                    Message::Text(finish_task_payload(task_id).into()),
                )
                .await
            }
        }
    }

    pub(super) async fn next_event(&mut self) -> BackendEvent {
        match self {
            Self::Volc { conn, .. } => loop {
                match conn.stream.next().await {
                    Some(Ok(Message::Binary(bytes))) => match parse_frame(&bytes) {
                        ServerFrame::Audio(chunk) => return BackendEvent::Audio(chunk),
                        ServerFrame::Event(EVENT_SESSION_FINISHED) => {
                            return BackendEvent::Finished;
                        }
                        ServerFrame::Error(_)
                        | ServerFrame::Event(EVENT_SESSION_FAILED | EVENT_CONNECTION_FAILED) => {
                            return BackendEvent::Failed;
                        }
                        _ => {}
                    },
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => return BackendEvent::Closed,
                }
            },
            Self::Dashscope { sock, .. } => loop {
                match sock.next().await {
                    Some(Ok(Message::Binary(bytes))) => return BackendEvent::Audio(bytes.to_vec()),
                    Some(Ok(Message::Text(raw))) => match parse_event_kind(&raw) {
                        EventKind::Finished => return BackendEvent::Finished,
                        EventKind::Failed => return BackendEvent::Failed,
                        EventKind::Started | EventKind::Other => {}
                    },
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                        return BackendEvent::Closed;
                    }
                    Some(Ok(_)) => {}
                }
            },
        }
    }

    pub(super) async fn recycle(self, pool: &mut BackendPool, reusable: bool) {
        match self {
            Self::Volc { mut conn, .. } => {
                if reusable {
                    pool.volc_warm = Some(conn);
                } else {
                    close_sink_timeout(&mut conn.sink).await;
                }
            }
            Self::Dashscope { mut sock, .. } => {
                close_sock_timeout(&mut sock).await;
            }
        }
    }
}

pub(super) struct BackendPool {
    config: VoiceTtsConfig,
    volc_warm: Option<VolcConn>,
    ds_warm: Option<WsSocket>,
}

impl BackendPool {
    pub(super) fn new(config: VoiceTtsConfig) -> Self {
        Self {
            config,
            volc_warm: None,
            ds_warm: None,
        }
    }

    pub(super) async fn warmup(
        &mut self,
        signal_rx: &mut watch::Receiver<TtsSignal>,
    ) -> Result<u64, ()> {
        if signal_rx.borrow().shutdown {
            return Err(());
        }
        let started = Instant::now();
        let config = self.config.clone();
        match config {
            VoiceTtsConfig::Volc(cfg) => {
                let mut warm = self.volc_warm.take();
                let res = tokio::select! {
                    biased;
                    _ = wait_shutdown(signal_rx) => Err(()),
                    res = Self::ensure_volc(&cfg, &mut warm) => res,
                };
                if res.is_ok() {
                    self.volc_warm = warm;
                }
                res?;
            }
            VoiceTtsConfig::Dashscope(cfg) => {
                let mut warm = self.ds_warm.take();
                let res = tokio::select! {
                    biased;
                    _ = wait_shutdown(signal_rx) => Err(()),
                    res = Self::ensure_ds(&cfg, &mut warm) => res,
                };
                if res.is_ok() {
                    self.ds_warm = warm;
                }
                res?;
            }
        }
        Ok(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX))
    }

    pub(super) async fn open_turn(
        &mut self,
        first_text: &str,
        style: Option<&str>,
        generation: u64,
        signal_rx: &mut watch::Receiver<TtsSignal>,
    ) -> Result<ActiveTtsSession, &'static str> {
        let mut cancel_rx = signal_rx.clone();
        tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx, generation) => Err("cancelled"),
            res = self.open_turn_inner(first_text, style) => res,
        }
    }

    async fn open_turn_inner(
        &mut self,
        first_text: &str,
        style: Option<&str>,
    ) -> Result<ActiveTtsSession, &'static str> {
        let config = self.config.clone();
        for attempt in 0..2 {
            match &config {
                VoiceTtsConfig::Volc(cfg) => {
                    if Self::ensure_volc(cfg, &mut self.volc_warm).await.is_err() {
                        if attempt == 0 {
                            continue;
                        }
                        return Err("worker_unavailable");
                    }
                    let Some(mut conn) = self.volc_warm.take() else {
                        continue;
                    };
                    let session_id = Uuid::new_v4().simple().to_string();
                    let ok = send_with_timeout(
                        &mut conn.sink,
                        Message::Binary(
                            start_session_frame(&session_id, &cfg.speaker, cfg.speech_rate, style)
                                .into(),
                        ),
                    )
                    .await
                    .is_ok()
                        && await_volc_event(
                            &mut conn.stream,
                            EVENT_SESSION_STARTED,
                            EVENT_WAIT_TIMEOUT,
                        )
                        .await
                        .is_ok()
                        && send_with_timeout(
                            &mut conn.sink,
                            Message::Binary(task_request_frame(&session_id, first_text).into()),
                        )
                        .await
                        .is_ok();
                    if ok {
                        return Ok(ActiveTtsSession::Volc { conn, session_id });
                    }
                    close_sink_timeout(&mut conn.sink).await;
                }
                VoiceTtsConfig::Dashscope(cfg) => {
                    if Self::ensure_ds(cfg, &mut self.ds_warm).await.is_err() {
                        if attempt == 0 {
                            continue;
                        }
                        return Err("worker_unavailable");
                    }
                    let Some(mut sock) = self.ds_warm.take() else {
                        continue;
                    };
                    let task_id = Uuid::new_v4().simple().to_string();
                    let ok = send_with_timeout(
                        &mut sock,
                        Message::Text(run_task_payload(&task_id, cfg, style).into()),
                    )
                    .await
                    .is_ok()
                        && await_ds_started(&mut sock, EVENT_WAIT_TIMEOUT)
                            .await
                            .is_ok()
                        && send_with_timeout(
                            &mut sock,
                            Message::Text(continue_task_payload(&task_id, first_text).into()),
                        )
                        .await
                        .is_ok();
                    if ok {
                        return Ok(ActiveTtsSession::Dashscope {
                            sock: Box::new(sock),
                            task_id,
                        });
                    }
                    close_sock_timeout(&mut sock).await;
                }
            }
        }
        Err("tts_failed")
    }

    pub(super) async fn synth_cue_16k(
        &mut self,
        text: &str,
        generation: u64,
        signal_rx: &mut watch::Receiver<TtsSignal>,
    ) -> Result<Vec<u8>, ()> {
        let mut session = self
            .open_turn(text, None, generation, signal_rx)
            .await
            .map_err(|_| ())?;
        if tokio::select! {
            biased;
            _ = wait_cancelled(signal_rx, generation) => true,
            res = session.send_finish() => res.is_err(),
        } {
            session.recycle(self, false).await;
            return Err(());
        }
        let mut resampler = Resampler24kTo16k::new();
        let mut scratch = Vec::with_capacity(8192);
        let mut out = Vec::with_capacity(32_768);
        let deadline = tokio::time::Instant::now() + FIRST_AUDIO_TIMEOUT;
        let mut finished = false;
        let mut cancel_rx = signal_rx.clone();
        loop {
            let cur = *cancel_rx.borrow();
            if cur.shutdown || cur.generation != generation {
                break;
            }
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            tokio::select! {
                biased;
                _ = wait_cancelled(&mut cancel_rx, generation) => break,
                _ = tokio::time::sleep(rem) => break,
                event = session.next_event() => match event {
                    BackendEvent::Audio(chunk) => {
                        resampler.push_into(&chunk, &mut scratch);
                        out.extend_from_slice(&scratch);
                    }
                    BackendEvent::Finished => {
                        finished = true;
                        break;
                    }
                    BackendEvent::Failed | BackendEvent::Closed => break,
                }
            }
        }
        if finished {
            resampler.flush_into(&mut scratch);
            out.extend_from_slice(&scratch);
            session.recycle(self, true).await;
            Ok(out)
        } else {
            session.recycle(self, false).await;
            Err(())
        }
    }

    pub(super) async fn close(&mut self) {
        if let Some(mut conn) = self.volc_warm.take() {
            let _ = tokio::time::timeout(
                WS_CLOSE_TIMEOUT,
                conn.sink
                    .send(Message::Binary(finish_connection_frame().into())),
            )
            .await;
            close_sink_timeout(&mut conn.sink).await;
        }
        if let Some(mut sock) = self.ds_warm.take() {
            close_sock_timeout(&mut sock).await;
        }
    }

    async fn ensure_volc(cfg: &VolcTtsConfig, warm: &mut Option<VolcConn>) -> Result<(), ()> {
        if warm.is_some() {
            return Ok(());
        }
        let req = build_volc_request(cfg).map_err(|_| ())?;
        ensure_rustls_crypto_provider();
        let (socket, _) = tokio::time::timeout(
            CONNECT_TIMEOUT,
            axon_proxy::tokio_net::connect_websocket(req, None, false, None),
        )
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
        let (mut sink, mut stream) = socket.split();
        send_with_timeout(&mut sink, Message::Binary(start_connection_frame().into())).await?;
        await_volc_event(&mut stream, EVENT_CONNECTION_STARTED, EVENT_WAIT_TIMEOUT).await?;
        *warm = Some(VolcConn { sink, stream });
        Ok(())
    }

    async fn ensure_ds(cfg: &DashscopeTtsConfig, warm: &mut Option<WsSocket>) -> Result<(), ()> {
        if warm.is_some() {
            return Ok(());
        }
        let req = build_ds_request(cfg).map_err(|_| ())?;
        ensure_rustls_crypto_provider();
        let (socket, _) = tokio::time::timeout(
            CONNECT_TIMEOUT,
            axon_proxy::tokio_net::connect_websocket(req, None, false, None),
        )
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
        *warm = Some(socket);
        Ok(())
    }
}

async fn await_volc_event(
    stream: &mut WsStream,
    expected: i32,
    timeout: Duration,
) -> Result<(), ()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            return Err(());
        }
        match tokio::time::timeout(rem, stream.next()).await {
            Ok(Some(Ok(Message::Binary(bytes)))) => match parse_frame(&bytes) {
                ServerFrame::Event(ev) if ev == expected => return Ok(()),
                ServerFrame::Error(_)
                | ServerFrame::Event(EVENT_CONNECTION_FAILED | EVENT_SESSION_FAILED) => {
                    return Err(());
                }
                _ => {}
            },
            Ok(Some(Ok(_))) => {}
            _ => return Err(()),
        }
    }
}

async fn await_ds_started(socket: &mut WsSocket, timeout: Duration) -> Result<(), ()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            return Err(());
        }
        match tokio::time::timeout(rem, socket.next()).await {
            Ok(Some(Ok(Message::Text(raw)))) => match parse_event_kind(&raw) {
                EventKind::Started => return Ok(()),
                EventKind::Failed => return Err(()),
                EventKind::Finished | EventKind::Other => {}
            },
            Ok(Some(Ok(Message::Close(_))) | Some(Err(_)) | None) | Err(_) => return Err(()),
            Ok(Some(Ok(_))) => {}
        }
    }
}
