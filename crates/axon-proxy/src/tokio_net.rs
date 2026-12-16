//! 面向 WebSocket 长连接的 HTTP CONNECT 代理隧道。

use std::{io, net::IpAddr};

use base64::Engine as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream,
    tungstenite::{
        Error as WebSocketError, client::IntoClientRequest, handshake::client::Response,
        http::Request, protocol::WebSocketConfig,
    },
};
use url::Url;

use crate::{ProxySnapshot, percent_decode};

const MAX_PROXY_RESPONSE_HEAD_BYTES: usize = 16 * 1024;

/// 与 `tokio_tungstenite::connect_async_tls_with_config` 等价，但命中 HTTP 代理时先与
/// 代理建立 CONNECT 隧道，再交回 `tokio-tungstenite` 完成 TLS 与 WebSocket 握手。
///
/// 回环地址始终直连；系统代理或环境变量指定的 `http://` 代理自动生效。
/// `https://` 代理地址暂不支持 WebSocket 隧道，会返回 `Unsupported` 错误。
///
/// # Errors
///
/// URL 非法、代理连接失败、代理拒绝 CONNECT、TLS 或 WebSocket 握手失败时返回错误。
pub async fn connect_websocket<R>(
    request: R,
    config: Option<WebSocketConfig>,
    disable_nagle: bool,
    connector: Option<Connector>,
) -> Result<(WebSocketStream<MaybeTlsStream<TcpStream>>, Response), WebSocketError>
where
    R: IntoClientRequest + Unpin,
{
    let request = request.into_client_request()?;
    let target = request_url(&request)?;
    let snapshot = ProxySnapshot::cached();
    let stream = connect_tcp_with_snapshot(&target, &snapshot)
        .await
        .map_err(WebSocketError::Io)?;
    if disable_nagle {
        stream.set_nodelay(true).map_err(WebSocketError::Io)?;
    }
    tokio_tungstenite::client_async_tls_with_config(request, stream, config, connector).await
}

fn request_url(request: &Request<()>) -> Result<Url, WebSocketError> {
    Url::parse(&request.uri().to_string()).map_err(|error| {
        WebSocketError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("WebSocket URL 无效：{error}"),
        ))
    })
}

async fn connect_tcp_with_snapshot(url: &Url, snapshot: &ProxySnapshot) -> io::Result<TcpStream> {
    let host = url
        .host_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "目标 URL 缺少主机"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "目标 URL 缺少端口"))?;
    match snapshot.resolve(url) {
        Some(proxy) => connect_via_proxy(&proxy, host, port).await,
        None => open_tcp(host, port).await,
    }
}

async fn connect_via_proxy(
    proxy: &Url,
    target_host: &str,
    target_port: u16,
) -> io::Result<TcpStream> {
    if proxy.scheme() != "http" {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "WebSocket CONNECT 仅支持 http:// 代理地址（当前：{}）",
                proxy.scheme()
            ),
        ));
    }
    let proxy_host = proxy
        .host_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "代理 URL 缺少主机"))?;
    let proxy_port = proxy
        .port_or_known_default()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "代理 URL 缺少端口"))?;
    let mut stream = open_tcp(proxy_host, proxy_port).await?;
    let target_authority = authority(trim_brackets(target_host), target_port);
    let mut request =
        format!("CONNECT {target_authority} HTTP/1.1\r\nHost: {target_authority}\r\n");
    if !proxy.username().is_empty() || proxy.password().is_some() {
        let username = percent_decode(proxy.username());
        let proxy_pass = proxy.password().map(percent_decode).unwrap_or_default();
        let credential =
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{proxy_pass}"));
        request.push_str(&format!("Proxy-Authorization: Basic {credential}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;
    let head = read_proxy_response_head(&mut stream).await?;
    ensure_connect_succeeded(&head)?;
    Ok(stream)
}

async fn read_proxy_response_head(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(256);
    let mut buffer = [0u8; 512];
    loop {
        if let Some(end) = find_head_end(&head) {
            if end != head.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "代理在 CONNECT 响应后附带意外数据",
                ));
            }
            head.truncate(end);
            return Ok(head);
        }
        if head.len() >= MAX_PROXY_RESPONSE_HEAD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "代理 CONNECT 响应头过长",
            ));
        }
        let read = stream.read(&mut buffer).await?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "代理在 CONNECT 响应期间关闭连接",
            ));
        }
        head.extend_from_slice(&buffer[..read]);
    }
}

fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn ensure_connect_succeeded(head: &[u8]) -> io::Result<()> {
    let head_text = std::str::from_utf8(head).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "代理 CONNECT 响应不是有效 UTF-8",
        )
    })?;
    let status_line = head_text.lines().next().unwrap_or_default();
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or_default();
    let status = parts.next().and_then(|code| code.parse::<u16>().ok());
    match status {
        Some(200..=299) if version.starts_with("HTTP/") => Ok(()),
        Some(code) => Err(io::Error::other(format!(
            "代理 CONNECT 被拒绝：HTTP {code}"
        ))),
        None => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "代理 CONNECT 响应格式无效",
        )),
    }
}

async fn open_tcp(host: &str, port: u16) -> io::Result<TcpStream> {
    let host = trim_brackets(host);
    if let Ok(address) = host.parse::<IpAddr>() {
        return TcpStream::connect((address, port)).await;
    }
    TcpStream::connect((host, port)).await
}

fn trim_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

fn authority(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    use super::*;

    fn test_snapshot(proxy: Url) -> ProxySnapshot {
        ProxySnapshot {
            http: Some(proxy.clone()),
            https: Some(proxy),
            bypass: Vec::new(),
            fingerprint: String::new(),
        }
    }

    #[tokio::test]
    async fn connect_websocket_directly_for_loopback_target() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定本地测试端口");
        let address = listener.local_addr().expect("读取测试端口");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("接受连接");
            let mut socket = tokio_tungstenite::accept_async(stream)
                .await
                .expect("完成 WebSocket 握手");
            let message = socket.next().await.expect("接收消息").expect("消息有效");
            match message {
                Message::Text(text) => assert_eq!(text.as_str(), "ping"),
                other => panic!("测试应收到文本帧，实际：{other:?}"),
            }
            socket
                .send(Message::Text("pong".to_owned().into()))
                .await
                .expect("发送响应");
        });
        let url = format!("ws://{address}/socket");
        let (mut client, _) = connect_websocket(url, None, false, None)
            .await
            .expect("本地 WebSocket 连接成功");
        client
            .send(Message::Text("ping".to_owned().into()))
            .await
            .expect("发送文本帧");
        let reply = client.next().await.expect("收到响应").expect("响应有效");
        assert!(matches!(reply, Message::Text(text) if text.as_str() == "pong"));
        server.await.expect("服务端任务正常结束");
    }

    #[tokio::test]
    async fn connect_tcp_tunnels_through_http_proxy_with_basic_auth() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定代理测试端口");
        let proxy_address = listener.local_addr().expect("读取代理测试端口");
        let proxy_task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("接受代理连接");
            let mut head = Vec::new();
            let mut buffer = [0u8; 256];
            while !head.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut buffer).await.expect("读取 CONNECT 请求");
                assert!(read > 0, "客户端不应提前关闭 CONNECT 请求");
                head.extend_from_slice(&buffer[..read]);
            }
            let head_text = String::from_utf8(head).expect("CONNECT 请求头为 UTF-8");
            assert!(head_text.starts_with("CONNECT api.example.com:443 HTTP/1.1\r\n"));
            assert!(head_text.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
            stream
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .expect("写入代理响应");
            let mut payload = [0u8; 4];
            stream.read_exact(&mut payload).await.expect("读取隧道载荷");
            assert_eq!(&payload, b"ping");
            stream.write_all(b"pong").await.expect("写回隧道载荷");
        });
        let snapshot = test_snapshot(
            Url::parse(&format!("http://user:pass@{proxy_address}/")).expect("代理 URL 合法"),
        );
        let target = Url::parse("wss://api.example.com/realtime").expect("目标 URL 合法");
        let mut stream = connect_tcp_with_snapshot(&target, &snapshot)
            .await
            .expect("建立代理隧道");
        stream.write_all(b"ping").await.expect("写入隧道");
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply).await.expect("读取隧道响应");
        assert_eq!(&reply, b"pong");
        proxy_task.await.expect("代理任务正常结束");
    }

    #[tokio::test]
    async fn connect_tcp_reports_proxy_rejection() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定代理测试端口");
        let proxy_address = listener.local_addr().expect("读取代理测试端口");
        let proxy_task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("接受代理连接");
            let mut head = Vec::new();
            let mut buffer = [0u8; 256];
            while !head.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut buffer).await.expect("读取 CONNECT 请求");
                assert!(read > 0, "客户端不应提前关闭 CONNECT 请求");
                head.extend_from_slice(&buffer[..read]);
            }
            stream
                .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                .await
                .expect("写入拒绝响应");
        });
        let snapshot =
            test_snapshot(Url::parse(&format!("http://{proxy_address}/")).expect("代理 URL 合法"));
        let target = Url::parse("wss://api.example.com/realtime").expect("目标 URL 合法");
        let error = connect_tcp_with_snapshot(&target, &snapshot)
            .await
            .expect_err("407 应判失败");
        assert!(error.to_string().contains("HTTP 407"));
        proxy_task.await.expect("代理任务正常结束");
    }

    #[tokio::test]
    async fn connect_tcp_rejects_https_proxy_scheme() {
        let snapshot = test_snapshot(Url::parse("https://127.0.0.1:8443/").expect("代理 URL 合法"));
        let target = Url::parse("wss://api.example.com/realtime").expect("目标 URL 合法");
        let error = connect_tcp_with_snapshot(&target, &snapshot)
            .await
            .expect_err("HTTPS 代理地址应报不支持");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    #[tokio::test]
    async fn connect_tcp_bypasses_proxy_for_loopback_target() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定本地测试端口");
        let address = listener.local_addr().expect("读取测试端口");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("接受连接");
            let mut payload = [0u8; 4];
            stream.read_exact(&mut payload).await.expect("读取载荷");
            assert_eq!(&payload, b"ping");
            stream.write_all(b"pong").await.expect("写回载荷");
        });
        let snapshot = test_snapshot(Url::parse("http://127.0.0.1:1/").expect("代理 URL 合法"));
        let target = Url::parse(&format!("ws://{address}/socket")).expect("目标 URL 合法");
        let mut stream = connect_tcp_with_snapshot(&target, &snapshot)
            .await
            .expect("回环目标应直连");
        stream.write_all(b"ping").await.expect("写入载荷");
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply).await.expect("读取响应");
        assert_eq!(&reply, b"pong");
        server.await.expect("服务端任务正常结束");
    }
}
