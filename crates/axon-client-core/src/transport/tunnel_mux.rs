//! 穿透会话的多路复用收发调度、流状态机及 UDP 入站分流。

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axon_tunnel_protocol::{
    DatagramCipherState, FlowControlWindow, FrameKind, MuxFrame, NoiseTransport, PriorityScheduler,
    RelayControlMessage, StreamHttpResponseHead, StreamKind, StreamOpenRequest, StreamPriority,
    WS_FLAG_BINARY, WS_FLAG_FIN, decode_relay_data_frame, encode_relay_data_frame,
};
use futures_util::SinkExt as _;
use futures_util::stream::{SplitSink, SplitStream};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use super::TransportError;
use super::tunnel_client::{
    ClientCommand, TunnelLinkMode, TunnelLinkStatus, closed_transport_err, update_status_mode,
};
use super::tunnel_handshake::RelayWs;
use super::tunnel_p2p::{reply_path_ack, send_path_probes};
use super::tunnel_websocket::{
    TunnelWebSocketReceiver, TunnelWebSocketSender, TunnelWebSocketStream, TunnelWsFrame,
};

const MAX_WS_REASSEMBLY_BYTES: usize = 16 * 1024 * 1024;
const MAX_PENDING_HTTP_BODY_BYTES: usize = 64 * 1024 * 1024;

pub(super) struct PendingHttpStream {
    pub head: Option<StreamHttpResponseHead>,
    pub body: Vec<u8>,
    pub reply: oneshot::Sender<Result<(u16, String), TransportError>>,
}

pub(super) enum OpenWsState {
    AwaitingHead {
        path: String,
        kind: StreamKind,
        priority: StreamPriority,
        reply: oneshot::Sender<Result<TunnelWebSocketStream, TransportError>>,
        cmd_tx: mpsc::UnboundedSender<ClientCommand>,
    },
    Established {
        tx: mpsc::Sender<TunnelWsFrame>,
        priority: StreamPriority,
        reassembly: Vec<u8>,
        reassembly_binary: Option<bool>,
    },
}

impl OpenWsState {
    fn priority(&self) -> StreamPriority {
        match self {
            Self::AwaitingHead { priority, .. } | Self::Established { priority, .. } => *priority,
        }
    }
}

pub(super) struct ActiveTunnelSession {
    pub session_id: String,
    pub relay_url: String,
    pub ws_tx: SplitSink<RelayWs, WsMessage>,
    pub ws_rx: SplitStream<RelayWs>,
    pub noise: NoiseTransport,
    pub dgram_tx: DatagramCipherState,
    pub dgram_rx: DatagramCipherState,
    pub udp_socket: Option<Arc<UdpSocket>>,
    pub active_p2p_peer: Option<SocketAddr>,
    pub last_p2p_rx: Option<Instant>,
    pub probe_sent_at: Option<Instant>,
    pub scheduler: PriorityScheduler,
    pub pending_send: HashMap<u32, VecDeque<MuxFrame>>,
    pub pending_http: HashMap<u32, PendingHttpStream>,
    pub open_ws: HashMap<u32, OpenWsState>,
    pub recv_windows: HashMap<u32, FlowControlWindow>,
    pub next_stream_id: u32,
}

pub(super) fn enqueue_command(
    session: &mut ActiveTunnelSession,
    cmd: ClientCommand,
    cmd_tx: &mpsc::UnboundedSender<ClientCommand>,
) -> Result<(), String> {
    match cmd {
        ClientCommand::EnsureConnected { reply } => {
            let _ = reply.send(Ok(()));
        }
        ClientCommand::OpenHttp {
            method,
            path,
            token,
            content_type,
            body,
            reply,
        } => {
            let stream_id = alloc_stream_id(session);
            let headers =
                build_request_headers(token.as_deref(), content_type.as_deref(), body.is_some());
            let open = MuxFrame::open_stream(
                stream_id,
                &StreamOpenRequest {
                    kind: StreamKind::Http,
                    method,
                    path,
                    headers,
                },
            )
            .map_err(|e| e.to_string())?;
            let priority = open.priority;
            session.scheduler.register_stream(stream_id);
            session
                .recv_windows
                .insert(stream_id, FlowControlWindow::default());
            enqueue_or_buffer(session, open);
            if let Some(bytes) = body
                && !bytes.is_empty()
            {
                for chunk in MuxFrame::chunk_stream_data(stream_id, priority, 0, &bytes) {
                    enqueue_or_buffer(session, chunk);
                }
            }
            enqueue_or_buffer(
                session,
                MuxFrame {
                    kind: FrameKind::StreamClose,
                    priority,
                    flags: 0,
                    stream_id,
                    payload: Vec::new(),
                },
            );
            session.pending_http.insert(
                stream_id,
                PendingHttpStream {
                    head: None,
                    body: Vec::new(),
                    reply,
                },
            );
        }
        ClientCommand::OpenWs {
            kind,
            path,
            token,
            reply,
        } => {
            let stream_id = alloc_stream_id(session);
            let headers = build_request_headers(token.as_deref(), None, false);
            let open = MuxFrame::open_stream(
                stream_id,
                &StreamOpenRequest {
                    kind,
                    method: "GET".to_owned(),
                    path: path.clone(),
                    headers,
                },
            )
            .map_err(|e| e.to_string())?;
            let priority = open.priority;
            session.scheduler.register_stream(stream_id);
            session
                .recv_windows
                .insert(stream_id, FlowControlWindow::default());
            enqueue_or_buffer(session, open);
            session.open_ws.insert(
                stream_id,
                OpenWsState::AwaitingHead {
                    path,
                    kind,
                    priority,
                    reply,
                    cmd_tx: cmd_tx.clone(),
                },
            );
        }
        ClientCommand::SendWsData {
            stream_id,
            flags,
            data,
        } => {
            if let Some(priority) = session.open_ws.get(&stream_id).map(OpenWsState::priority) {
                let is_binary = (flags & WS_FLAG_BINARY) != 0;
                for frame in MuxFrame::chunk_ws_message(stream_id, priority, is_binary, &data) {
                    enqueue_or_buffer(session, frame);
                }
            }
        }
        ClientCommand::CloseStream { stream_id } => {
            let priority = session
                .open_ws
                .remove(&stream_id)
                .map_or(StreamPriority::Interactive, |state| state.priority());
            session.recv_windows.remove(&stream_id);
            enqueue_or_buffer(
                session,
                MuxFrame {
                    kind: FrameKind::StreamClose,
                    priority,
                    flags: 0,
                    stream_id,
                    payload: Vec::new(),
                },
            );
        }
        ClientCommand::Shutdown => {}
    }
    Ok(())
}

fn alloc_stream_id(session: &mut ActiveTunnelSession) -> u32 {
    let id = session.next_stream_id;
    session.next_stream_id = session.next_stream_id.wrapping_add(2).max(1);
    id
}

fn build_request_headers(
    token: Option<&str>,
    content_type: Option<&str>,
    has_body: bool,
) -> Vec<(String, String)> {
    let client = crate::identity::client_identity();
    let user_agent = format!("axon-{}/{}", client.client_name, env!("CARGO_PKG_VERSION"));
    let mut headers = vec![
        ("accept".to_owned(), "application/json".to_owned()),
        ("user-agent".to_owned(), user_agent),
    ];
    // 调用方显式声明的类型优先：附件上传是 multipart/form-data，写死 JSON 会让
    // 网关按错误的段边界解析请求体。缺省仍按 JSON 处理，保持既有动词不变。
    if let Some(value) = content_type {
        headers.push(("content-type".to_owned(), value.to_owned()));
    } else if has_body {
        headers.push(("content-type".to_owned(), "application/json".to_owned()));
    }
    if let Some(secret) = token.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(("authorization".to_owned(), format!("Bearer {secret}")));
    }
    headers
}

fn enqueue_or_buffer(session: &mut ActiveTunnelSession, frame: MuxFrame) {
    let stream_id = frame.stream_id;
    let has_pending = session
        .pending_send
        .get(&stream_id)
        .is_some_and(|queue| !queue.is_empty());
    if frame.priority != StreamPriority::Control && has_pending {
        session
            .pending_send
            .entry(stream_id)
            .or_default()
            .push_back(frame);
        return;
    }
    if session.scheduler.enqueue(frame.clone()).is_err()
        && frame.priority != StreamPriority::Control
    {
        session
            .pending_send
            .entry(stream_id)
            .or_default()
            .push_back(frame);
    }
}

fn drain_pending_send(session: &mut ActiveTunnelSession) {
    let mut keys: Vec<u32> = session.pending_send.keys().copied().collect();
    keys.sort_unstable();
    for stream_id in keys {
        let Some(queue) = session.pending_send.get_mut(&stream_id) else {
            continue;
        };
        while let Some(front) = queue.pop_front() {
            if session.scheduler.enqueue(front.clone()).is_err() {
                queue.push_front(front);
                break;
            }
        }
        if queue.is_empty() {
            session.pending_send.remove(&stream_id);
        }
    }
}

pub(super) fn prune_timed_out_http(session: &mut ActiveTunnelSession) {
    let closed_ids: Vec<u32> = session
        .pending_http
        .iter()
        .filter_map(|(id, pending)| pending.reply.is_closed().then_some(*id))
        .collect();
    for stream_id in closed_ids {
        session.pending_http.remove(&stream_id);
        session.recv_windows.remove(&stream_id);
        session.pending_send.remove(&stream_id);
        session.scheduler.remove_stream(stream_id);
        let _ = session.scheduler.enqueue(MuxFrame {
            kind: FrameKind::StreamReset,
            priority: StreamPriority::Control,
            flags: 0,
            stream_id,
            payload: Vec::new(),
        });
    }
}

pub(super) async fn flush_outbound(session: &mut ActiveTunnelSession) -> Result<(), String> {
    drain_pending_send(session);
    while let Some(frame) = session.scheduler.pop_next() {
        if matches!(frame.kind, FrameKind::StreamClose | FrameKind::StreamReset)
            && session
                .pending_send
                .get(&frame.stream_id)
                .is_none_or(VecDeque::is_empty)
        {
            session.scheduler.remove_stream(frame.stream_id);
        }
        let encoded = frame.encode().map_err(|e| e.to_string())?;
        // 仅高优先级实时语音 StreamData 走 UDP P2P，其余全部走有序加密 Relay 防止乱序/丢包。
        if frame.kind == FrameKind::StreamData
            && frame.priority == StreamPriority::Voice
            && encoded.len() <= 1200
            && let (Some(sock), Some(peer)) = (session.udp_socket.as_ref(), session.active_p2p_peer)
        {
            let dgram = session
                .dgram_tx
                .seal_datagram(&encoded)
                .map_err(|e| e.to_string())?;
            if sock.send_to(&dgram, peer).await.is_ok() {
                drain_pending_send(session);
                continue;
            }
        }
        let ct = session
            .noise
            .tx
            .encrypt_with_ad(&[], &encoded)
            .map_err(|e| format!("加密出站隧道帧失败：{e}"))?;
        let wire = encode_relay_data_frame(&session.session_id, &ct)
            .map_err(|e| format!("封装中继数据帧失败：{e}"))?;
        session
            .ws_tx
            .send(WsMessage::Binary(wire.into()))
            .await
            .map_err(|e| format!("发送中继数据帧失败：{e}"))?;
        drain_pending_send(session);
    }
    Ok(())
}

pub(super) async fn handle_relay_inbound(
    session: &mut ActiveTunnelSession,
    msg: Option<Result<WsMessage, tokio_tungstenite::tungstenite::Error>>,
) -> Result<(), String> {
    match msg {
        Some(Ok(WsMessage::Binary(raw))) => {
            let (sid, ct) = decode_relay_data_frame(&raw).map_err(|e| e.to_string())?;
            if sid != session.session_id {
                return Ok(());
            }
            let plain = session
                .noise
                .rx
                .decrypt_with_ad(&[], ct)
                .map_err(|e| format!("解密入站隧道载荷失败：{e}"))?;
            let frame = MuxFrame::decode(&plain).map_err(|e| format!("解码 Mux 帧失败：{e}"))?;
            dispatch_inbound_mux(session, frame);
            Ok(())
        }
        Some(Ok(WsMessage::Text(text))) => {
            if let Ok(ctrl) = serde_json::from_str::<RelayControlMessage>(&text) {
                match ctrl {
                    RelayControlMessage::IceCandidate {
                        session_id,
                        candidates,
                    } if session_id == session.session_id => {
                        if let Some(sock) = session.udp_socket.as_ref()
                            && let Some(sent_at) = send_path_probes(
                                sock,
                                &mut session.dgram_tx,
                                &candidates,
                                &session.session_id,
                            )
                            .await
                        {
                            session.probe_sent_at = Some(sent_at);
                        }
                    }
                    RelayControlMessage::PeerDisconnect { session_id, reason }
                        if session_id == session.session_id =>
                    {
                        return Err(reason);
                    }
                    RelayControlMessage::RelayError { message, .. } => return Err(message),
                    _ => {}
                }
            }
            Ok(())
        }
        Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_) | WsMessage::Frame(_))) => Ok(()),
        Some(Ok(WsMessage::Close(_))) | None => Err("中继连接已关闭".to_owned()),
        Some(Err(e)) => Err(format!("中继连接读取异常：{e}")),
    }
}

pub(super) async fn handle_udp_inbound(
    session: &mut ActiveTunnelSession,
    udp_res: std::io::Result<(usize, SocketAddr)>,
    udp_buf: &[u8],
    status_tx: &watch::Sender<TunnelLinkStatus>,
) {
    let Ok((len, peer)) = udp_res else {
        return;
    };
    let Ok(plain) = session.dgram_rx.open_datagram(&udp_buf[..len]) else {
        return;
    };
    let Ok(frame) = MuxFrame::decode(&plain) else {
        return;
    };
    session.active_p2p_peer = Some(peer);
    session.last_p2p_rx = Some(Instant::now());
    if frame.kind == FrameKind::PathSwitch {
        if let Some(sock) = session.udp_socket.as_ref() {
            reply_path_ack(sock, &mut session.dgram_tx, peer, frame.payload).await;
        }
        return;
    }
    if frame.kind == FrameKind::PathAck {
        let rtt_ms = session
            .probe_sent_at
            .map(|t| u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX));
        update_status_mode(
            status_tx,
            TunnelLinkMode::P2p,
            Some(session.relay_url.clone()),
            Some(peer.to_string()),
            rtt_ms,
        );
        return;
    }
    if frame.kind == FrameKind::StreamData && frame.priority == StreamPriority::Voice {
        dispatch_inbound_mux(session, frame);
    }
}

fn dispatch_inbound_mux(session: &mut ActiveTunnelSession, frame: MuxFrame) {
    let stream_id = frame.stream_id;
    match frame.kind {
        FrameKind::WindowUpdate => {
            if let Ok(delta) = frame.parse_window_update() {
                session.scheduler.credit_stream(stream_id, delta);
                drain_pending_send(session);
            }
        }
        FrameKind::Ping => {
            let _ = session.scheduler.enqueue(MuxFrame {
                kind: FrameKind::Pong,
                priority: StreamPriority::Control,
                flags: 0,
                stream_id: 0,
                payload: frame.payload,
            });
        }
        FrameKind::OpenStream => dispatch_open_stream(session, stream_id, &frame.payload),
        FrameKind::StreamData => {
            let len = frame.payload.len();
            if let Some(pending) = session.pending_http.get_mut(&stream_id) {
                if pending.body.len().saturating_add(len) > MAX_PENDING_HTTP_BODY_BYTES {
                    if let Some(removed) = session.pending_http.remove(&stream_id) {
                        let _ = removed
                            .reply
                            .send(Err(closed_transport_err("隧道 HTTP 响应体超过上限")));
                    }
                    session.recv_windows.remove(&stream_id);
                    session.pending_send.remove(&stream_id);
                    session.scheduler.remove_stream(stream_id);
                    let _ = session.scheduler.enqueue(MuxFrame {
                        kind: FrameKind::StreamReset,
                        priority: StreamPriority::Control,
                        flags: 0,
                        stream_id,
                        payload: Vec::new(),
                    });
                    return;
                }
                pending.body.extend_from_slice(&frame.payload);
            } else if let Some(OpenWsState::Established {
                tx,
                reassembly,
                reassembly_binary,
                ..
            }) = session.open_ws.get_mut(&stream_id)
            {
                let is_binary = (frame.flags & WS_FLAG_BINARY) != 0;
                if let Some(expected_bin) = *reassembly_binary
                    && expected_bin != is_binary
                {
                    reset_ws_stream(session, stream_id);
                    return;
                }
                *reassembly_binary = Some(is_binary);
                if reassembly.len().saturating_add(len) > MAX_WS_REASSEMBLY_BYTES {
                    reset_ws_stream(session, stream_id);
                    return;
                }
                reassembly.extend_from_slice(&frame.payload);
                if (frame.flags & WS_FLAG_FIN) != 0 {
                    let assembled = std::mem::take(reassembly);
                    let msg_binary = reassembly_binary.take().unwrap_or(is_binary);
                    let item = if msg_binary {
                        TunnelWsFrame::Binary(assembled)
                    } else {
                        let Ok(text) = String::from_utf8(assembled) else {
                            reset_ws_stream(session, stream_id);
                            return;
                        };
                        TunnelWsFrame::Text(text)
                    };
                    if tx.try_send(item).is_err() {
                        reset_ws_stream(session, stream_id);
                        return;
                    }
                }
            }
            if let Some(win) = session.recv_windows.get_mut(&stream_id)
                && let Some(delta) = win.record_recv_consumed(len)
            {
                let _ = session
                    .scheduler
                    .enqueue(MuxFrame::window_update(stream_id, delta));
            }
        }
        FrameKind::StreamClose => dispatch_stream_close(session, stream_id),
        FrameKind::StreamReset => dispatch_stream_reset(session, stream_id),
        FrameKind::Pong | FrameKind::PathSwitch | FrameKind::PathAck => {}
    }
}

fn reset_ws_stream(session: &mut ActiveTunnelSession, stream_id: u32) {
    if let Some(OpenWsState::Established { tx, .. }) = session.open_ws.remove(&stream_id) {
        let _ = tx.try_send(TunnelWsFrame::Closed);
    }
    session.recv_windows.remove(&stream_id);
    session.pending_send.remove(&stream_id);
    session.scheduler.remove_stream(stream_id);
    let _ = session.scheduler.enqueue(MuxFrame {
        kind: FrameKind::StreamReset,
        priority: StreamPriority::Control,
        flags: 0,
        stream_id,
        payload: Vec::new(),
    });
}

fn dispatch_open_stream(session: &mut ActiveTunnelSession, stream_id: u32, payload: &[u8]) {
    let Ok(head) = serde_json::from_slice::<StreamHttpResponseHead>(payload) else {
        if let Some(pending) = session.pending_http.remove(&stream_id) {
            let _ = pending
                .reply
                .send(Err(closed_transport_err("隧道 HTTP 响应头无法解析")));
        }
        if let Some(OpenWsState::AwaitingHead { reply, .. }) = session.open_ws.remove(&stream_id) {
            let _ = reply.send(Err(closed_transport_err("隧道 WebSocket 应答头无法解析")));
        }
        return;
    };
    if let Some(pending) = session.pending_http.get_mut(&stream_id) {
        pending.head = Some(head);
        return;
    }
    if let Some(OpenWsState::AwaitingHead {
        path,
        kind,
        priority,
        reply,
        cmd_tx,
    }) = session.open_ws.remove(&stream_id)
    {
        if head.status == 101 {
            let (in_tx, in_rx) = mpsc::channel(256);
            session.open_ws.insert(
                stream_id,
                OpenWsState::Established {
                    tx: in_tx,
                    priority,
                    reassembly: Vec::new(),
                    reassembly_binary: None,
                },
            );
            let _ = reply.send(Ok(TunnelWebSocketStream::new(
                TunnelWebSocketSender { stream_id, cmd_tx },
                TunnelWebSocketReceiver { inbound_rx: in_rx },
            )));
        } else {
            let subject = if kind == StreamKind::Voice {
                "语音连接"
            } else {
                "会话事件流"
            };
            let msg = match head.status {
                401 | 403 => format!("{subject}拒绝访问：网关凭据缺失或不匹配"),
                404 => format!("隧道 WebSocket 路径不存在：{path}"),
                code => format!("{subject}握手失败：HTTP {code}"),
            };
            let _ = reply.send(Err(closed_transport_err(&msg)));
        }
    }
}

fn dispatch_stream_close(session: &mut ActiveTunnelSession, stream_id: u32) {
    session.recv_windows.remove(&stream_id);
    session.pending_send.remove(&stream_id);
    session.scheduler.remove_stream(stream_id);
    if let Some(pending) = session.pending_http.remove(&stream_id) {
        let status = pending.head.map_or(502, |h| h.status);
        let text = String::from_utf8_lossy(&pending.body).into_owned();
        let _ = pending.reply.send(Ok((status, text)));
        return;
    }
    if let Some(state) = session.open_ws.remove(&stream_id) {
        match state {
            OpenWsState::AwaitingHead { reply, .. } => {
                let _ = reply.send(Err(closed_transport_err("隧道 WebSocket 流已关闭")));
            }
            OpenWsState::Established { tx, .. } => {
                let _ = tx.try_send(TunnelWsFrame::Closed);
            }
        }
    }
}

fn dispatch_stream_reset(session: &mut ActiveTunnelSession, stream_id: u32) {
    session.recv_windows.remove(&stream_id);
    session.pending_send.remove(&stream_id);
    session.scheduler.remove_stream(stream_id);
    if let Some(pending) = session.pending_http.remove(&stream_id) {
        let _ = pending
            .reply
            .send(Err(closed_transport_err("隧道宿主机重设了请求流")));
    }
    if let Some(state) = session.open_ws.remove(&stream_id) {
        match state {
            OpenWsState::AwaitingHead { reply, .. } => {
                let _ = reply.send(Err(closed_transport_err("隧道宿主机拒绝了 WebSocket 握手")));
            }
            OpenWsState::Established { tx, .. } => {
                let _ = tx.try_send(TunnelWsFrame::Closed);
            }
        }
    }
}
