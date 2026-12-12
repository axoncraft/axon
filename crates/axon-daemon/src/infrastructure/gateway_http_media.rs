//! 附件媒体的 Range 流式路由：`GET /api/v1/media`。
//!
//! 移动端 `<video>` 不能带 `Authorization` header，只能把凭据放在 URL 上；
//! `/api/v1/*` 的非管理路由本来就接受查询串凭据，这里沿用同一条通道。
//! 路径只接受「媒体后缀 + 存在的文件」，并限制在调用方给出的根目录内。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use futures_util::stream;

use super::super::gateway_http_response::{
    close_if_unread_body, json_error, json_ok, request_head_bytes, request_may_have_body,
};
use super::super::{BlockingClass, GatewayHttpState, MAX_HEADER_BYTES};
use super::{identify_route_async, run_blocking};
use crate::infrastructure::gateway_kernel::GatewayKernelError;

/// 单次流式读块大小（1 MiB，与设计 §11.1 一致）。
const STREAM_CHUNK_BYTES: usize = 1024 * 1024;
/// 单次 Range 响应的最大字节数（4 MiB）；播放器要更多会继续发下一段。
const MAX_RANGE_BYTES: u64 = 4 * 1024 * 1024;
/// 同时进行的媒体流上限；与 RPC 连接许可隔离，长视频不会占满 RPC 名额。
const MAX_MEDIA_STREAMS: usize = 32;

static MEDIA_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 媒体流计数守卫：流结束或响应构造失败时归还名额。
struct MediaGuard;

impl Drop for MediaGuard {
    fn drop(&mut self) {
        MEDIA_ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// `GET /api/v1/media?root=<目录>&path=<文件名>`。
pub(super) async fn media_stream(
    State(state): State<Arc<GatewayHttpState>>,
    request: Request,
) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    if MEDIA_ACTIVE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= MAX_MEDIA_STREAMS {
        MEDIA_ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        return close_if_unread_body(json_error(429, "gateway_busy"), may_have_body);
    }
    let media_guard = MediaGuard;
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

    let query = MediaQuery::parse(parts.uri.query());
    let (Some(root), Some(name)) = (query.root, query.path) else {
        return close_if_unread_body(
            json_error_with_message(400, "missing_parameter", "root 与 path 都是必填参数"),
            may_have_body,
        );
    };
    let Some((path, mime, total, modified)) = resolve_media(&root, &name) else {
        return close_if_unread_body(
            json_error_with_message(404, "not_found", "媒体不存在或不是可播放的文件"),
            may_have_body,
        );
    };
    let range_header = parts
        .headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let if_range = parts
        .headers
        .get(header::IF_RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);

    let origin = parts
        .headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    run_blocking(&state, BlockingClass::Read, move || {
        open_media_reader(
            path,
            mime,
            total,
            modified,
            origin.as_deref(),
            range_header.as_deref(),
            if_range.as_deref(),
            media_guard,
        )
    })
    .await
}

/// 媒体路由的查询参数。
#[derive(Debug, Default)]
struct MediaQuery {
    /// 媒体所在目录。
    root: Option<String>,
    /// 目录内的文件名。
    path: Option<String>,
}

impl MediaQuery {
    /// 解析查询串；重复键以最后一个为准。
    fn parse(raw: Option<&str>) -> Self {
        let mut query = Self::default();
        if let Some(raw) = raw {
            for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
                match key.as_ref() {
                    "root" => query.root = Some(value.into_owned()),
                    "path" => query.path = Some(value.into_owned()),
                    _ => {}
                }
            }
        }
        query
    }
}

/// `GET /api/v1/media/chunk?root=<目录>&path=<文件名>&offset=<字节>&limit=<字节>`。
///
/// 穿透隧道只能传 JSON，不能传二进制流；移动端播放器经本地代理把每个 Range
/// 拆成这里的分块请求，单块上限 1 MiB，回执 base64 编码。
pub(super) async fn media_chunk(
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

    let query = MediaChunkQuery::parse(parts.uri.query());
    let (Some(root), Some(name)) = (query.root, query.path) else {
        return close_if_unread_body(
            json_error_with_message(400, "missing_parameter", "root 与 path 都是必填参数"),
            may_have_body,
        );
    };
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(512 * 1024).clamp(1, 1024 * 1024);

    run_blocking(&state, BlockingClass::Read, move || {
        let _permit = permit;
        read_chunk_response(&root, &name, offset, limit)
    })
    .await
}

/// 媒体分块路由的查询参数。
#[derive(Debug, Default)]
struct MediaChunkQuery {
    /// 媒体所在目录。
    root: Option<String>,
    /// 目录内的文件名。
    path: Option<String>,
    /// 起始字节偏移。
    offset: Option<u64>,
    /// 单次读取上限。
    limit: Option<usize>,
}

impl MediaChunkQuery {
    /// 解析查询串；重复键以最后一个为准。
    fn parse(raw: Option<&str>) -> Self {
        let mut query = Self::default();
        if let Some(raw) = raw {
            for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
                match key.as_ref() {
                    "root" => query.root = Some(value.into_owned()),
                    "path" => query.path = Some(value.into_owned()),
                    "offset" => query.offset = value.trim().parse().ok(),
                    "limit" => query.limit = value.trim().parse().ok(),
                    _ => {}
                }
            }
        }
        query
    }
}

/// 读取一段媒体字节并返回 base64 回执。
fn read_chunk_response(root: &str, name: &str, offset: u64, limit: usize) -> Response {
    let Some((path, mime, total, _modified)) = resolve_media(root, name) else {
        return json_error_with_message(404, "not_found", "媒体不存在或不是可播放的文件");
    };
    if offset > total {
        return json_error_with_message(416, "range_not_satisfiable", "请求的偏移超出文件总长度");
    }
    let to_read = usize::try_from((total - offset).min(limit as u64)).unwrap_or(limit);
    let mut file = match File::open(&path) {
        Ok(file) => file,
        Err(error) => {
            return json_error_with_message(
                500,
                "media_read_failed",
                &format!("打开媒体文件失败：{error}"),
            );
        }
    };
    if let Err(error) = file.seek(SeekFrom::Start(offset)) {
        return json_error_with_message(
            500,
            "media_read_failed",
            &format!("定位媒体文件失败：{error}"),
        );
    }
    let mut buffer = vec![0u8; to_read];
    if let Err(error) = file.read_exact(&mut buffer) {
        return json_error_with_message(
            500,
            "media_read_failed",
            &format!("读取媒体文件失败：{error}"),
        );
    }
    use base64::Engine as _;
    let data_base64 = base64::engine::general_purpose::STANDARD.encode(&buffer);
    let eof = offset.saturating_add(to_read as u64) >= total;
    json_ok(&serde_json::json!({
        "offset": offset,
        "length": to_read,
        "totalBytes": total,
        "mime": mime,
        "eof": eof,
        "dataBase64": data_base64,
    }))
}
/// 校验媒体路径：只接受根目录内的单个文件名，且后缀必须是已知媒体。
/// 媒体元数据缓存有效期：覆盖播放器连续 Range 的间隔，文件变化最多晚 2 秒。
const MEDIA_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(2);

/// 一次媒体路径解析的结果，避免每个 Range 都重新 canonicalize 与探测魔数。
struct CachedMedia {
    canonical: PathBuf,
    mime: &'static str,
    total: u64,
    modified: u64,
    checked_at: std::time::SystemTime,
}

static MEDIA_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, CachedMedia>>,
> = std::sync::OnceLock::new();

/// 校验媒体路径：只接受根目录内的单个文件名，且后缀必须是已知媒体。
fn resolve_media(root: &str, name: &str) -> Option<(PathBuf, &'static str, u64, u64)> {
    if name.is_empty() || name.contains("..") || name.contains('/') || name.contains('\\') {
        return None;
    }
    let key = format!("{root}\u{0}{name}");
    let cache = MEDIA_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(map) = cache.lock()
        && let Some(entry) = map.get(&key)
        && entry
            .checked_at
            .elapsed()
            .map(|elapsed| elapsed < MEDIA_CACHE_TTL)
            .unwrap_or(false)
    {
        return Some((
            entry.canonical.clone(),
            entry.mime,
            entry.total,
            entry.modified,
        ));
    }
    let canonical_root = Path::new(root).canonicalize().ok()?;
    let path = canonical_root.join(name).canonicalize().ok()?;
    if !path.starts_with(&canonical_root) {
        return None;
    }
    let mime = media_mime(&path)?;
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 {
        return None;
    }
    if !media_magic_matches(&path, mime) {
        return None;
    }
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    if let Ok(mut map) = cache.lock() {
        if map.len() >= 256 {
            map.clear();
        }
        map.insert(
            key,
            CachedMedia {
                canonical: path.clone(),
                mime,
                total: metadata.len(),
                modified,
                checked_at: std::time::SystemTime::now(),
            },
        );
    }
    Some((path, mime, metadata.len(), modified))
}

/// 扩展名与内容魔数一致性校验：只放行确实是对应媒体的文件。
fn media_magic_matches(path: &Path, mime: &str) -> bool {
    use std::io::Read as _;
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut head = [0u8; 16];
    let Ok(read) = file.read(&mut head) else {
        return false;
    };
    let head = &head[..read];
    match mime {
        "audio/mpeg" => {
            head.starts_with(b"ID3")
                || (head.len() >= 2 && head[0] == 0xFF && (head[1] & 0xE0) == 0xE0)
        }
        "audio/wav" => head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WAVE",
        "audio/mp4" | "video/mp4" | "video/x-m4v" | "video/quicktime" => {
            head.len() >= 8
                && matches!(
                    &head[4..8],
                    b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide" | b"skip"
                )
        }
        "audio/aac" => head.len() >= 2 && head[0] == 0xFF && (head[1] & 0xF6) == 0xF0,
        "audio/ogg" | "video/ogg" => head.starts_with(b"OggS"),
        "audio/flac" => head.starts_with(b"fLaC"),
        "audio/opus" => head.starts_with(b"OggS") || head.starts_with(b"OpusHead"),
        "video/webm" => head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        _ => true,
    }
}

/// 按扩展名判定媒体类型；不是音视频时返回 `None`。
fn media_mime(path: &Path) -> Option<&'static str> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "m4a" => Some("audio/mp4"),
        "aac" => Some("audio/aac"),
        "ogg" | "oga" => Some("audio/ogg"),
        "flac" => Some("audio/flac"),
        "opus" => Some("audio/opus"),
        "mp4" => Some("video/mp4"),
        "m4v" => Some("video/x-m4v"),
        "webm" => Some("video/webm"),
        "mov" => Some("video/quicktime"),
        "ogv" => Some("video/ogg"),
        _ => None,
    }
}

/// 允许读取媒体路由的页面来源：只认 Tauri 自身页面。
fn is_trusted_media_origin(origin: &str) -> bool {
    matches!(
        origin,
        "http://tauri.localhost" | "https://tauri.localhost" | "tauri://localhost"
    )
}

/// 打开媒体文件并返回流式响应；无 Range 时只给首段 206，播放器会继续按区间拉取。
fn open_media_reader(
    path: PathBuf,
    mime: &'static str,
    total: u64,
    modified: u64,
    origin: Option<&str>,
    range_header: Option<&str>,
    if_range: Option<&str>,
    media_guard: MediaGuard,
) -> Response {
    let etag = format!("\"{total}-{modified}\"");
    let if_range_mismatch = if_range.is_some_and(|value| value != etag);
    let range_header = if if_range_mismatch {
        None
    } else {
        range_header
    };
    let (start, end) = match range_header {
        Some(raw) => match parse_byte_range(raw, total) {
            ByteRange::Satisfiable(start, end) => (
                start,
                end.min(start.saturating_add(MAX_RANGE_BYTES - 1))
                    .min(total.saturating_sub(1)),
            ),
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
            ByteRange::Ignore => (0, total.saturating_sub(1).min(MAX_RANGE_BYTES - 1)),
        },
        None => {
            if if_range_mismatch {
                (0, total.saturating_sub(1))
            } else {
                (0, total.saturating_sub(1).min(MAX_RANGE_BYTES - 1))
            }
        }
    };
    let status = if if_range_mismatch {
        StatusCode::OK
    } else {
        StatusCode::PARTIAL_CONTENT
    };

    let mut file = match File::open(&path) {
        Ok(file) => file,
        Err(error) => {
            return json_error_with_message(
                500,
                "media_read_failed",
                &format!("打开媒体文件失败：{error}"),
            );
        }
    };
    if let Err(error) = file.seek(SeekFrom::Start(start)) {
        return json_error_with_message(
            500,
            "media_read_failed",
            &format!("定位媒体文件失败：{error}"),
        );
    }

    let length = end.saturating_sub(start).saturating_add(1);
    let stream = stream::unfold(
        (
            Some(file),
            vec![0u8; STREAM_CHUNK_BYTES],
            length,
            media_guard,
        ),
        |(file_opt, mut buf, left, media_guard)| async move {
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
                        "media truncated before declared content-length",
                    )),
                    (None, Vec::new(), 0, media_guard),
                )),
                Ok(Ok((file, buf, count))) => {
                    let chunk = Bytes::copy_from_slice(&buf[..count]);
                    let next_left = left.saturating_sub(count as u64);
                    Some((
                        Ok::<Bytes, std::io::Error>(chunk),
                        (Some(file), buf, next_left, media_guard),
                    ))
                }
                Ok(Err(error)) => Some((Err(error), (None, Vec::new(), 0, media_guard))),
                Err(error) => Some((
                    Err(std::io::Error::other(error.to_string())),
                    (None, Vec::new(), 0, media_guard),
                )),
            }
        },
    );

    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(mime) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    if let Some(origin) = origin.filter(|value| is_trusted_media_origin(value))
        && let Ok(value) = HeaderValue::from_str(origin)
    {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    if let Ok(value) = HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, value);
    }
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    if status == StatusCode::PARTIAL_CONTENT
        && let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}"))
    {
        headers.insert(header::CONTENT_RANGE, value);
    }
    response
}

/// `Range` 头的解析结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteRange {
    /// 无法识别的范围单位：按无 `Range` 处理（RFC 9110 §14.2 要求忽略）。
    Ignore,
    /// 可满足的闭区间。
    Satisfiable(u64, u64),
    /// 语法无效、多区间或整段越界：回 416。
    Rejected,
}

/// 解析 HTTP `Range: bytes=...` 单段请求，返回三态结论。
fn parse_byte_range(header_value: &str, total: u64) -> ByteRange {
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

/// 带中文原因的 JSON 错误。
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

#[cfg(test)]
mod tests {
    use super::{ByteRange, MAX_RANGE_BYTES, media_mime, parse_byte_range, resolve_media};

    /// 与 client-core 共用的媒体规则向量；改这里必须同时过两端的测试。
    const MEDIA_RULES: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/media_rules.json"
    ));

    #[test]
    fn shared_media_rules_match_gateway() {
        let rules: serde_json::Value =
            serde_json::from_str(MEDIA_RULES).expect("测试向量是合法 JSON");
        for item in rules["suffixes"].as_array().expect("suffixes") {
            let path = item["path"].as_str().expect("path");
            let mime = item["mime"].as_str().expect("mime");
            assert_eq!(media_mime(std::path::Path::new(path)), Some(mime), "{path}");
        }
        for item in rules["ranges"].as_array().expect("ranges") {
            let header = item["header"].as_str().expect("header");
            let total = item["total"].as_u64().expect("total");
            match item["outcome"].as_str().expect("outcome") {
                "satisfiable" => {
                    let start = item["start"].as_u64().expect("start");
                    let end = item["end"].as_u64().expect("end");
                    let ByteRange::Satisfiable(actual_start, actual_end) =
                        parse_byte_range(header, total)
                    else {
                        panic!("{header} 应可满足");
                    };
                    let capped = actual_end.min(actual_start.saturating_add(MAX_RANGE_BYTES - 1));
                    assert_eq!((actual_start, capped), (start, end), "{header}");
                }
                "rejected" => {
                    assert_eq!(
                        parse_byte_range(header, total),
                        ByteRange::Rejected,
                        "{header}"
                    );
                }
                "ignore" => {
                    assert_eq!(
                        parse_byte_range(header, total),
                        ByteRange::Ignore,
                        "{header}"
                    );
                }
                other => panic!("未知 outcome：{other}"),
            }
        }
    }

    #[test]
    fn resolves_only_media_inside_the_root() {
        let root = std::env::temp_dir().join(format!("axon-media-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("建临时目录");
        let mut media = b"\0\0\0\x08ftyp".to_vec();
        media.extend_from_slice(b"0123456789");
        std::fs::write(root.join("clip.mp4"), &media).expect("写临时媒体");
        let root_text = root.to_string_lossy().to_string();
        let (path, mime, total, _modified) =
            resolve_media(&root_text, "clip.mp4").expect("可播放媒体");
        assert_eq!(mime, "video/mp4");
        assert_eq!(total, 18);
        assert!(path.ends_with("clip.mp4"));
        assert!(resolve_media(&root_text, "../clip.mp4").is_none());
        assert!(resolve_media(&root_text, "notes.txt").is_none());
        std::fs::remove_dir_all(&root).ok();
    }
}
