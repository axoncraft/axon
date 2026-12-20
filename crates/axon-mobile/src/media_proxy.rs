//! 移动端媒体本地回环代理。
//!
//! `<video>` 只认 HTTP 与 `Range`；隧道档案没有可直连的 HTTP 地址，所以这里在
//! `127.0.0.1` 起一个最小 HTTP/1.1 服务，把播放器的每个区间请求拆成网关的
//! `/api/v1/media/chunk` 分块。直连与隧道共用同一条 JSON 通道，不额外改隧道协议。

use std::io::{BufRead, BufReader, Read as _, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::OnceLock;

use axon_client_core::conversation::attachment::{MediaChunkError, read_media_chunk};

/// 已启动的代理端口；未启动时返回 `None`。
static PORT: OnceLock<u16> = OnceLock::new();
/// 回环服务的进程级随机凭据；同设备其他进程无法猜中。
static TOKEN: OnceLock<String> = OnceLock::new();

/// 已启动的代理端口。
#[must_use]
pub fn port() -> Option<u16> {
    PORT.get().copied()
}

/// 回环服务的进程级随机凭据。
#[must_use]
pub fn token() -> Option<&'static str> {
    TOKEN.get().map(String::as_str)
}

/// 启动回环媒体代理；重复调用只启动一次。
pub fn ensure_started() {
    if PORT.get().is_some() {
        return;
    }
    let Ok(listener) = TcpListener::bind(("127.0.0.1", 0)) else {
        return;
    };
    let Ok(address) = listener.local_addr() else {
        return;
    };
    if PORT.set(address.port()).is_err() {
        return;
    }
    let _ = TOKEN.set(generate_token());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else {
                continue;
            };
            std::thread::spawn(move || handle_connection(stream));
        }
    });
}

/// 请求头读取超时。
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// 响应体写入超时；穿透链路分块转发可能跨越数秒，5 秒会把起播直接打断。
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// 请求行与单个请求头的长度上限。
const MAX_LINE_BYTES: usize = 8 * 1024;
/// 请求头总长度上限。
const MAX_HEADER_BYTES: usize = 32 * 1024;
/// 同时处理的播放器连接上限。
const MAX_CONCURRENT: usize = 64;

/// 单行读取失败。
#[derive(Debug, PartialEq, Eq)]
enum LineReadError {
    /// 底层读失败；调用方直接断开。
    Io,
    /// 读到 `limit` 字节仍无换行。
    TooLarge,
}

/// 最多读 `limit` 字节；读到 `limit + 1` 仍无换行即判超限，避免无界分配。
fn read_line_capped<R: BufRead>(reader: &mut R, limit: usize) -> Result<String, LineReadError> {
    let mut line = String::new();
    reader
        .by_ref()
        .take(limit as u64 + 1)
        .read_line(&mut line)
        .map_err(|_| LineReadError::Io)?;
    if line.len() > limit {
        return Err(LineReadError::TooLarge);
    }
    Ok(line)
}

static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 连接计数守卫：线程退出时归还名额。
struct ActiveGuard;

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// 处理一条播放器连接。
fn handle_connection(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    if ACTIVE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= MAX_CONCURRENT {
        ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        write_error(&mut stream, 503, "too_many_connections", "媒体代理连接已满");
        return;
    }
    let _guard = ActiveGuard;
    let Ok(clone) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(clone);
    let request_line = match read_line_capped(&mut reader, MAX_LINE_BYTES) {
        Ok(line) => line,
        Err(LineReadError::Io) => return,
        Err(LineReadError::TooLarge) => {
            write_error(&mut stream, 431, "request_too_large", "请求行过长");
            return;
        }
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    if method != "GET" {
        write_error(&mut stream, 405, "method_not_allowed", "只支持 GET");
        return;
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/media" {
        write_error(&mut stream, 404, "not_found", "未知路径");
        return;
    }
    let mut root = String::new();
    let mut name = String::new();
    let mut provided_token = String::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "root" => root = value.into_owned(),
            "path" => name = value.into_owned(),
            "token" => provided_token = value.into_owned(),
            _ => {}
        }
    }
    // 鉴权排在读请求头之前：未授权的本机进程连一个字节的 header 都不该被受理。
    let Some(expected) = token() else {
        write_error(&mut stream, 503, "proxy_unavailable", "媒体代理尚未就绪");
        return;
    };
    if provided_token != expected {
        write_error(&mut stream, 403, "forbidden", "媒体代理凭据不匹配");
        return;
    }
    if root.is_empty() || name.is_empty() {
        write_error(
            &mut stream,
            400,
            "missing_parameter",
            "root 与 path 都是必填参数",
        );
        return;
    }
    let mut range_header = None;
    let mut header_bytes = 0usize;
    loop {
        let line = match read_line_capped(&mut reader, MAX_LINE_BYTES) {
            Ok(line) => line,
            Err(LineReadError::Io) => return,
            Err(LineReadError::TooLarge) => {
                write_error(&mut stream, 431, "request_too_large", "请求头过长");
                return;
            }
        };
        header_bytes = header_bytes.saturating_add(line.len());
        if header_bytes > MAX_HEADER_BYTES {
            write_error(&mut stream, 431, "request_too_large", "请求头过长");
            return;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Some(value) = lower
            .starts_with("range:")
            .then(|| {
                trimmed
                    .split_once(':')
                    .map(|(_, value)| value.trim().to_owned())
            })
            .flatten()
        {
            range_header = Some(value);
        }
    }
    let path = std::path::Path::new(&root).join(&name);
    let Some(path) = path.to_str() else {
        write_error(&mut stream, 400, "invalid_path", "媒体路径不是合法 UTF-8");
        return;
    };
    let chunk = match read_media_chunk(path, range_header.as_deref()) {
        Ok(chunk) => chunk,
        Err(MediaChunkError::NotSatisfiable { total }) => {
            write_range_error(&mut stream, total);
            return;
        }
        Err(error) => {
            write_error(&mut stream, 502, "media_read_failed", &error.to_string());
            return;
        }
    };
    if chunk.bytes.is_empty() {
        write_error(
            &mut stream,
            416,
            "range_not_satisfiable",
            "请求的区间没有数据",
        );
        return;
    }
    let end = chunk.start + chunk.bytes.len() as u64 - 1;
    let head = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
         Content-Range: bytes {}-{end}/{}\r\nAccept-Ranges: bytes\r\n\
         Cache-Control: private, max-age=3600\r\nConnection: close\r\n\r\n",
        chunk.mime,
        chunk.bytes.len(),
        chunk.start,
        chunk.total,
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&chunk.bytes);
    let _ = stream.flush();
}

/// 写一条纯文本错误响应。
fn write_error(stream: &mut TcpStream, status: u16, code: &str, message: &str) {
    let body = format!("{code}: {message}");
    let reason = match status {
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        416 => "Range Not Satisfiable",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Bad Gateway",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

/// 写一条 416，带 `Content-Range: bytes */total`。
fn write_range_error(stream: &mut TcpStream, total: u64) {
    let body = "range_not_satisfiable: 请求区间超出文件大小";
    let head = format!(
        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Range: bytes */{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

/// 用纳秒时钟、进程号与静态地址派生一个不可预测的凭据。
fn generate_token() -> String {
    use sha2::{Digest as _, Sha256};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let address = (&PORT as *const OnceLock<u16>) as usize;
    let mut hasher = Sha256::new();
    hasher.update(nanos.to_le_bytes());
    hasher.update(address.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::{LineReadError, read_line_capped};
    use std::io::Cursor;

    #[test]
    fn overlong_line_without_newline_is_rejected() {
        let input = vec![b'a'; 8 * 1024 + 1];
        let mut reader = Cursor::new(input);
        assert_eq!(
            read_line_capped(&mut reader, 8 * 1024),
            Err(LineReadError::TooLarge)
        );
    }

    #[test]
    fn normal_line_with_newline_is_read() {
        let mut reader = Cursor::new(b"Range: bytes=0-\r\n".to_vec());
        assert_eq!(
            read_line_capped(&mut reader, 8 * 1024).unwrap(),
            "Range: bytes=0-\r\n"
        );
    }
}
