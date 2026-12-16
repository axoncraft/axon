//! Daemon 侧 `TunnelHostAdapter`（实现 `GatewayAdapter` 接入 `GatewayKernel`）。

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use axon_daemon::{GatewayAdapter, GatewayContext};
use axon_tunnel_protocol::{
    MAX_RELAY_PACKET_LEN, RelayControlMessage, SeenEphemeralFilter, StaticKeypair,
    compute_register_host_proof, decode_public_key_b64, decode_relay_data_frame,
    encode_relay_data_frame,
};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::identity::{load_or_create_tunnel_identity, parse_relay_urls};
use crate::session_mux::{
    RelayOutbound, SessionRelayInbound, SessionRunnerParams, run_encrypted_session,
};
use crate::status::{TunnelConnectionState, TunnelHostStatusHandle, TunnelHostStatusSnapshot};

const ADAPTER_ID: &str = "tunnel-host";
const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Daemon 穿透宿主机配置参数。
#[derive(Debug, Clone)]
pub struct TunnelHostConfig {
    /// 运行时根目录（用于读取或生成 `data/gateway/tunnel-identity.json`）。
    pub axon_root: PathBuf,
    /// 本机 HTTP 网关监听地址（将映射到 `127.0.0.1:<port>` 作为代理目标）。
    pub http_bind: String,
    /// 中继 WebSocket 地址列表。
    pub relay_urls: Vec<String>,
    /// 是否并行启用 UDP P2P 打洞。
    pub p2p_enabled: bool,
    /// 可选 UDP 反射器地址。
    pub udp_reflect_addr: Option<String>,
}

/// 接入 `GatewayKernel` 的零配置内网穿透适配器。
pub struct TunnelHostAdapter {
    config: Mutex<TunnelHostConfig>,
    status: TunnelHostStatusHandle,
    stop: Arc<AtomicBool>,
    shutdown_tx: Mutex<Option<watch::Sender<bool>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl TunnelHostAdapter {
    /// 创建宿主机穿透适配器，默认分配共享状态句柄。
    #[must_use]
    pub fn new(config: TunnelHostConfig) -> Self {
        let initial = TunnelHostStatusSnapshot {
            enabled: !config.relay_urls.is_empty(),
            state: if config.relay_urls.is_empty() {
                TunnelConnectionState::Disabled
            } else {
                TunnelConnectionState::Connecting
            },
            relay_urls: config.relay_urls.clone(),
            p2p_enabled: config.p2p_enabled,
            ..TunnelHostStatusSnapshot::default()
        };
        Self::with_status(config, TunnelHostStatusHandle::new(initial))
    }

    /// 创建并绑定外部共享状态句柄（供 `/api/v1/tunnel/status` 读取）。
    #[must_use]
    pub fn with_status(config: TunnelHostConfig, status: TunnelHostStatusHandle) -> Self {
        Self {
            config: Mutex::new(config),
            status,
            stop: Arc::new(AtomicBool::new(false)),
            shutdown_tx: Mutex::new(None),
            worker: Mutex::new(None),
        }
    }

    /// 返回共享状态句柄。
    #[must_use]
    pub fn status_handle(&self) -> TunnelHostStatusHandle {
        self.status.clone()
    }

    /// 解析逗号分隔的中继 URL 列表。
    #[must_use]
    pub fn parse_relays(raw: &str) -> Vec<String> {
        parse_relay_urls(raw)
    }

    /// 配置热重载：保存 `remote.tunnel.*` 后无需重启 Daemon 即刻启停或重连中继。
    ///
    /// # Errors
    ///
    /// 读写身份密钥或启动后台隧道线程失败时返回中文错误。
    pub fn reconfigure(&self, enabled: bool, relay_urls: Vec<String>) -> Result<(), String> {
        let wants_worker = enabled && !relay_urls.is_empty();
        let config_snapshot = {
            let mut cfg = self
                .config
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let has_worker = self
                .worker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some();
            let snap = self.status.snapshot();
            if cfg.relay_urls == relay_urls && has_worker == wants_worker && snap.enabled == enabled
            {
                return Ok(());
            }
            cfg.relay_urls = relay_urls.clone();
            cfg.clone()
        };
        self.stop_worker();
        self.status.set_config(enabled, relay_urls);
        if !wants_worker {
            return Ok(());
        }
        let keypair = load_or_create_tunnel_identity(&config_snapshot.axon_root)?;
        self.status.set_identity(&keypair);
        self.status
            .set_connection(TunnelConnectionState::Connecting, None, None);
        self.spawn_worker(config_snapshot, keypair)
    }

    fn spawn_worker(&self, config: TunnelHostConfig, keypair: StaticKeypair) -> Result<(), String> {
        let local_http_addr = resolve_local_loopback(&config.http_bind);
        let mut guard = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_some() {
            return Ok(());
        }

        self.stop.store(false, Ordering::Release);
        let (tx, rx) = watch::channel(false);
        *self
            .shutdown_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);

        let status = self.status.clone();
        let stop = Arc::clone(&self.stop);

        let handle = thread::Builder::new()
            .name("axon-tunnel-host".to_owned())
            .spawn(move || {
                run_tunnel_worker(config, keypair, local_http_addr, status, stop, rx);
            })
            .map_err(|error| format!("启动隧道宿主机线程失败：{error}"))?;
        *guard = Some(handle);
        Ok(())
    }

    fn stop_worker(&self) {
        self.signal_stop();
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
        *self
            .shutdown_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    fn signal_stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(tx) = self
            .shutdown_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let _ = tx.send(true);
        }
    }
}

impl GatewayAdapter for TunnelHostAdapter {
    fn adapter_id(&self) -> &str {
        ADAPTER_ID
    }

    fn start(&self, _context: GatewayContext) -> Result<(), String> {
        let config = self
            .config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if !self.status.snapshot().enabled || config.relay_urls.is_empty() {
            self.status
                .set_connection(TunnelConnectionState::Disabled, None, None);
            return Ok(());
        }
        let keypair = load_or_create_tunnel_identity(&config.axon_root)?;
        self.status.set_identity(&keypair);
        self.spawn_worker(config, keypair)
    }

    fn drain(&self) {
        self.signal_stop();
    }

    fn stop(&self) {
        self.stop_worker();
    }
}

fn run_tunnel_worker(
    config: TunnelHostConfig,
    keypair: StaticKeypair,
    local_http_addr: SocketAddr,
    status: TunnelHostStatusHandle,
    stop: Arc<AtomicBool>,
    mut shutdown: watch::Receiver<bool>,
) {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("axon-tunnel-tokio")
        .build()
    {
        Ok(rt) => rt,
        Err(error) => {
            status.set_connection(
                TunnelConnectionState::Degraded,
                None,
                Some(format!("创建隧道运行时失败：{error}")),
            );
            return;
        }
    };

    let replay_filter = Arc::new(Mutex::new(SeenEphemeralFilter::default()));
    let mut backoff = INITIAL_BACKOFF;
    let mut relay_idx = 0_usize;
    let mut reconnect_secrets: HashMap<String, String> = HashMap::new();

    runtime.block_on(async move {
        let ctx = RelayConnContext {
            config: &config,
            keypair: &keypair,
            local_http_addr,
            replay_filter: &replay_filter,
            status: &status,
        };
        while !stop.load(Ordering::Acquire) && !*shutdown.borrow() {
            let relay_url = &config.relay_urls[relay_idx % config.relay_urls.len()];
            relay_idx = relay_idx.wrapping_add(1);
            status.set_connection(
                TunnelConnectionState::Connecting,
                Some(relay_url.clone()),
                None,
            );

            let mut secret_slot = reconnect_secrets.get(relay_url).cloned();
            let mut connected_ok = false;
            let outcome = run_single_relay_connection(
                relay_url,
                &ctx,
                &mut secret_slot,
                &mut connected_ok,
                &mut shutdown,
            )
            .await;
            if let Some(secret) = secret_slot {
                reconnect_secrets.insert(relay_url.clone(), secret);
            }
            if connected_ok {
                backoff = INITIAL_BACKOFF;
            }
            match outcome {
                Ok(()) => break,
                Err(error) => {
                    axon_logger::warning(&format!(
                        "[tunnel-host] 连接中继 {relay_url} 异常：{error}（将在 {} 秒后重连）",
                        backoff.as_secs()
                    ));
                    status.set_connection(TunnelConnectionState::Degraded, None, Some(error));
                }
            }

            tokio::select! {
                _ = shutdown.changed() => break,
                _ = tokio::time::sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    });
}

struct RelayConnContext<'a> {
    config: &'a TunnelHostConfig,
    keypair: &'a StaticKeypair,
    local_http_addr: SocketAddr,
    replay_filter: &'a Arc<Mutex<SeenEphemeralFilter>>,
    status: &'a TunnelHostStatusHandle,
}

async fn run_single_relay_connection(
    relay_url: &str,
    ctx: &RelayConnContext<'_>,
    reconnect_secret: &mut Option<String>,
    connected_ok: &mut bool,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    let connector = build_platform_tls_connector()?;
    let ws_config = WebSocketConfig::default()
        .max_message_size(Some(MAX_RELAY_PACKET_LEN))
        .max_frame_size(Some(MAX_RELAY_PACKET_LEN));
    let connect_fut = tokio::time::timeout(
        Duration::from_secs(10),
        axon_proxy::tokio_net::connect_websocket(
            relay_url,
            Some(ws_config),
            false,
            Some(connector),
        ),
    );
    let ws_stream = tokio::select! {
        _ = shutdown.changed() => return Ok(()),
        res = connect_fut => {
            res.map_err(|_| "连接中继超时".to_owned())?
                .map_err(|error| format!("握手失败：{error}"))?
                .0
        }
    };

    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let reg = RelayControlMessage::RegisterHost {
        node_id: ctx.keypair.node_id(),
        public_key: ctx.keypair.public_key_b64(),
        reconnect_secret: reconnect_secret.clone(),
    };
    let reg_text = serde_json::to_string(&reg).map_err(|e| e.to_string())?;
    ws_tx
        .send(Message::Text(reg_text.into()))
        .await
        .map_err(|e| format!("发送 RegisterHost 失败：{e}"))?;

    let (out_tx, mut out_rx) = mpsc::channel::<RelayOutbound>(256);
    let writer = tokio::spawn(async move {
        while let Some(item) = out_rx.recv().await {
            let msg = match item {
                RelayOutbound::KeepalivePing => Message::Ping(Vec::new().into()),
                RelayOutbound::Control(ctrl) => {
                    let Ok(text) = serde_json::to_string(&ctrl) else {
                        continue;
                    };
                    Message::Text(text.into())
                }
                RelayOutbound::Ciphertext {
                    session_id,
                    ciphertext,
                } => match encode_relay_data_frame(&session_id, &ciphertext) {
                    Ok(frame) => Message::Binary(frame.into()),
                    Err(_) => continue,
                },
            };
            if ws_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let mut sessions: HashMap<String, mpsc::Sender<SessionRelayInbound>> = HashMap::new();
    let mut ping_tick = tokio::time::interval(Duration::from_secs(25));

    let res = loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break Ok(());
                }
            }
            _ = ping_tick.tick() => {
                // 保持中继长连活跃。
                let _ = out_tx.try_send(RelayOutbound::KeepalivePing);
            }
            frame = ws_rx.next() => {
                match frame {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(control) = serde_json::from_str::<RelayControlMessage>(&text) else {
                            continue;
                        };
                        match control {
                            RelayControlMessage::RegisterChallenge {
                                node_id,
                                relay_public_key,
                                nonce,
                            } => {
                                let Ok(relay_pub) = decode_public_key_b64(&relay_public_key) else {
                                    break Err("中继下发的挑战公钥非法".to_owned());
                                };
                                let proof = compute_register_host_proof(
                                    ctx.keypair.private_bytes(),
                                    &relay_pub,
                                    &node_id,
                                    &nonce,
                                )
                                .map_err(|error| format!("计算宿主机认证证明失败：{error}"))?;
                                if out_tx
                                    .send(RelayOutbound::Control(RelayControlMessage::RegisterProof {
                                        node_id,
                                        proof,
                                    }))
                                    .await
                                    .is_err()
                                {
                                    break Err("发送宿主机认证证明失败".to_owned());
                                }
                            }
                            RelayControlMessage::HostRegistered { reconnect_secret: sec, .. } => {
                                *connected_ok = true;
                                *reconnect_secret = Some(sec);
                                ctx.status.set_connection(
                                    TunnelConnectionState::Connected,
                                    Some(relay_url.to_owned()),
                                    None,
                                );
                            }
                            RelayControlMessage::IncomingClient { session_id } => {
                                let (in_tx, in_rx) = mpsc::channel(128);
                                sessions.insert(session_id.clone(), in_tx);
                                let params = SessionRunnerParams {
                                    session_id,
                                    keypair: ctx.keypair.clone(),
                                    local_http_addr: ctx.local_http_addr,
                                    p2p_enabled: ctx.config.p2p_enabled,
                                    udp_reflect_addr: ctx.config.udp_reflect_addr.clone(),
                                    replay_filter: Arc::clone(ctx.replay_filter),
                                    status: ctx.status.clone(),
                                    relay_out_tx: out_tx.clone(),
                                    relay_in_rx: in_rx,
                                    shutdown: shutdown.clone(),
                                };
                                tokio::spawn(run_encrypted_session(params));
                            }
                            RelayControlMessage::IceCandidate { session_id, candidates } => {
                                if let Some(tx) = sessions.get(&session_id)
                                    && tx.try_send(SessionRelayInbound::IceCandidates(candidates)).is_err()
                                    && let Some(removed) = sessions.remove(&session_id)
                                {
                                    let _ = removed.try_send(SessionRelayInbound::Disconnected);
                                }
                            }
                            RelayControlMessage::PeerDisconnect { session_id, .. } => {
                                if let Some(tx) = sessions.remove(&session_id) {
                                    let _ = tx.try_send(SessionRelayInbound::Disconnected);
                                }
                            }
                            RelayControlMessage::RelayError { code, message } => {
                                break Err(format!("{code}: {message}"));
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        if let Ok((session_id, ciphertext)) = decode_relay_data_frame(&bytes)
                            && let Some(tx) = sessions.get(&session_id)
                            && tx
                                .try_send(SessionRelayInbound::Ciphertext(ciphertext.to_vec()))
                                .is_err()
                            && let Some(removed) = sessions.remove(&session_id)
                        {
                            let _ = removed.try_send(SessionRelayInbound::Disconnected);
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        break Err("中继连接已关闭".to_owned());
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                    Some(Err(error)) => {
                        break Err(format!("中继读写异常：{error}"));
                    }
                }
            }
        }
    };

    for (_, tx) in sessions.drain() {
        let _ = tx.send(SessionRelayInbound::Disconnected).await;
    }
    drop(out_tx);
    let _ = writer.await;
    res
}

fn build_platform_tls_connector() -> Result<tokio_tungstenite::Connector, String> {
    use rustls_platform_verifier::ConfigVerifierExt as _;
    axon_rustls_provider::ensure_rustls_crypto_provider();
    let cfg = rustls::ClientConfig::with_platform_verifier()
        .map_err(|error| format!("无法装载系统根证书：{error}"))?;
    Ok(tokio_tungstenite::Connector::Rustls(Arc::new(cfg)))
}

fn resolve_local_loopback(http_bind: &str) -> SocketAddr {
    let trimmed = http_bind.trim();
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return match addr.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => {
                SocketAddr::from((Ipv4Addr::LOCALHOST, addr.port()))
            }
            IpAddr::V6(ip) if ip.is_unspecified() => {
                SocketAddr::from((Ipv6Addr::LOCALHOST, addr.port()))
            }
            _ => addr,
        };
    }
    let port = trimmed
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(3143);
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconfigure_transitions_between_disabled_and_connecting() {
        let root =
            std::env::temp_dir().join(format!("axon-tunnel-reconfig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp dir");
        let status = TunnelHostStatusHandle::new(TunnelHostStatusSnapshot::default());
        let adapter = TunnelHostAdapter::with_status(
            TunnelHostConfig {
                axon_root: root.clone(),
                http_bind: "127.0.0.1:3143".to_owned(),
                relay_urls: Vec::new(),
                p2p_enabled: true,
                udp_reflect_addr: None,
            },
            status.clone(),
        );
        assert_eq!(status.snapshot().state, TunnelConnectionState::Disabled);

        adapter
            .reconfigure(true, vec!["ws://127.0.0.1:19999/relay/v1/ws".to_owned()])
            .expect("enable tunnel");
        let enabled_snap = status.snapshot();
        assert!(enabled_snap.enabled);
        assert_ne!(enabled_snap.state, TunnelConnectionState::Disabled);
        assert_eq!(
            enabled_snap.relay_urls,
            vec!["ws://127.0.0.1:19999/relay/v1/ws".to_owned()]
        );

        adapter
            .reconfigure(false, Vec::new())
            .expect("disable tunnel");
        let disabled_snap = status.snapshot();
        assert!(!disabled_snap.enabled);
        assert_eq!(disabled_snap.state, TunnelConnectionState::Disabled);
        assert!(disabled_snap.relay_urls.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
