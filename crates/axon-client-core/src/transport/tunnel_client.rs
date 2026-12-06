//! 客户端加密穿透传输实现：对外门面、专用后台运行时与会话驱动主循环。

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock, mpsc as std_mpsc};
use std::time::Duration;

use axon_tunnel_protocol::{StreamKind, decode_public_key_b64, short_fingerprint_of_public_key};
use futures_util::StreamExt as _;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot, watch};

use super::tunnel_handshake::connect_tunnel_session;
use super::tunnel_mux::{
    ActiveTunnelSession, OpenWsState, enqueue_command, flush_outbound, handle_relay_inbound,
    handle_udp_inbound, prune_timed_out_http,
};
use super::tunnel_p2p::send_path_probes;
use super::tunnel_websocket::{TunnelWebSocketStream, TunnelWsFrame};
use super::{GatewayTransport, TransportError};

const P2P_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const P2P_LIVENESS_TIMEOUT: Duration = Duration::from_secs(35);

/// 穿透客户端建连配置。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TunnelClientConfig {
    /// 宿主机静态 X25519 公钥（标准 Base64，32 字节）。
    pub host_public_key: String,
    /// 宿主机公钥 SHA-256 指纹（TOFU 校验依据，形如 `sha256:...`）。
    pub host_fingerprint: String,
    /// 中继 WebSocket 地址列表。
    pub relay_urls: Vec<String>,
    /// 是否并行启用 UDP P2P 打洞升级。
    pub p2p_enabled: bool,
    /// 可选 UDP 反射器地址（`host:port`）。
    pub udp_reflect_addr: Option<String>,
}

/// 穿透链路当前承载模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunnelLinkMode {
    /// 正在建立 Relay 或 Noise 会话。
    Connecting,
    /// 经 Relay 端到端加密转发中。
    Relay,
    /// 已通过 UDP P2P 握手验证，控制与实时语音帧走直连数据报。
    P2p,
    /// 未连接或已断开。
    Disconnected,
}

/// 穿透链路运行态观测快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelLinkStatus {
    /// 当前链路模式。
    pub mode: TunnelLinkMode,
    /// 当前活跃的中继 WebSocket 地址。
    pub active_relay_url: Option<String>,
    /// 已建立双向认证的 P2P 对端 UDP 地址。
    pub p2p_peer: Option<String>,
    /// 最近测得的 P2P 往返延迟（毫秒）。
    pub rtt_ms: Option<u64>,
    /// 宿主机公钥短指纹（16 位十六进制）。
    pub host_short_fingerprint: String,
}

pub(super) enum ClientCommand {
    EnsureConnected {
        reply: oneshot::Sender<Result<(), TransportError>>,
    },
    OpenHttp {
        method: String,
        path: String,
        token: Option<String>,
        content_type: Option<String>,
        body: Option<Vec<u8>>,
        reply: oneshot::Sender<Result<(u16, String), TransportError>>,
    },
    OpenWs {
        kind: StreamKind,
        path: String,
        token: Option<String>,
        reply: oneshot::Sender<Result<TunnelWebSocketStream, TransportError>>,
    },
    SendWsData {
        stream_id: u32,
        flags: u8,
        data: Vec<u8>,
    },
    CloseStream {
        stream_id: u32,
    },
    Shutdown,
}

/// 零配置穿透网关传输客户端，实现 [`GatewayTransport`] 并复用单条加密隧道承载 HTTP/WS。
pub struct TunnelTransport {
    cmd_tx: mpsc::UnboundedSender<ClientCommand>,
    status_rx: watch::Receiver<TunnelLinkStatus>,
}

impl TunnelTransport {
    /// 创建并启动后台穿透传输任务（首次请求或调用 [`Self::connect_blocking`] 时按需握手）。
    #[must_use]
    pub fn new(config: TunnelClientConfig) -> Self {
        let short_fp = decode_public_key_b64(&config.host_public_key)
            .map(|pk| short_fingerprint_of_public_key(&pk))
            .unwrap_or_else(|_| "invalid".to_owned());
        let initial = TunnelLinkStatus {
            mode: TunnelLinkMode::Disconnected,
            active_relay_url: None,
            p2p_peer: None,
            rtt_ms: None,
            host_short_fingerprint: short_fp,
        };
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (status_tx, status_rx) = watch::channel(initial);
        let loop_cmd_tx = cmd_tx.clone();
        if let Ok(rt) = tunnel_runtime() {
            rt.spawn(async move {
                driver_loop(config, loop_cmd_tx, cmd_rx, status_tx).await;
            });
        }
        Self { cmd_tx, status_rx }
    }

    /// 读取当前穿透链路观测快照。
    #[must_use]
    pub fn link_status(&self) -> TunnelLinkStatus {
        self.status_rx.borrow().clone()
    }

    /// 主动完成一次中继握手与 Noise_IK 建连，失败立即返回分类错误。
    ///
    /// # Errors
    ///
    /// 指纹不匹配、中继不可达、宿主离线或超时时返回 [`TransportError`]。
    pub async fn ensure_connected(&self, timeout: Duration) -> Result<(), TransportError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::EnsureConnected { reply: tx })
            .map_err(|_| closed_transport_err("穿透传输后台任务未运行"))?;
        await_reply(rx, timeout).await
    }

    /// 在同步上下文中建立穿透连接（不阻塞调用方所在 Tokio 线程）。
    ///
    /// # Errors
    ///
    /// 同 [`Self::ensure_connected`]。
    pub fn connect_blocking(&self, timeout: Duration) -> Result<(), TransportError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::EnsureConnected { reply: reply_tx })
            .map_err(|_| closed_transport_err("穿透传输后台任务未运行"))?;
        block_on_oneshot(reply_rx, timeout)
    }

    /// 异步执行一次经隧道加密承载的 HTTP 请求。
    ///
    /// # Errors
    ///
    /// 握手失败、TOFU 拒绝、逻辑流被重设或超时时返回 [`TransportError`]。
    pub async fn request_async(
        &self,
        method: &str,
        url_or_path: &str,
        token: Option<&str>,
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let path = extract_tunnel_path(url_or_path).to_owned();
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::OpenHttp {
                method: method.to_owned(),
                path,
                token: token.map(str::to_owned),
                content_type: None,
                body,
                reply: tx,
            })
            .map_err(|_| closed_transport_err("穿透传输后台任务已停止"))?;
        await_reply(rx, timeout).await
    }

    /// 异步打开一条经隧道多路复用的 WebSocket 逻辑流（例如 `/gateway/v1/ws`）。
    ///
    /// # Errors
    ///
    /// 握手失败、网关返回非 101 状态码或超时时返回 [`TransportError`]。
    pub async fn open_websocket(
        &self,
        path: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<TunnelWebSocketStream, TransportError> {
        self.open_websocket_as(StreamKind::WebSocket, path, token, timeout)
            .await
    }

    /// 异步打开一条经隧道多路复用的实时语音 WebSocket 逻辑流。
    ///
    /// # Errors
    ///
    /// 握手失败、网关返回非 101 状态码或超时时返回 [`TransportError`]。
    pub async fn open_voice_websocket(
        &self,
        path: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<TunnelWebSocketStream, TransportError> {
        self.open_websocket_as(StreamKind::Voice, path, token, timeout)
            .await
    }

    async fn open_websocket_as(
        &self,
        kind: StreamKind,
        path: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<TunnelWebSocketStream, TransportError> {
        let normalized_path = extract_tunnel_path(path).to_owned();
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::OpenWs {
                kind,
                path: normalized_path,
                token: token.map(str::to_owned),
                reply: tx,
            })
            .map_err(|_| closed_transport_err("穿透传输后台任务已停止"))?;
        await_reply(rx, timeout).await
    }

    fn blocking_http(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        content_type: Option<&str>,
        body: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let path = extract_tunnel_path(url).to_owned();
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::OpenHttp {
                method: method.to_owned(),
                path,
                token: token.map(str::to_owned),
                content_type: content_type.map(str::to_owned),
                body: body.map(<[u8]>::to_vec),
                reply: tx,
            })
            .map_err(|_| closed_transport_err("穿透传输后台任务已停止"))?;
        block_on_oneshot(rx, timeout)
    }
}

impl Drop for TunnelTransport {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(ClientCommand::Shutdown);
    }
}

impl GatewayTransport for TunnelTransport {
    fn kind(&self) -> &'static str {
        "tunnel"
    }

    fn get(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        self.blocking_http("GET", url, token, None, None, timeout)
    }

    fn post_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        self.blocking_http(
            "POST",
            url,
            token,
            Some("application/json"),
            Some(body.as_bytes()),
            timeout,
        )
    }

    fn put_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        self.blocking_http(
            "PUT",
            url,
            token,
            Some("application/json"),
            Some(body.as_bytes()),
            timeout,
        )
    }

    fn patch_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        self.blocking_http(
            "PATCH",
            url,
            token,
            Some("application/json"),
            Some(body.as_bytes()),
            timeout,
        )
    }

    fn delete(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        self.blocking_http("DELETE", url, token, None, None, timeout)
    }

    fn post_bytes(
        &self,
        url: &str,
        token: Option<&str>,
        content_type: &str,
        body: &[u8],
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        self.blocking_http("POST", url, token, Some(content_type), Some(body), timeout)
    }
}

fn tunnel_runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    static BUILT: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("axon-tunnel-client")
                .enable_io()
                .enable_time()
                .build()
                .map_err(|e| format!("初始化穿透客户端运行时失败：{e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

async fn await_reply<T>(
    rx: oneshot::Receiver<Result<T, TransportError>>,
    timeout: Duration,
) -> Result<T, TransportError> {
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(inner)) => inner,
        Ok(Err(_)) => Err(closed_transport_err("隧道会话在应答前已断开")),
        Err(_) => Err(TransportError::Timeout {
            connect_phase: false,
            message: "隧道请求超时，请检查中继或宿主机是否在线".to_owned(),
        }),
    }
}

fn block_on_oneshot<T: Send + 'static>(
    rx: oneshot::Receiver<Result<T, TransportError>>,
    timeout: Duration,
) -> Result<T, TransportError> {
    let (sync_tx, sync_rx) = std_mpsc::sync_channel(1);
    let Ok(rt) = tunnel_runtime() else {
        return Err(closed_transport_err("穿透运行时不可用"));
    };
    rt.spawn(async move {
        let outcome = match rx.await {
            Ok(res) => res,
            Err(_) => Err(closed_transport_err("隧道会话在应答前已断开")),
        };
        let _ = sync_tx.send(outcome);
    });
    match sync_rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(std_mpsc::RecvTimeoutError::Timeout) => Err(TransportError::Timeout {
            connect_phase: false,
            message: "隧道请求超时，请检查中继或宿主机是否在线".to_owned(),
        }),
        Err(std_mpsc::RecvTimeoutError::Disconnected) => {
            Err(closed_transport_err("隧道等待通道意外关闭"))
        }
    }
}

pub(super) fn closed_transport_err(msg: &str) -> TransportError {
    TransportError::Unreachable {
        certificate: false,
        message: msg.to_owned(),
    }
}

fn extract_tunnel_path(url: &str) -> &str {
    if let Some(rest) = url.strip_prefix(crate::connection::endpoint::TUNNEL_SCHEME_PREFIX) {
        rest.find('/').map_or("/", |idx| &rest[idx..])
    } else if url.starts_with('/') {
        url
    } else {
        "/"
    }
}

async fn driver_loop(
    config: TunnelClientConfig,
    cmd_tx: mpsc::UnboundedSender<ClientCommand>,
    mut cmd_rx: mpsc::UnboundedReceiver<ClientCommand>,
    status_tx: watch::Sender<TunnelLinkStatus>,
) {
    let mut active: Option<ActiveTunnelSession> = None;
    let mut p2p_keepalive = tokio::time::interval(P2P_KEEPALIVE_INTERVAL);
    p2p_keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut udp_buf = [0_u8; 65_536];

    loop {
        let Some(session) = active.as_mut() else {
            let Some(cmd) = cmd_rx.recv().await else {
                return;
            };
            match cmd {
                ClientCommand::Shutdown => return,
                ClientCommand::CloseStream { .. } | ClientCommand::SendWsData { .. } => continue,
                other => {
                    update_status_mode(&status_tx, TunnelLinkMode::Connecting, None, None, None);
                    let mut queued_cmds = Vec::new();
                    let connect_outcome = tokio::select! {
                        res = connect_tunnel_session(&config) => Some(res),
                        _ = async {
                            while let Some(next_cmd) = cmd_rx.recv().await {
                                if matches!(next_cmd, ClientCommand::Shutdown) {
                                    return;
                                }
                                if queued_cmds.len() < 64 {
                                    queued_cmds.push(next_cmd);
                                } else {
                                    fail_single_command(next_cmd, closed_transport_err("隧道建连排队已满"));
                                }
                            }
                        } => None,
                    };
                    let Some(connect_res) = connect_outcome else {
                        fail_single_command(other, closed_transport_err("穿透客户端已关闭"));
                        for pending_cmd in queued_cmds {
                            fail_single_command(
                                pending_cmd,
                                closed_transport_err("穿透客户端已关闭"),
                            );
                        }
                        update_status_mode(
                            &status_tx,
                            TunnelLinkMode::Disconnected,
                            None,
                            None,
                            None,
                        );
                        return;
                    };
                    match connect_res {
                        Ok(new_session) => {
                            let relay_url = new_session.relay_url.clone();
                            update_status_mode(
                                &status_tx,
                                TunnelLinkMode::Relay,
                                Some(relay_url),
                                None,
                                None,
                            );
                            active = Some(new_session);
                            if let Some(sess) = active.as_mut() {
                                if let Err(reason) = enqueue_command(sess, other, &cmd_tx) {
                                    fail_session(&mut active, &status_tx, &reason);
                                } else {
                                    for pending_cmd in queued_cmds {
                                        if let Err(reason) =
                                            enqueue_command(sess, pending_cmd, &cmd_tx)
                                        {
                                            fail_session(&mut active, &status_tx, &reason);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            update_status_mode(
                                &status_tx,
                                TunnelLinkMode::Disconnected,
                                None,
                                None,
                                None,
                            );
                            fail_single_command(other, err.clone());
                            for pending_cmd in queued_cmds {
                                fail_single_command(pending_cmd, err.clone());
                            }
                        }
                    }
                }
            }
            continue;
        };

        prune_timed_out_http(session);
        if let Err(reason) = flush_outbound(session).await {
            fail_session(&mut active, &status_tx, &reason);
            continue;
        }

        let disconnect_reason: Option<String> = tokio::select! {
            _ = p2p_keepalive.tick(), if session.active_p2p_peer.is_some() => {
                if let Some(last) = session.last_p2p_rx
                    && last.elapsed() > P2P_LIVENESS_TIMEOUT
                {
                    session.active_p2p_peer = None;
                    session.last_p2p_rx = None;
                    update_status_mode(
                        &status_tx,
                        TunnelLinkMode::Relay,
                        Some(session.relay_url.clone()),
                        None,
                        None,
                    );
                } else if let (Some(sock), Some(peer)) = (session.udp_socket.as_ref(), session.active_p2p_peer) {
                    let probe_target = [axon_tunnel_protocol::UdpCandidate {
                        kind: "host".to_owned(),
                        addr: peer.to_string(),
                    }];
                    if let Some(sent_at) = send_path_probes(
                        sock,
                        &mut session.dgram_tx,
                        &probe_target,
                        &session.session_id,
                    ).await {
                        session.probe_sent_at = Some(sent_at);
                    }
                }
                None
            }
            maybe_cmd = cmd_rx.recv() => {
                match maybe_cmd {
                    None | Some(ClientCommand::Shutdown) => {
                        fail_session(&mut active, &status_tx, "穿透客户端已关闭");
                        return;
                    }
                    Some(cmd) => enqueue_command(session, cmd, &cmd_tx).err(),
                }
            }
            ws_msg = session.ws_rx.next() => {
                handle_relay_inbound(session, ws_msg).await.err()
            }
            udp_res = recv_udp_if_present(&session.udp_socket, &mut udp_buf) => {
                handle_udp_inbound(session, udp_res, &udp_buf, &status_tx).await;
                None
            }
        };

        if let Some(reason) = disconnect_reason {
            fail_session(&mut active, &status_tx, &reason);
        }
    }
}

pub(super) fn update_status_mode(
    status_tx: &watch::Sender<TunnelLinkStatus>,
    mode: TunnelLinkMode,
    active_relay_url: Option<String>,
    p2p_peer: Option<String>,
    rtt_ms: Option<u64>,
) {
    status_tx.send_modify(|s| {
        s.mode = mode;
        s.active_relay_url = active_relay_url;
        s.p2p_peer = p2p_peer;
        s.rtt_ms = rtt_ms;
    });
}

fn fail_single_command(cmd: ClientCommand, error: TransportError) {
    match cmd {
        ClientCommand::EnsureConnected { reply } => {
            let _ = reply.send(Err(error));
        }
        ClientCommand::OpenHttp { reply, .. } => {
            let _ = reply.send(Err(error));
        }
        ClientCommand::OpenWs { reply, .. } => {
            let _ = reply.send(Err(error));
        }
        ClientCommand::SendWsData { .. }
        | ClientCommand::CloseStream { .. }
        | ClientCommand::Shutdown => {}
    }
}

fn fail_session(
    active: &mut Option<ActiveTunnelSession>,
    status_tx: &watch::Sender<TunnelLinkStatus>,
    reason: &str,
) {
    if let Some(sess) = active.take() {
        for (_, pending) in sess.pending_http {
            let _ = pending.reply.send(Err(closed_transport_err(reason)));
        }
        for (_, ws_state) in sess.open_ws {
            match ws_state {
                OpenWsState::AwaitingHead { reply, .. } => {
                    let _ = reply.send(Err(closed_transport_err(reason)));
                }
                OpenWsState::Established { tx, .. } => {
                    let _ = tx.try_send(TunnelWsFrame::Closed);
                }
            }
        }
    }
    update_status_mode(status_tx, TunnelLinkMode::Disconnected, None, None, None);
}

async fn recv_udp_if_present(
    socket: &Option<Arc<UdpSocket>>,
    buf: &mut [u8],
) -> std::io::Result<(usize, SocketAddr)> {
    match socket.as_ref() {
        Some(sock) => sock.recv_from(buf).await,
        None => std::future::pending().await,
    }
}
