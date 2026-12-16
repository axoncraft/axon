//! 穿透客户端的 Relay 控制握手与 Noise_IK 会话建立。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axon_tunnel_protocol::{
    InitiatorHandshake, MAX_RELAY_PACKET_LEN, PriorityScheduler, RelayControlMessage,
    StaticKeypair, decode_public_key_b64, decode_relay_data_frame, encode_relay_data_frame,
    node_id_of_public_key, verify_fingerprint,
};
use futures_util::stream::SplitStream;
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use super::TransportError;
use super::tunnel_client::{TunnelClientConfig, closed_transport_err};
use super::tunnel_mux::ActiveTunnelSession;
use super::tunnel_p2p::bind_and_gather_candidates;

const HANDSHAKE_PROLOGUE: &[u8] = b"axon-tunnel-v1";
const CLIENT_HANDSHAKE_PAYLOAD: &[u8] = b"axon-client-v1";
const CONNECT_STEP_TIMEOUT: Duration = Duration::from_secs(6);

pub(super) type RelayWs = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 按候选 Relay 顺序建连并完成 TOFU 指纹校验与 Noise_IK 1-RTT 握手。
pub(super) async fn connect_tunnel_session(
    config: &TunnelClientConfig,
) -> Result<ActiveTunnelSession, TransportError> {
    let expected_pub = decode_public_key_b64(&config.host_public_key).map_err(|_| {
        TransportError::Unreachable {
            certificate: true,
            message: "隧道宿主机静态公钥格式非法（TOFU 拒绝）".to_owned(),
        }
    })?;
    if verify_fingerprint(&expected_pub, &config.host_fingerprint).is_err() {
        return Err(TransportError::Unreachable {
            certificate: true,
            message: "隧道宿主机公钥与记录指纹不一致（TOFU 校验拒绝）".to_owned(),
        });
    }
    if config.relay_urls.is_empty() {
        return Err(closed_transport_err("穿透档案缺少 Relay 中继地址"));
    }

    let mut last_error = closed_transport_err("无法连接至任何中继节点");
    for relay_url in &config.relay_urls {
        match connect_via_single_relay(config, relay_url, expected_pub).await {
            Ok(session) => return Ok(session),
            Err(err) => {
                let fatal_cert = matches!(
                    err,
                    TransportError::Unreachable {
                        certificate: true,
                        ..
                    }
                );
                last_error = err;
                if fatal_cert {
                    return Err(last_error);
                }
            }
        }
    }
    Err(last_error)
}

async fn connect_via_single_relay(
    config: &TunnelClientConfig,
    relay_url: &str,
    expected_pub: [u8; 32],
) -> Result<ActiveTunnelSession, TransportError> {
    let connector = if relay_url.trim().to_ascii_lowercase().starts_with("wss://") {
        axon_rustls_provider::ensure_rustls_crypto_provider();
        let tls_cfg = crate::connection::tls::platform_client_config().map_err(|e| {
            TransportError::Unreachable {
                certificate: true,
                message: format!("加载平台根证书失败：{e}"),
            }
        })?;
        Some(Connector::Rustls(tls_cfg))
    } else {
        None
    };

    let req = relay_url
        .trim()
        .into_client_request()
        .map_err(|e| closed_transport_err(&format!("Relay 地址非法：{e}")))?;
    let ws_config = WebSocketConfig::default()
        .max_message_size(Some(MAX_RELAY_PACKET_LEN))
        .max_frame_size(Some(MAX_RELAY_PACKET_LEN));
    let (ws_stream, _) = tokio::time::timeout(
        CONNECT_STEP_TIMEOUT,
        axon_proxy::tokio_net::connect_websocket(req, Some(ws_config), false, connector),
    )
    .await
    .map_err(|_| TransportError::Timeout {
        connect_phase: true,
        message: "连接中继服务器超时".to_owned(),
    })?
    .map_err(|e| closed_transport_err(&format!("连接中继服务器失败：{e}")))?;

    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let target_node_id = node_id_of_public_key(&expected_pub);
    let connect_json = serde_json::to_string(&RelayControlMessage::Connect { target_node_id })
        .map_err(|e| closed_transport_err(&e.to_string()))?;
    ws_tx
        .send(WsMessage::Text(connect_json.into()))
        .await
        .map_err(|e| closed_transport_err(&format!("发送中继接入请求失败：{e}")))?;

    let (session_id, host_pub_b64) = wait_connected_ack(&mut ws_rx).await?;
    let actual_pub =
        decode_public_key_b64(&host_pub_b64).map_err(|_| TransportError::Unreachable {
            certificate: true,
            message: "中继返回非法的宿主机公钥（TOFU 校验拒绝）".to_owned(),
        })?;
    if actual_pub != expected_pub
        || verify_fingerprint(&actual_pub, &config.host_fingerprint).is_err()
    {
        return Err(TransportError::Unreachable {
            certificate: true,
            message: "隧道宿主机公钥指纹不匹配（TOFU 校验拒绝）".to_owned(),
        });
    }

    let client_static =
        StaticKeypair::generate().map_err(|e| closed_transport_err(&e.to_string()))?;
    let mut handshake = InitiatorHandshake::new(
        client_static,
        expected_pub,
        Some(&config.host_fingerprint),
        HANDSHAKE_PROLOGUE,
    )
    .map_err(|e| TransportError::Unreachable {
        certificate: true,
        message: format!("初始化 Noise 握手失败：{e}"),
    })?;
    let msg1 = handshake
        .write_message_1(CLIENT_HANDSHAKE_PAYLOAD)
        .map_err(|e| closed_transport_err(&format!("生成 Noise Message 1 失败：{e}")))?;
    let wire1 = encode_relay_data_frame(&session_id, &msg1)
        .map_err(|e| closed_transport_err(&e.to_string()))?;
    ws_tx
        .send(WsMessage::Binary(wire1.into()))
        .await
        .map_err(|e| closed_transport_err(&format!("发送握手密文失败：{e}")))?;

    let msg2 = wait_noise_msg2(&mut ws_rx, &session_id).await?;
    let (noise, _) = handshake
        .read_message_2(&msg2)
        .map_err(|e| TransportError::Unreachable {
            certificate: true,
            message: format!("Noise 握手验签失败（密钥或主机身份异常）：{e}"),
        })?;
    let (dgram_tx, dgram_rx) = noise
        .derive_datagram_pair()
        .map_err(|e| closed_transport_err(&format!("派生数据报密钥失败：{e}")))?;

    let p2p_setup =
        bind_and_gather_candidates(config.p2p_enabled, config.udp_reflect_addr.as_deref()).await;
    let udp_socket = p2p_setup.as_ref().map(|(sock, _)| Arc::clone(sock));
    if let Some((_, candidates)) = p2p_setup
        && !candidates.is_empty()
        && let Ok(json) = serde_json::to_string(&RelayControlMessage::IceCandidate {
            session_id: session_id.clone(),
            candidates,
        })
    {
        let _ = ws_tx.send(WsMessage::Text(json.into())).await;
    }

    Ok(ActiveTunnelSession {
        session_id,
        relay_url: relay_url.to_owned(),
        ws_tx,
        ws_rx,
        noise,
        dgram_tx,
        dgram_rx,
        udp_socket,
        active_p2p_peer: None,
        last_p2p_rx: None,
        probe_sent_at: None,
        scheduler: PriorityScheduler::default(),
        pending_send: HashMap::new(),
        pending_http: HashMap::new(),
        open_ws: HashMap::new(),
        recv_windows: HashMap::new(),
        next_stream_id: 1,
    })
}

async fn wait_connected_ack(
    ws_rx: &mut SplitStream<RelayWs>,
) -> Result<(String, String), TransportError> {
    let deadline = Instant::now() + CONNECT_STEP_TIMEOUT;
    loop {
        let remain = deadline.saturating_duration_since(Instant::now());
        if remain.is_zero() {
            return Err(TransportError::Timeout {
                connect_phase: true,
                message: "等待中继绑定宿主机超时".to_owned(),
            });
        }
        let next = tokio::time::timeout(remain, ws_rx.next())
            .await
            .map_err(|_| TransportError::Timeout {
                connect_phase: true,
                message: "等待中继绑定宿主机超时".to_owned(),
            })?;
        match next {
            Some(Ok(WsMessage::Text(text))) => {
                let ctrl: RelayControlMessage = serde_json::from_str(&text)
                    .map_err(|e| closed_transport_err(&format!("中继控制信令异常：{e}")))?;
                match ctrl {
                    RelayControlMessage::Connected {
                        session_id,
                        host_public_key,
                    } => return Ok((session_id, host_public_key)),
                    RelayControlMessage::RelayError { message, .. } => {
                        return Err(closed_transport_err(&message));
                    }
                    _ => {}
                }
            }
            Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_))) => {}
            _ => return Err(closed_transport_err("中继服务器在配对绑定阶段断开")),
        }
    }
}

async fn wait_noise_msg2(
    ws_rx: &mut SplitStream<RelayWs>,
    expected_session: &str,
) -> Result<Vec<u8>, TransportError> {
    let deadline = Instant::now() + CONNECT_STEP_TIMEOUT;
    loop {
        let remain = deadline.saturating_duration_since(Instant::now());
        if remain.is_zero() {
            return Err(TransportError::Timeout {
                connect_phase: true,
                message: "等待宿主机 Noise 握手应答超时".to_owned(),
            });
        }
        let next = tokio::time::timeout(remain, ws_rx.next())
            .await
            .map_err(|_| TransportError::Timeout {
                connect_phase: true,
                message: "等待宿主机 Noise 握手应答超时".to_owned(),
            })?;
        match next {
            Some(Ok(WsMessage::Binary(raw))) => {
                let (sid, ct) = decode_relay_data_frame(&raw)
                    .map_err(|e| closed_transport_err(&format!("中继密文帧非法：{e}")))?;
                if sid == expected_session {
                    return Ok(ct.to_vec());
                }
            }
            Some(Ok(WsMessage::Text(text))) => {
                if let Ok(RelayControlMessage::RelayError { message, .. })
                | Ok(RelayControlMessage::PeerDisconnect {
                    reason: message, ..
                }) = serde_json::from_str(&text)
                {
                    return Err(closed_transport_err(&message));
                }
            }
            Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_))) => {}
            _ => return Err(closed_transport_err("Noise 握手完成前中继连接已断开")),
        }
    }
}
