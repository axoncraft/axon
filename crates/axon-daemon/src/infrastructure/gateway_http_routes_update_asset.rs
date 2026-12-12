//! 发布渠道代理下载接口：`GET /api/v1/update/asset` 与 `GET /api/v1/update/asset/chunk`。
//!
//! 移动端优先直连 GitHub 下载；当手机侧网络无法直连 GitHub 或用户主动选择
//! 经主机代理下载时，由 daemon 服务端代为拉取并完成 SHA-256 校验与本地缓存，
//! 再向客户端提供标准 HTTP Range 流式下载或面向穿透隧道的 JSON Base64 分块下载。
//!
//! 安全边界：本接口绝不接受客户端传入的任意 URL，下载目标完全由服务端查询官方
//! Release 元数据决定。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use base64::Engine as _;
use futures_util::stream;
use serde::Serialize;

use super::super::gateway_http_response::{
    close_if_unread_body, json_error, json_ok, request_head_bytes, request_may_have_body,
};
use super::super::{BlockingClass, GatewayHttpState, MAX_HEADER_BYTES};
use super::update_cache::{CachedAsset, prepare_cached_asset_async};
use super::update_check::Channel;
use super::{identify_route_async, run_blocking};
use crate::infrastructure::gateway_kernel::{GatewayConnectionPermit, GatewayKernelError};

/// 服务端流式回传单次读块大小（256 KiB）。
const STREAM_CHUNK_BYTES: usize = 256 * 1024;
/// 隧道分块接口默认块大小（512 KiB）。
const DEFAULT_TUNNEL_CHUNK_BYTES: usize = 512 * 1024;
/// 隧道分块接口单次最大块大小（1 MiB）。
const MAX_TUNNEL_CHUNK_BYTES: usize = 1024 * 1024;

#[derive(Debug, Default)]
struct AssetQuery {
    channel: Option<String>,
    version: Option<String>,
}

#[derive(Debug, Default)]
struct AssetChunkQuery {
    channel: Option<String>,
    version: Option<String>,
    offset: Option<u64>,
    limit: Option<usize>,
}

/// 隧道分块响应载荷。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AssetChunkDto {
    version: String,
    filename: String,
    total_bytes: u64,
    sha256: String,
    offset: u64,
    length: usize,
    eof: bool,
    data_base64: String,
}

/// `GET /api/v1/update/asset?channel=mobile`。
pub(super) async fn update_asset(
    State(state): State<Arc<GatewayHttpState>>,
    request: Request,
) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    let permit = match state.context.try_acquire_connection() {
        Ok(permit) => permit,
        Err(GatewayKernelError::ConnectionLimitReached(_)) => {
            return close_if_unread_body(json_error(429, "gateway_busy"), may_have_body);
        }
        Err(_) => {
            return close_if_unread_body(json_error(503, "gateway_unavailable"), may_have_body);
        }
    };
    let (parts, _body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return close_if_unread_body(json_error(431, "headers_too_large"), may_have_body);
    }
    if parts.method != Method::GET {
        return close_if_unread_body(json_error(405, "method_not_allowed"), may_have_body);
    }
    if let Err(response) = identify_route_async(&state, &parts.headers, &parts.uri).await {
        return close_if_unread_body(response, may_have_body);
    }

    let query = parse_asset_query(parts.uri.query());
    let channel = parse_proxy_channel(query.channel.as_deref());
    let range_header = parts
        .headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);

    let asset = match prepare_cached_asset_async(channel, query.version.as_deref()).await {
        Ok(asset) => asset,
        Err((status, message)) => {
            return close_if_unread_body(
                json_error_with_message(status, "update_asset_failed", &message),
                may_have_body,
            );
        }
    };

    let open_result = run_blocking(&state, BlockingClass::Read, move || {
        open_asset_reader(asset, range_header.as_deref(), permit)
    })
    .await;

    if open_result.status().as_u16() >= 400 {
        close_if_unread_body(open_result, may_have_body)
    } else {
        open_result
    }
}

/// `GET /api/v1/update/asset/chunk?channel=mobile&offset=0&limit=524288`。
pub(super) async fn update_asset_chunk(
    State(state): State<Arc<GatewayHttpState>>,
    request: Request,
) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    let permit = match state.context.try_acquire_connection() {
        Ok(permit) => permit,
        Err(GatewayKernelError::ConnectionLimitReached(_)) => {
            return close_if_unread_body(json_error(429, "gateway_busy"), may_have_body);
        }
        Err(_) => {
            return close_if_unread_body(json_error(503, "gateway_unavailable"), may_have_body);
        }
    };
    let (parts, _body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return close_if_unread_body(json_error(431, "headers_too_large"), may_have_body);
    }
    if parts.method != Method::GET {
        return close_if_unread_body(json_error(405, "method_not_allowed"), may_have_body);
    }
    if let Err(response) = identify_route_async(&state, &parts.headers, &parts.uri).await {
        return close_if_unread_body(response, may_have_body);
    }

    let query = match parse_chunk_query(parts.uri.query()) {
        Ok(query) => query,
        Err(message) => {
            return close_if_unread_body(
                json_error_with_message(400, "invalid_query", &message),
                may_have_body,
            );
        }
    };
    let channel = parse_proxy_channel(query.channel.as_deref());
    let offset = query.offset.unwrap_or(0);
    let limit = clamp_chunk_limit(query.limit);

    let asset = match prepare_cached_asset_async(channel, query.version.as_deref()).await {
        Ok(asset) => asset,
        Err((status, message)) => {
            return close_if_unread_body(
                json_error_with_message(status, "update_asset_failed", &message),
                may_have_body,
            );
        }
    };

    run_blocking(&state, BlockingClass::Read, move || {
        let _permit = permit;
        read_chunk_response(asset, offset, limit)
    })
    .await
}

fn parse_asset_query(raw_query: Option<&str>) -> AssetQuery {
    let mut query = AssetQuery::default();
    if let Some(raw) = raw_query {
        for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
            match key.as_ref() {
                "channel" => query.channel = Some(value.into_owned()),
                "version" => query.version = Some(value.into_owned()),
                _ => {}
            }
        }
    }
    query
}

fn parse_chunk_query(raw_query: Option<&str>) -> Result<AssetChunkQuery, String> {
    let mut query = AssetChunkQuery::default();
    if let Some(raw) = raw_query {
        for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
            match key.as_ref() {
                "channel" => query.channel = Some(value.into_owned()),
                "version" => query.version = Some(value.into_owned()),
                "offset" => {
                    let parsed = value
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| "offset 参数必须是无符号整数".to_owned())?;
                    query.offset = Some(parsed);
                }
                "limit" => {
                    let parsed = value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| "limit 参数必须是正整数".to_owned())?;
                    query.limit = Some(parsed);
                }
                _ => {}
            }
        }
    }
    Ok(query)
}

fn read_chunk_response(asset: CachedAsset, offset: u64, limit: usize) -> Response {
    if offset > asset.total_bytes {
        return json_error_with_message(416, "range_not_satisfiable", "请求的偏移超出文件总长度");
    }
    let mut file = match File::open(&asset.path) {
        Ok(file) => file,
        Err(error) => {
            return json_error_with_message(
                500,
                "cache_read_failed",
                &format!("打开缓存文件失败：{error}"),
            );
        }
    };
    if let Err(error) = file.seek(SeekFrom::Start(offset)) {
        return json_error_with_message(
            500,
            "cache_read_failed",
            &format!("定位缓存文件失败：{error}"),
        );
    }
    let remaining = usize::try_from(asset.total_bytes.saturating_sub(offset)).unwrap_or(limit);
    let to_read = remaining.min(limit);
    let mut buffer = vec![0u8; to_read];
    if let Err(error) = file.read_exact(&mut buffer) {
        return json_error_with_message(
            500,
            "cache_read_failed",
            &format!("读取缓存文件失败：{error}"),
        );
    }
    let eof = offset.saturating_add(to_read as u64) >= asset.total_bytes;
    let data_base64 = base64::engine::general_purpose::STANDARD.encode(&buffer);
    json_ok(&AssetChunkDto {
        version: asset.version,
        filename: asset.filename,
        total_bytes: asset.total_bytes,
        sha256: asset.sha256,
        offset,
        length: to_read,
        eof,
        data_base64,
    })
}

fn parse_proxy_channel(raw: Option<&str>) -> Channel {
    match raw {
        Some(value) if !value.trim().is_empty() => Channel::parse(Some(value)),
        _ => Channel::Mobile,
    }
}

fn json_error_with_message(status: u16, code: &str, message: &str) -> Response {
    let body = serde_json::json!({
        "error": code,
        "message": message,
    })
    .to_string()
    .into_bytes();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() =
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

fn open_asset_reader(
    asset: CachedAsset,
    range_header: Option<&str>,
    permit: GatewayConnectionPermit,
) -> Response {
    let total = asset.total_bytes;
    let parsed = match range_header {
        Some(raw) => parse_byte_range(raw, total),
        None => ByteRange::Ignore,
    };
    let (status, start, end) = match parsed {
        ByteRange::Satisfiable(start, end) => (StatusCode::PARTIAL_CONTENT, start, end),
        ByteRange::Rejected => {
            let mut response = json_error_with_message(
                416,
                "range_not_satisfiable",
                "请求的 Range 无效或超出文件范围",
            );
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}")) {
                response.headers_mut().insert(header::CONTENT_RANGE, value);
            }
            return response;
        }
        ByteRange::Ignore if total == 0 => {
            return json_error_with_message(502, "empty_asset", "安装包缓存为空");
        }
        ByteRange::Ignore => (StatusCode::OK, 0, total - 1),
    };

    let mut file = match File::open(&asset.path) {
        Ok(file) => file,
        Err(error) => {
            return json_error_with_message(
                500,
                "cache_read_failed",
                &format!("打开缓存文件失败：{error}"),
            );
        }
    };
    if let Err(error) = file.seek(SeekFrom::Start(start)) {
        return json_error_with_message(
            500,
            "cache_read_failed",
            &format!("定位缓存文件失败：{error}"),
        );
    }

    let length = end.saturating_sub(start).saturating_add(1);
    let stream = stream::unfold(
        (Some(file), vec![0u8; STREAM_CHUNK_BYTES], length, permit),
        |(file_opt, mut buf, left, permit)| async move {
            if left == 0 {
                return None;
            }
            let mut file = file_opt?;
            let to_read = usize::try_from(left.min(buf.len() as u64)).unwrap_or(STREAM_CHUNK_BYTES);
            let read_result = tokio::task::spawn_blocking(move || {
                let count = file.read(&mut buf[..to_read])?;
                Ok::<(File, Vec<u8>, usize), std::io::Error>((file, buf, count))
            })
            .await;

            match read_result {
                Ok(Ok((_file, _buf, 0))) => Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "cached asset truncated before declared content-length",
                    )),
                    (None, Vec::new(), 0, permit),
                )),
                Ok(Ok((file, buf, count))) => {
                    let chunk = Bytes::copy_from_slice(&buf[..count]);
                    let next_left = left.saturating_sub(count as u64);
                    Some((
                        Ok::<Bytes, std::io::Error>(chunk),
                        (Some(file), buf, next_left, permit),
                    ))
                }
                Ok(Err(error)) => Some((Err(error), (None, Vec::new(), 0, permit))),
                Err(error) => Some((
                    Err(std::io::Error::other(error.to_string())),
                    (None, Vec::new(), 0, permit),
                )),
            }
        },
    );

    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    let content_type = if asset.filename.to_ascii_lowercase().ends_with(".apk") {
        "application/vnd.android.package-archive"
    } else {
        "application/octet-stream"
    };
    if let Ok(value) = HeaderValue::from_str(content_type) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    if status == StatusCode::PARTIAL_CONTENT
        && let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}"))
    {
        headers.insert(header::CONTENT_RANGE, value);
    }
    if !asset.sha256.is_empty() {
        if let Ok(value) = HeaderValue::from_str(&asset.sha256) {
            headers.insert("x-axon-sha256", value);
        }
        if let Ok(value) = HeaderValue::from_str(&format!("\"{}\"", asset.sha256)) {
            headers.insert(header::ETAG, value);
        }
    }
    if let Ok(value) = HeaderValue::from_str(&asset.filename) {
        headers.insert("x-axon-asset-name", value);
    }
    if let Ok(value) = HeaderValue::from_str(&asset.version) {
        headers.insert("x-axon-version", value);
    }
    response
}

/// 限制单次隧道分块大小。
pub(super) fn clamp_chunk_limit(raw: Option<usize>) -> usize {
    raw.unwrap_or(DEFAULT_TUNNEL_CHUNK_BYTES)
        .clamp(1, MAX_TUNNEL_CHUNK_BYTES)
}

/// `Range` 头的解析结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ByteRange {
    /// 无法识别的范围单位：按无 `Range` 处理（RFC 9110 §14.2 要求忽略）。
    Ignore,
    /// 可满足的闭区间。
    Satisfiable(u64, u64),
    /// 语法无效、多区间或整段越界：回 416。
    Rejected,
}

/// 解析 HTTP `Range: bytes=...` 单段请求，返回三态结论。
pub(super) fn parse_byte_range(header_value: &str, total: u64) -> ByteRange {
    let Some(spec) = header_value.trim().strip_prefix("bytes=") else {
        return ByteRange::Ignore;
    };
    let spec = spec.trim();
    if spec.contains(',') {
        return ByteRange::Rejected;
    }
    let Some((start_raw, end_raw)) = spec.split_once('-') else {
        return ByteRange::Rejected;
    };
    let start_raw = start_raw.trim();
    let end_raw = end_raw.trim();
    if start_raw.is_empty() {
        let Ok(suffix) = end_raw.parse::<u64>() else {
            return ByteRange::Rejected;
        };
        if suffix == 0 || total == 0 {
            return ByteRange::Rejected;
        }
        return ByteRange::Satisfiable(total.saturating_sub(suffix), total - 1);
    }
    let Ok(start) = start_raw.parse::<u64>() else {
        return ByteRange::Rejected;
    };
    if start >= total {
        return ByteRange::Rejected;
    }
    if end_raw.is_empty() {
        return ByteRange::Satisfiable(start, total - 1);
    }
    let Ok(end) = end_raw.parse::<u64>() else {
        return ByteRange::Rejected;
    };
    if end < start {
        return ByteRange::Rejected;
    }
    ByteRange::Satisfiable(start, end.min(total - 1))
}

#[cfg(test)]
mod tests {
    use super::super::update_cache::safe_segment;
    use super::{ByteRange, clamp_chunk_limit, parse_byte_range, parse_chunk_query};

    #[test]
    fn parses_valid_and_invalid_byte_ranges() {
        assert_eq!(
            parse_byte_range("bytes=0-99", 200),
            ByteRange::Satisfiable(0, 99)
        );
        assert_eq!(
            parse_byte_range("bytes=100-", 200),
            ByteRange::Satisfiable(100, 199)
        );
        assert_eq!(
            parse_byte_range("bytes=100-999", 200),
            ByteRange::Satisfiable(100, 199)
        );
        assert_eq!(
            parse_byte_range("bytes=-50", 200),
            ByteRange::Satisfiable(150, 199)
        );
        assert_eq!(
            parse_byte_range("bytes=-500", 200),
            ByteRange::Satisfiable(0, 199)
        );
        assert_eq!(parse_byte_range("bytes=abc", 200), ByteRange::Rejected);
        assert_eq!(parse_byte_range("bytes=200-", 200), ByteRange::Rejected);
        assert_eq!(parse_byte_range("bytes=50-10", 200), ByteRange::Rejected);
        assert_eq!(parse_byte_range("bytes=0-1,2-3", 200), ByteRange::Rejected);
        assert_eq!(parse_byte_range("bytes=-0", 200), ByteRange::Rejected);
        assert_eq!(parse_byte_range("bytes=0-1", 0), ByteRange::Rejected);
        assert_eq!(parse_byte_range("items=0-1", 200), ByteRange::Ignore);
    }

    #[test]
    fn validates_safe_path_segments() {
        assert_eq!(safe_segment("0.0.8"), Some("0.0.8"));
        assert_eq!(
            safe_segment("axon-0.0.8-aarch64.apk"),
            Some("axon-0.0.8-aarch64.apk")
        );
        assert!(safe_segment("..").is_none());
        assert!(safe_segment(".hidden").is_none());
        assert!(safe_segment("../etc").is_none());
        assert!(safe_segment("").is_none());
    }

    #[test]
    fn clamps_tunnel_chunk_limit() {
        assert_eq!(clamp_chunk_limit(None), 512 * 1024);
        assert_eq!(clamp_chunk_limit(Some(0)), 1);
        assert_eq!(clamp_chunk_limit(Some(10 * 1024 * 1024)), 1024 * 1024);
    }

    #[test]
    fn rejects_invalid_chunk_query_integers() {
        assert!(parse_chunk_query(Some("channel=mobile&offset=abc")).is_err());
        assert!(parse_chunk_query(Some("channel=mobile&limit=xyz")).is_err());
        let ok = parse_chunk_query(Some("channel=mobile&version=0.0.8&offset=1024&limit=4096"))
            .expect("合法查询应解析");
        assert_eq!(ok.version.as_deref(), Some("0.0.8"));
        assert_eq!(ok.offset, Some(1024));
        assert_eq!(ok.limit, Some(4096));
    }
}
