//! 隧道逻辑流向本机 Daemon HTTP/WebSocket 回环入口的透明代理。
//!
//! 安全边界：原样透传客户端提供的 `Authorization` 请求头与路径，绝不在代理层注入
//! 超管密钥或豁免鉴权；网关多 Key 与普通 Key 权限裁决完全保留在 Daemon 路由层。

use std::net::SocketAddr;

use axon_tunnel_protocol::{
    FrameKind, MuxFrame, StreamHttpResponseHead, StreamKind, StreamOpenRequest, StreamPriority,
    WS_FLAG_BINARY, WS_FLAG_FIN,
};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};

const MAX_PROXY_HTTP_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_WS_REASSEMBLY_BYTES: usize = 16 * 1024 * 1024;
const LOCAL_PROXY_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// 传给本机 HTTP 流代理任务的请求体分段信号。
pub(crate) enum HttpBodyChunk {
    Data(Vec<u8>),
    Eof,
    Reset,
}

/// 执行单条 HTTP 逻辑流代理：收集请求体 -> 请求本机 HTTP 网关 -> 回写响应头与分片体。
pub(crate) async fn handle_http_stream(
    local_addr: SocketAddr,
    stream_id: u32,
    request: StreamOpenRequest,
    mut body_rx: mpsc::Receiver<HttpBodyChunk>,
    outbound_tx: mpsc::Sender<MuxFrame>,
) {
    let priority = if request.path.starts_with("/api/v1/attachments") {
        StreamPriority::Bulk
    } else {
        StreamPriority::Interactive
    };
    if let Err(reason) = validate_http_open_request(&request) {
        send_error_response(
            &outbound_tx,
            stream_id,
            priority,
            400,
            "invalid_request",
            &reason,
        )
        .await;
        return;
    }

    let mut body = Vec::new();
    let mut completed = false;
    while let Some(chunk) = body_rx.recv().await {
        match chunk {
            HttpBodyChunk::Data(bytes) => {
                if body.len().saturating_add(bytes.len()) > MAX_PROXY_HTTP_BODY_BYTES {
                    send_error_response(
                        &outbound_tx,
                        stream_id,
                        priority,
                        413,
                        "payload_too_large",
                        "请求体超过隧道单次转发上限",
                    )
                    .await;
                    return;
                }
                body.extend_from_slice(&bytes);
            }
            HttpBodyChunk::Eof => {
                completed = true;
                break;
            }
            HttpBodyChunk::Reset => return,
        }
    }
    if !completed {
        return;
    }

    match forward_http_to_local(local_addr, &request, &body).await {
        Ok((head, resp_body)) => {
            let Ok(head_bytes) = serde_json::to_vec(&head) else {
                send_reset(&outbound_tx, stream_id).await;
                return;
            };
            if outbound_tx
                .send(MuxFrame {
                    kind: FrameKind::OpenStream,
                    priority,
                    flags: 0,
                    stream_id,
                    payload: head_bytes,
                })
                .await
                .is_err()
            {
                return;
            }
            if !resp_body.is_empty() {
                for frame in MuxFrame::chunk_stream_data(stream_id, priority, 0, &resp_body) {
                    if outbound_tx.send(frame).await.is_err() {
                        return;
                    }
                }
            }
            let _ = outbound_tx
                .send(MuxFrame {
                    kind: FrameKind::StreamClose,
                    priority,
                    flags: 0,
                    stream_id,
                    payload: Vec::new(),
                })
                .await;
        }
        Err(message) => {
            send_error_response(
                &outbound_tx,
                stream_id,
                StreamPriority::Interactive,
                502,
                "local_gateway_unreachable",
                &message,
            )
            .await;
        }
    }
}

async fn send_error_response(
    outbound_tx: &mpsc::Sender<MuxFrame>,
    stream_id: u32,
    priority: StreamPriority,
    status: u16,
    error_code: &str,
    message: &str,
) {
    let err_head = StreamHttpResponseHead {
        status,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
    };
    let body_json = serde_json::json!({
        "error": error_code,
        "message": message,
    })
    .to_string();
    if let Ok(head_bytes) = serde_json::to_vec(&err_head) {
        let _ = outbound_tx
            .send(MuxFrame {
                kind: FrameKind::OpenStream,
                priority,
                flags: 0,
                stream_id,
                payload: head_bytes,
            })
            .await;
        for frame in MuxFrame::chunk_stream_data(stream_id, priority, 0, body_json.as_bytes()) {
            let _ = outbound_tx.send(frame).await;
        }
        let _ = outbound_tx
            .send(MuxFrame {
                kind: FrameKind::StreamClose,
                priority,
                flags: 0,
                stream_id,
                payload: Vec::new(),
            })
            .await;
    } else {
        send_reset(outbound_tx, stream_id).await;
    }
}

/// 执行单条 WebSocket 或 Voice 逻辑流双向代理。
pub(crate) async fn handle_websocket_stream(
    local_addr: SocketAddr,
    stream_id: u32,
    request: StreamOpenRequest,
    mut inbound_rx: mpsc::Receiver<MuxFrame>,
    outbound_tx: mpsc::Sender<MuxFrame>,
) {
    let priority = if request.kind == StreamKind::Voice {
        StreamPriority::Voice
    } else {
        StreamPriority::Interactive
    };
    if !is_valid_request_path(&request.path) || validate_headers(&request.headers).is_err() {
        let err_head = StreamHttpResponseHead {
            status: 400,
            headers: Vec::new(),
        };
        if let Ok(payload) = serde_json::to_vec(&err_head) {
            let _ = outbound_tx
                .send(MuxFrame {
                    kind: FrameKind::OpenStream,
                    priority,
                    flags: 0,
                    stream_id,
                    payload,
                })
                .await;
        }
        send_reset(&outbound_tx, stream_id).await;
        return;
    }
    let path = request.path.clone();
    let ws_url = format!("ws://{local_addr}{path}");
    let Ok(mut ws_req) = ws_url.into_client_request() else {
        send_reset(&outbound_tx, stream_id).await;
        return;
    };
    for (name, val) in &request.headers {
        let lower = name.to_ascii_lowercase();
        if is_stripped_hop_or_proxy_header(&lower)
            || matches!(
                lower.as_str(),
                "sec-websocket-key" | "sec-websocket-version" | "sec-websocket-extensions"
            )
        {
            continue;
        }
        if let (Ok(h_name), Ok(h_val)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(val),
        ) {
            ws_req.headers_mut().insert(h_name, h_val);
        }
    }

    let (ws_stream, _) =
        match axon_proxy::tokio_net::connect_websocket(ws_req, None, false, None).await {
            Ok(pair) => pair,
            Err(error) => {
                let err_head = StreamHttpResponseHead {
                    status: classify_ws_error_status(&error),
                    headers: Vec::new(),
                };
                if let Ok(payload) = serde_json::to_vec(&err_head) {
                    let _ = outbound_tx
                        .send(MuxFrame {
                            kind: FrameKind::OpenStream,
                            priority,
                            flags: 0,
                            stream_id,
                            payload,
                        })
                        .await;
                }
                send_reset(&outbound_tx, stream_id).await;
                return;
            }
        };

    let ack = StreamHttpResponseHead {
        status: 101,
        headers: Vec::new(),
    };
    let Ok(ack_bytes) = serde_json::to_vec(&ack) else {
        send_reset(&outbound_tx, stream_id).await;
        return;
    };
    if outbound_tx
        .send(MuxFrame {
            kind: FrameKind::OpenStream,
            priority,
            flags: 0,
            stream_id,
            payload: ack_bytes,
        })
        .await
        .is_err()
    {
        return;
    }

    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let mut ws_reassembly: Vec<u8> = Vec::new();
    let mut ws_reassembly_binary: Option<bool> = None;

    loop {
        tokio::select! {
            from_mux = inbound_rx.recv() => {
                match from_mux {
                    Some(frame) if frame.kind == FrameKind::StreamData => {
                        let is_binary = (frame.flags & WS_FLAG_BINARY) != 0;
                        if let Some(expected_bin) = ws_reassembly_binary
                            && expected_bin != is_binary
                        {
                            send_reset(&outbound_tx, stream_id).await;
                            let _ = ws_tx.close().await;
                            break;
                        }
                        ws_reassembly_binary = Some(is_binary);
                        if ws_reassembly.len().saturating_add(frame.payload.len()) > MAX_WS_REASSEMBLY_BYTES {
                            send_reset(&outbound_tx, stream_id).await;
                            let _ = ws_tx.close().await;
                            break;
                        }
                        ws_reassembly.extend_from_slice(&frame.payload);
                        if (frame.flags & WS_FLAG_FIN) == 0 {
                            continue;
                        }
                        let assembled = std::mem::take(&mut ws_reassembly);
                        let msg_binary = ws_reassembly_binary.take().unwrap_or(is_binary);
                        let msg = if msg_binary {
                            WsMessage::Binary(assembled.into())
                        } else {
                            let Ok(text) = String::from_utf8(assembled) else {
                                send_reset(&outbound_tx, stream_id).await;
                                let _ = ws_tx.close().await;
                                break;
                            };
                            WsMessage::Text(text.into())
                        };
                        if ws_tx.send(msg).await.is_err() {
                            break;
                        }
                    }
                    Some(frame) if matches!(frame.kind, FrameKind::StreamClose | FrameKind::StreamReset) => {
                        let _ = ws_tx.close().await;
                        break;
                    }
                    None => {
                        let _ = ws_tx.close().await;
                        break;
                    }
                    Some(_) => {}
                }
            }
            from_ws = ws_rx.next() => {
                match from_ws {
                    Some(Ok(WsMessage::Text(text))) => {
                        for frame in MuxFrame::chunk_ws_message(stream_id, priority, false, text.as_bytes()) {
                            if outbound_tx.send(frame).await.is_err() {
                                return;
                            }
                        }
                    }
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        for frame in MuxFrame::chunk_ws_message(stream_id, priority, true, &bytes) {
                            if outbound_tx.send(frame).await.is_err() {
                                return;
                            }
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_) | WsMessage::Frame(_))) => {}
                }
            }
        }
    }

    let _ = outbound_tx
        .send(MuxFrame {
            kind: FrameKind::StreamClose,
            priority,
            flags: 0,
            stream_id,
            payload: Vec::new(),
        })
        .await;
}

fn classify_ws_error_status(error: &tokio_tungstenite::tungstenite::Error) -> u16 {
    if let tokio_tungstenite::tungstenite::Error::Http(resp) = error {
        return resp.status().as_u16();
    }
    502
}

async fn send_reset(tx: &mpsc::Sender<MuxFrame>, stream_id: u32) {
    let _ = tx
        .send(MuxFrame {
            kind: FrameKind::StreamReset,
            priority: StreamPriority::Control,
            flags: 0,
            stream_id,
            payload: Vec::new(),
        })
        .await;
}

async fn forward_http_to_local(
    local_addr: SocketAddr,
    request: &StreamOpenRequest,
    body: &[u8],
) -> Result<(StreamHttpResponseHead, Vec<u8>), String> {
    let mut stream = tokio::time::timeout(LOCAL_PROXY_IO_TIMEOUT, TcpStream::connect(local_addr))
        .await
        .map_err(|_| format!("连接本机 Gateway HTTP {local_addr} 超时"))?
        .map_err(|error| format!("连接本机 Gateway HTTP {local_addr} 失败：{error}"))?;
    let mut raw_req = format!(
        "{} {} HTTP/1.1\r\nHost: {local_addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        request.method.trim(),
        request.path,
        body.len()
    );
    for (name, val) in &request.headers {
        let trimmed_name = name.trim();
        let lower = trimmed_name.to_ascii_lowercase();
        if is_stripped_hop_or_proxy_header(&lower) {
            continue;
        }
        raw_req.push_str(&format!("{trimmed_name}: {}\r\n", val.trim()));
    }
    raw_req.push_str("\r\n");

    let write_res = tokio::time::timeout(LOCAL_PROXY_IO_TIMEOUT, async {
        stream.write_all(raw_req.as_bytes()).await?;
        if !body.is_empty() {
            stream.write_all(body).await?;
        }
        stream.flush().await
    })
    .await
    .map_err(|_| "写入本机 HTTP 请求超时".to_owned())?;
    write_res.map_err(|error| format!("写入本机 HTTP 请求失败：{error}"))?;

    let mut raw_resp = Vec::with_capacity(4096);
    let read_res = tokio::time::timeout(
        LOCAL_PROXY_IO_TIMEOUT,
        stream
            .take((MAX_PROXY_HTTP_BODY_BYTES + 64 * 1024) as u64)
            .read_to_end(&mut raw_resp),
    )
    .await
    .map_err(|_| "读取本机 HTTP 响应超时".to_owned())?;
    read_res.map_err(|error| format!("读取本机 HTTP 响应失败：{error}"))?;
    if raw_resp.len() > MAX_PROXY_HTTP_BODY_BYTES + 64 * 1024 {
        return Err("本机 HTTP 响应体超过上限".to_owned());
    }
    parse_http_response(&raw_resp)
}

pub(crate) fn validate_http_open_request(request: &StreamOpenRequest) -> Result<(), String> {
    let method = request.method.trim();
    if !is_valid_http_token(method) || method.len() > 16 {
        return Err("HTTP 方法名包含非法字符".to_owned());
    }
    if !is_valid_request_path(&request.path) {
        return Err("HTTP 请求路径非法".to_owned());
    }
    validate_headers(&request.headers)
}

fn is_valid_http_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn is_valid_request_path(path: &str) -> bool {
    path.starts_with('/') && path.len() <= 8192 && path.bytes().all(|b| b > 0x20 && b != 0x7f)
}

fn validate_headers(headers: &[(String, String)]) -> Result<(), String> {
    let mut content_length_val: Option<usize> = None;
    let mut has_transfer_encoding = false;
    for (name, val) in headers {
        let trimmed_name = name.trim();
        if !is_valid_http_token(trimmed_name) {
            return Err("请求头字段名非法".to_owned());
        }
        if val
            .bytes()
            .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7f)
        {
            return Err("请求头字段值包含非法控制字符".to_owned());
        }
        let lower = trimmed_name.to_ascii_lowercase();
        if lower == "content-length" {
            let parsed = val
                .trim()
                .parse::<usize>()
                .map_err(|_| "Content-Length 取值非法".to_owned())?;
            if let Some(prev) = content_length_val
                && prev != parsed
            {
                return Err("存在冲突的多重 Content-Length 请求头".to_owned());
            }
            content_length_val = Some(parsed);
        } else if lower == "transfer-encoding" {
            has_transfer_encoding = true;
        }
    }
    if has_transfer_encoding && content_length_val.is_some() {
        return Err("同时包含 Transfer-Encoding 与 Content-Length 请求头".to_owned());
    }
    Ok(())
}

fn is_stripped_hop_or_proxy_header(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "x-forwarded-for"
            | "x-forwarded-host"
            | "x-forwarded-proto"
            | "x-forwarded-port"
            | "x-real-ip"
            | "forwarded"
    )
}

fn parse_http_response(raw: &[u8]) -> Result<(StreamHttpResponseHead, Vec<u8>), String> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "本机 HTTP 响应缺少头结束符".to_owned())?;
    let head_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| "本机 HTTP 响应缺少状态行".to_owned())?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("本机 HTTP 状态行非法：{status_line}"))?;

    let mut headers = Vec::new();
    let mut is_chunked = false;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let trimmed_name = name.trim().to_owned();
            let trimmed_val = val.trim().to_owned();
            if trimmed_name.eq_ignore_ascii_case("transfer-encoding")
                && trimmed_val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
                continue;
            }
            if !trimmed_name.eq_ignore_ascii_case("connection") {
                headers.push((trimmed_name, trimmed_val));
            }
        }
    }

    let body_slice = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked_body(body_slice)?
    } else {
        body_slice.to_vec()
    };
    Ok((StreamHttpResponseHead { status, headers }, body))
}

fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    let mut saw_zero_chunk = false;
    while cursor < raw.len() {
        let Some(rel_end) = raw[cursor..].windows(2).position(|w| w == b"\r\n") else {
            return Err("Chunked 响应缺少块分隔换行符".to_owned());
        };
        let size_line = String::from_utf8_lossy(&raw[cursor..cursor + rel_end]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("Chunked 长度非法：{size_hex}"))?;
        cursor += rel_end + 2;
        if chunk_len == 0 {
            saw_zero_chunk = true;
            break;
        }
        let end = cursor
            .checked_add(chunk_len)
            .ok_or_else(|| "Chunked 长度溢出".to_owned())?;
        if end > raw.len() {
            return Err("Chunked 响应体被截断".to_owned());
        }
        out.extend_from_slice(&raw[cursor..end]);
        if raw.get(end..end + 2) != Some(b"\r\n") {
            return Err("Chunked 块末尾缺少 CRLF".to_owned());
        }
        cursor = end + 2;
    }
    if !saw_zero_chunk {
        return Err("Chunked 响应缺少结束 0 块".to_owned());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_request_validation_rejects_smuggling_and_crlf_headers() {
        let crlf_req = StreamOpenRequest {
            kind: StreamKind::Http,
            method: "GET".to_owned(),
            path: "/api/v1/meta".to_owned(),
            headers: vec![("x-test".to_owned(), "ok\r\nX-Evil: 1".to_owned())],
        };
        assert!(validate_http_open_request(&crlf_req).is_err());

        let bad_path = StreamOpenRequest {
            kind: StreamKind::Http,
            method: "GET".to_owned(),
            path: "/api/v1/meta HTTP/1.1\r\n".to_owned(),
            headers: Vec::new(),
        };
        assert!(validate_http_open_request(&bad_path).is_err());

        let cl_te = StreamOpenRequest {
            kind: StreamKind::Http,
            method: "POST".to_owned(),
            path: "/api/v1/meta".to_owned(),
            headers: vec![
                ("Content-Length".to_owned(), "10".to_owned()),
                ("Transfer-Encoding".to_owned(), "chunked".to_owned()),
            ],
        };
        assert!(validate_http_open_request(&cl_te).is_err());

        assert!(decode_chunked_body(b"5\r\nhello\r\n").is_err());
        assert_eq!(
            decode_chunked_body(b"5\r\nhello\r\n0\r\n\r\n").expect("完整分块应通过"),
            b"hello"
        );
    }
}
