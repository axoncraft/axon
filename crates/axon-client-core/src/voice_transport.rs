//! 语音 WebSocket 的直连与穿透建连：统一收发接口，连接循环只处理协议事件。

use std::time::Duration;

use futures_util::SinkExt as _;
use futures_util::StreamExt as _;
use futures_util::stream::{SplitSink, SplitStream};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_tls_with_config};

use crate::connection::endpoint::TUNNEL_SCHEME_PREFIX;
use crate::gateway;
use crate::gateway_voice::VOICE_WS_PATH;
use crate::transport::{
    self, TransportError, TunnelWebSocketReceiver, TunnelWebSocketSender, TunnelWsFrame,
};

/// 语音建连超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

type DirectWebSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 当前语音链路应走直连还是穿透。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VoiceRoute {
    Direct,
    Tunnel,
}

/// 根据网关 WebSocket 根地址选择语音链路。
pub(super) fn route_for_ws_base(ws_base: &str) -> VoiceRoute {
    if ws_base.starts_with(TUNNEL_SCHEME_PREFIX) {
        VoiceRoute::Tunnel
    } else {
        VoiceRoute::Direct
    }
}

/// 语音 WebSocket 的发送半部。
pub(super) enum VoiceSender {
    Direct(SplitSink<DirectWebSocket, Message>),
    Tunnel(TunnelWebSocketSender),
}

impl VoiceSender {
    /// 发送一帧上行消息。
    ///
    /// # Errors
    ///
    /// 链路已关闭或写入失败时返回中文原因。
    pub(super) async fn send(&mut self, message: Message) -> Result<(), String> {
        match self {
            Self::Direct(sink) => sink
                .send(message)
                .await
                .map_err(|error| format!("语音连接写入失败：{error}")),
            Self::Tunnel(sender) => match message {
                Message::Text(text) => sender.send_text(text.to_string()).await,
                Message::Binary(bytes) => sender.send_binary(bytes.to_vec()).await,
                Message::Close(_) => {
                    sender.close().await;
                    Ok(())
                }
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => Ok(()),
            },
        }
    }

    /// 主动关闭连接。
    pub(super) async fn close(&mut self) {
        match self {
            Self::Direct(sink) => {
                let _ = sink.close().await;
            }
            Self::Tunnel(sender) => sender.close().await,
        }
    }
}

/// 语音 WebSocket 的接收半部。
pub(super) enum VoiceReceiver {
    Direct(SplitStream<DirectWebSocket>),
    Tunnel(TunnelWebSocketReceiver),
}

impl VoiceReceiver {
    /// 读取下一帧；连接结束返回 `None`。
    pub(super) async fn recv(&mut self) -> Option<Result<Message, String>> {
        match self {
            Self::Direct(stream) => stream
                .next()
                .await
                .map(|result| result.map_err(|error| format!("语音连接读取失败：{error}"))),
            Self::Tunnel(receiver) => match receiver.recv().await {
                Some(TunnelWsFrame::Text(text)) => Some(Ok(Message::Text(text.into()))),
                Some(TunnelWsFrame::Binary(bytes)) => Some(Ok(Message::Binary(bytes.into()))),
                Some(TunnelWsFrame::Closed) => Some(Ok(Message::Close(None))),
                None => None,
            },
        }
    }
}

/// 按当前生效档案建立语音 WebSocket，返回可并发读写的收发半部。
///
/// # Errors
///
/// 端点不可解析、隧道不可达、TLS 握手失败、鉴权拒绝或连接超时。
pub(super) async fn connect(url: &str) -> Result<(VoiceSender, VoiceReceiver), String> {
    match route_for_ws_base(&gateway::websocket_base_url()?) {
        VoiceRoute::Tunnel => connect_tunnel().await,
        VoiceRoute::Direct => connect_direct(url).await,
    }
}

async fn connect_tunnel() -> Result<(VoiceSender, VoiceReceiver), String> {
    let token = gateway::api_token();
    let stream =
        transport::open_active_tunnel_voice(VOICE_WS_PATH, token.as_deref(), CONNECT_TIMEOUT)
            .await
            .map_err(transport_error_message)?;
    let (sender, receiver) = stream.split();
    Ok((VoiceSender::Tunnel(sender), VoiceReceiver::Tunnel(receiver)))
}

async fn connect_direct(url: &str) -> Result<(VoiceSender, VoiceReceiver), String> {
    let request = build_request(url)?;
    let connector = tls_connector()?;
    let connected = tokio::time::timeout(
        CONNECT_TIMEOUT,
        connect_async_tls_with_config(request, None, false, Some(connector)),
    )
    .await;
    let (socket, _) = match connected {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => return Err(describe_handshake(&error)),
        Err(_) => return Err("语音连接超时".to_owned()),
    };
    let (sink, stream) = socket.split();
    Ok((VoiceSender::Direct(sink), VoiceReceiver::Direct(stream)))
}

fn transport_error_message(error: TransportError) -> String {
    let message = match error {
        TransportError::Timeout { message, .. }
        | TransportError::Unreachable { message, .. }
        | TransportError::BodyRead { message } => message,
    };
    format!("语音连接失败：{message}")
}

/// 组装带 `Authorization: Bearer` 握手头的 WebSocket 请求。
fn build_request(
    url: &str,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, String> {
    build_request_with_token(url, gateway::api_token().as_deref())
}

pub(super) fn build_request_with_token(
    url: &str,
    token: Option<&str>,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, String> {
    let mut request = url
        .into_client_request()
        .map_err(|error| format!("构造语音连接请求失败：{error}"))?;
    if let Some(token) = token.map(str::trim).filter(|value| !value.is_empty()) {
        let value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "网关凭据含非法字符".to_owned())?;
        request.headers_mut().insert("authorization", value);
    }
    Ok(request)
}

/// 平台根证书的连接器：与会话事件流和 HTTP 客户端共用同一套系统信任来源。
pub(super) fn tls_connector() -> Result<tokio_tungstenite::Connector, String> {
    let config = crate::connection::tls::platform_client_config()?;
    Ok(tokio_tungstenite::Connector::Rustls(config))
}

/// 把握手期错误翻译成可读结论；401/404 属于配置与版本问题，重试无益。
fn describe_handshake(error: &tokio_tungstenite::tungstenite::Error) -> String {
    if let tokio_tungstenite::tungstenite::Error::Http(response) = error {
        return match response.status().as_u16() {
            401 | 403 => "语音连接拒绝访问：网关凭据缺失或不匹配".to_owned(),
            404 => "语音连接地址不存在，后台服务版本可能过旧".to_owned(),
            status => format!("语音连接握手失败：HTTP {status}"),
        };
    }
    format!("语音连接失败：{error}")
}
