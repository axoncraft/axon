//! Gateway HTTP 响应构造与请求头读取。
//!
//! 响应体口径与既有契约逐字一致：网关自身错误一律是 `{"error":"<code>"}`，
//! 扩展路由族的未授权与未命中则是统一错误模型。两者都由本模块产出，
//! 处理逻辑里不再出现任何手写的 HTTP 报文拼接。
//!
//! 唯一例外是事件提交被入口策略拒绝：`error` 取值照旧，额外补 `reason` 与
//! `message` 两个字段说明是哪一类不合规。没有这两个字段，客户端只能列出
//! 「内容、附件或时效」三选一的猜测，用户拿不到任何可执行的处置办法。

use crate::infrastructure::gateway_http_handler::GatewayHttpResponse;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::Response;
use std::io::Write as _;

/// 统一错误模型里的未授权文案。
const UNAUTHORIZED_MESSAGE: &str = "未授权访问：缺少或无效的 API Token";
/// 自定义路由族未命中的文案。
const NOT_FOUND_MESSAGE: &str = "未找到指定的接口资源";
/// 触发 gzip 压缩的最小 JSON 响应字节数：小响应压缩只有头开销。
const GZIP_MIN_RESPONSE_BYTES: usize = 1024;

/// 按状态码与已序列化的正文构造响应；状态码非法时退化为 500，不做 panic。
fn raw(status: u16, content_type: HeaderValue, body: Vec<u8>) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() =
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    response
}

/// 网关自身错误响应：`{"error":"<code>"}`。
pub(super) fn json_error(status: u16, code: &str) -> Response {
    raw(
        status,
        HeaderValue::from_static("application/json"),
        serde_json::json!({ "error": code })
            .to_string()
            .into_bytes(),
    )
}

/// 带拒绝原因的错误响应：`{"error":"<code>","reason":"<原因码>","message":"<可读原因>"}`。
///
/// `error` 沿用既有取值，老客户端按它分流的行为一字不变；新增的两个字段只补充
/// 「为什么被拒」，新客户端据此给出确切处置，审计日志据此归集同类拒绝。
pub(super) fn json_error_reason(status: u16, code: &str, reason: &str, message: &str) -> Response {
    raw(
        status,
        HeaderValue::from_static("application/json"),
        serde_json::json!({
            "error": code,
            "reason": reason,
            "message": message,
        })
        .to_string()
        .into_bytes(),
    )
}

/// 统一错误模型响应；字段与顺序由 `serde_json` 保证与既有契约一致。
fn unified_error(status: u16, code: &str, message: &str) -> Response {
    let payload = serde_json::json!({
        "error": {
            "code": code,
            "message": message,
            "details": serde_json::Value::Null,
        }
    });
    raw(
        status,
        HeaderValue::from_static("application/json"),
        payload.to_string().into_bytes(),
    )
}

/// 扩展路由族的未授权响应。
pub(super) fn unauthorized() -> Response {
    unified_error(401, "UNAUTHORIZED", UNAUTHORIZED_MESSAGE)
}

/// 扩展路由族的未命中响应。
pub(super) fn unified_not_found() -> Response {
    unified_error(404, "NOT_FOUND", NOT_FOUND_MESSAGE)
}

/// JSON 成功响应。
pub(super) fn json_ok(value: &impl serde::Serialize) -> Response {
    raw(
        200,
        HeaderValue::from_static("application/json"),
        serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec()),
    )
}

/// 交互提交回执响应。
pub(super) fn accepted(receipt: &impl serde::Serialize) -> Response {
    raw(
        202,
        HeaderValue::from_static("application/json"),
        serde_json::to_vec(receipt).unwrap_or_else(|_| b"{}".to_vec()),
    )
}

/// 把扩展处理器交出的响应搬到 axum 响应上。
///
/// 扩展处理器自带 Content-Type：非法取值退化为 JSON，而不是写出一个畸形响应。
pub(super) fn from_extension(response: GatewayHttpResponse) -> Response {
    from_extension_negotiated(response, false)
}

/// 把扩展处理器交出的响应搬到 axum 响应上，并按客户端协商结果压缩 JSON 正文。
///
/// 只压 `application/json` 且体积达到阈值的响应，二进制媒体与流式响应原样返回；
/// 客户端未声明接受 gzip 时保持原有字节不变，旧版本客户端行为不受影响。
pub(super) fn from_extension_negotiated(
    response: GatewayHttpResponse,
    accepts_gzip: bool,
) -> Response {
    let content_type = HeaderValue::from_str(&response.content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/json"));
    let is_json = content_type
        .to_str()
        .is_ok_and(|value| value.eq_ignore_ascii_case("application/json"));
    if accepts_gzip
        && is_json
        && response.body.len() >= GZIP_MIN_RESPONSE_BYTES
        && let Ok(compressed) = gzip_bytes(&response.body)
    {
        let mut http = raw(response.status, content_type, compressed);
        http.headers_mut()
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        http.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        return http;
    }
    raw(response.status, content_type, response.body)
}

/// 用 gzip 压缩一段响应正文；压缩失败时由调用方回退到原文。
fn gzip_bytes(body: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(
        Vec::with_capacity(body.len() / 2),
        flate2::Compression::fast(),
    );
    encoder.write_all(body)?;
    encoder.finish()
}

/// 请求是否接受 gzip 响应：`Accept-Encoding` 含 `gzip` 或 `*` 且质量值不为 0。
pub(super) fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| {
            let mut parts = token.split(';');
            let encoding = parts.next().unwrap_or("").trim();
            if !encoding.eq_ignore_ascii_case("gzip") && encoding != "*" {
                return false;
            }
            !parts.any(|param| {
                param
                    .trim()
                    .strip_prefix("q=")
                    .and_then(|value| value.parse::<f32>().ok())
                    .is_some_and(|quality| quality <= 0.0)
            })
        })
}

/// 请求头里的 Bearer 凭据。
pub(super) fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
}

/// 请求目标（路径 + 查询串）；查询串缺失时只有路径。
pub(super) fn request_target(uri: &Uri) -> &str {
    uri.path_and_query()
        .map_or_else(|| uri.path(), |target| target.as_str())
}

/// 声明的内容类型（去掉参数部分）。
pub(super) fn media_type(headers: &HeaderMap) -> &str {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map_or("", |value| value.split(';').next().unwrap_or("").trim())
}

/// 声明的请求体长度；缺失或非法即为 None。
pub(super) fn declared_length(headers: &HeaderMap) -> Option<usize> {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<usize>().ok())
}

/// 判断请求头是否可能携带未读正文（非零或无法解析的 Content-Length，或声明了分块传输）。
pub(super) fn request_may_have_body(headers: &HeaderMap) -> bool {
    headers.get(header::CONTENT_LENGTH).is_some_and(|value| {
        value
            .to_str()
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            != Some(0)
    }) || chunked_transfer(headers)
}

/// 在未消费请求体即提前返回响应时关闭连接，避免 keep-alive 复用读到对端仍在发送的正文或触发连接重置。
pub(super) fn close_if_unread_body(mut response: Response, may_have_body: bool) -> Response {
    if may_have_body {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

/// 是否声明了分块传输。
///
/// `Transfer-Encoding` 允许列表形态（`gzip, chunked`），因此逐项比对并忽略大小写；
/// 头缺失或取值非法都按未声明处理，长度缺失才会走到分块判定。
pub(super) fn chunked_transfer(headers: &HeaderMap) -> bool {
    headers
        .get(header::TRANSFER_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("chunked"))
        })
}

/// 请求行与请求头的总字节数；按线上口径估算（请求行也算在内）。
///
/// 口径与既有实现一致：旧实现按已读缓冲区长度判断，缓冲区里既有请求行也有请求头，
/// 因此这里同样把 `方法 目标 HTTP/1.1\r\n` 计入，避免超长请求行绕过上限。
pub(super) fn request_head_bytes(method: &Method, uri: &Uri, headers: &HeaderMap) -> usize {
    let request_line = method.as_str().len() + request_target(uri).len() + " HTTP/1.1\r\n".len();
    request_line
        + headers
            .iter()
            .map(|(name, value)| name.as_str().len() + value.as_bytes().len() + 4)
            .sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use std::io::Read as _;

    #[test]
    fn gateway_errors_keep_the_compact_error_envelope() {
        let response = json_error(404, "not_found");
        assert_eq!(response.status().as_u16(), 404);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .expect("content type"),
            "application/json"
        );
    }

    #[test]
    fn extension_response_with_invalid_content_type_falls_back_to_json() {
        // 带换行的 Content-Type 是响应头注入的典型形态：必须退化成 JSON 而不是照抄。
        let response = from_extension(GatewayHttpResponse {
            status: 200,
            content_type: "application/json\r\nX-Injected: 1".to_owned(),
            body: b"{}".to_vec(),
        });
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .expect("content type"),
            "application/json"
        );
    }

    #[test]
    fn accept_encoding_negotiation_honors_gzip_wildcard_and_zero_quality() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("gzip, deflate, br"),
        );
        assert!(accepts_gzip(&headers));
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("*"));
        assert!(accepts_gzip(&headers));
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("gzip;q=0, deflate"),
        );
        assert!(!accepts_gzip(&headers), "q=0 是明确拒绝");
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("br"));
        assert!(!accepts_gzip(&headers));
    }

    #[test]
    fn negotiated_json_response_is_gzip_encoded_and_roundtrips() {
        let body = serde_json::json!({ "text": "重复正文".repeat(512) })
            .to_string()
            .into_bytes();
        let response = from_extension_negotiated(
            GatewayHttpResponse {
                status: 200,
                content_type: "application/json".to_owned(),
                body: body.clone(),
            },
            true,
        );
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_ENCODING)
                .expect("编码头"),
            "gzip"
        );
        assert_eq!(
            response.headers().get(header::VARY).expect("缓存协商头"),
            "Accept-Encoding"
        );
        let compressed = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("测试运行时")
            .block_on(async { axum::body::to_bytes(response.into_body(), usize::MAX).await })
            .expect("读取响应体");
        let mut decoded = Vec::new();
        GzDecoder::new(compressed.as_ref())
            .read_to_end(&mut decoded)
            .expect("解压 gzip 响应");
        assert_eq!(decoded, body, "gzip 往返必须逐字节还原");

        let plain = from_extension_negotiated(
            GatewayHttpResponse {
                status: 200,
                content_type: "application/json".to_owned(),
                body: body.clone(),
            },
            false,
        );
        assert!(plain.headers().get(header::CONTENT_ENCODING).is_none());
        let plain_bytes = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("测试运行时")
            .block_on(async { axum::body::to_bytes(plain.into_body(), usize::MAX).await })
            .expect("读取响应体");
        assert_eq!(plain_bytes.as_ref(), body.as_slice());
    }
}
