//! 传输层读体上限回归：超过 ureq 默认 10 MiB 的网关响应必须完整读回。

use super::{DirectHttpWsTransport, GatewayTransport};
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::time::Duration;

/// 起一个只应答一次的本地 HTTP 服务，返回地址与请求线程句柄。
fn serve_once(body: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定本地端口");
    let address = listener.local_addr().expect("读取本地地址");
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("接受连接");
        let mut request = [0_u8; 2048];
        let _ = stream.read(&mut request);
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).expect("写出响应头");
        stream.write_all(&body).expect("写出响应体");
        stream.flush().expect("刷新响应");
    });
    (format!("http://{address}/large"), handle)
}

#[test]
fn direct_transport_reads_responses_larger_than_ureq_default_limit() {
    // 12 MiB 响应体：恰好越过 ureq read_to_string 默认 10 MiB 上限。
    let payload = vec![b'x'; 12 * 1024 * 1024];
    let (url, server) = serve_once(payload.clone());
    let (status, body) = DirectHttpWsTransport
        .get(&url, None, Duration::from_secs(10))
        .expect("超过 10 MiB 的网关响应必须可读");
    server.join().expect("服务线程正常结束");
    assert_eq!(status, 200);
    assert_eq!(body.len(), payload.len(), "响应体不得被截断");
    assert!(body.bytes().all(|byte| byte == b'x'));
}

#[test]
fn direct_transport_decompresses_gzip_encoded_json_response() {
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write as _;

    let body = br#"{"events":[]}"#.to_vec();
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&body).expect("压缩测试正文");
    let compressed = encoder.finish().expect("完成 gzip 压缩");

    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定本地端口");
    let address = listener.local_addr().expect("读取本地地址");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("接受连接");
        let mut request = vec![0_u8; 4096];
        let read = stream.read(&mut request).expect("读取请求");
        assert!(
            String::from_utf8_lossy(&request[..read])
                .to_ascii_lowercase()
                .contains("accept-encoding: gzip"),
            "启用 gzip 特性后客户端必须协商接受 gzip"
        );
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            compressed.len()
        );
        stream.write_all(head.as_bytes()).expect("写出响应头");
        stream.write_all(&compressed).expect("写出响应体");
        stream.flush().expect("刷新响应");
    });
    let url = format!("http://{address}/gzip");
    let (status, text) = DirectHttpWsTransport
        .get(&url, None, Duration::from_secs(10))
        .expect("gzip 响应必须自动解压");
    server.join().expect("服务线程正常结束");
    assert_eq!(status, 200);
    assert_eq!(text, r#"{"events":[]}"#);
}
