//! Gateway HTTP 路由鉴权、管理面识别与审计来源 IP 解析。
//!
//! 从 `gateway_http_routes.rs` 拆出，使路由分派与异步 PBKDF2 鉴权卸载各自保持高内聚且低于单文件行数上限。

use super::super::gateway_http_response::{
    bearer, from_extension, json_error, request_target, unauthorized,
};
use super::super::{GatewayHttpResponse, GatewayHttpState};
use crate::infrastructure::gateway_auth::{GatewayIdentity, query_token};
use crate::infrastructure::gateway_kernel::GatewayContext;
use axum::http::{HeaderMap, Uri};
use axum::response::Response;

/// 管理面路径前缀。
const MANAGEMENT_PATH: &str = "/api/v1/keys";

/// 取对端地址：优先 `X-Forwarded-For` 的第一段，其次 `X-Real-IP`。
///
/// 只在写审计行时使用，**不参与任何鉴权判断**：这些头可以被客户端伪造，
/// 拿它做准入等于把安全策略交给对端。直连（没有反代）时两者都缺失，返回 None。
pub(super) fn peer_address(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
    {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    headers
        .get("x-real-ip")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// 异步解析本次 `/api/v1/*` 请求的身份；当配置了多 Key 存储时将 PBKDF2 校验卸载到阻塞池，
/// 避免同步哈希计算阻塞 Tokio 异步工作线程。
pub(super) async fn identify_route_async(
    state: &GatewayHttpState,
    headers: &HeaderMap,
    uri: &Uri,
) -> Result<GatewayIdentity, Response> {
    let bearer_header = bearer(headers).map(str::to_owned);
    let path = uri.path().to_owned();
    let target = request_target(uri).to_owned();
    let context = state.context.clone();
    let needs_offload = context.key_store().is_some()
        && (bearer_header.is_some() || query_token(&target).is_some());
    if !needs_offload {
        return identify_route_values(&context, &path, &target, bearer_header.as_deref());
    }
    tokio::task::spawn_blocking(move || {
        identify_route_values(&context, &path, &target, bearer_header.as_deref())
    })
    .await
    .unwrap_or_else(|_| Err(json_error(500, "gateway_error")))
}

/// 异步校验 Authorization header（多 Key 时卸载到阻塞池）。
pub(super) async fn authorize_header_async(state: &GatewayHttpState, headers: &HeaderMap) -> bool {
    let Some(header_value) = bearer(headers).map(str::to_owned) else {
        return false;
    };
    if state.context.key_store().is_none() {
        return state.context.authorize_header(Some(&header_value));
    }
    let context = state.context.clone();
    tokio::task::spawn_blocking(move || context.authorize_header(Some(&header_value)))
        .await
        .unwrap_or(false)
}

/// 异步识别 Authorization header 中的身份（不接受查询串凭据，多 Key 时卸载到阻塞池）。
pub(in crate::infrastructure) async fn identify_header_async(
    state: &GatewayHttpState,
    headers: &HeaderMap,
) -> Result<GatewayIdentity, Response> {
    let Some(header_value) = bearer(headers).map(str::to_owned) else {
        return Err(unauthorized());
    };
    if state.context.key_store().is_none() {
        return state
            .context
            .identify_header(Some(&header_value))
            .ok_or_else(unauthorized);
    }
    let context = state.context.clone();
    tokio::task::spawn_blocking(move || {
        context
            .identify_header(Some(&header_value))
            .ok_or_else(unauthorized)
    })
    .await
    .unwrap_or_else(|_| Err(json_error(500, "gateway_error")))
}

/// 异步校验请求凭据（多 Key 时卸载到阻塞池）。
pub(in crate::infrastructure) async fn authorize_request_async(
    state: &GatewayHttpState,
    headers: &HeaderMap,
    uri: &Uri,
) -> bool {
    let header_value = bearer(headers).map(str::to_owned);
    let target = request_target(uri).to_owned();
    if header_value.is_none() && query_token(&target).is_none() {
        return false;
    }
    if state.context.key_store().is_none() {
        return state
            .context
            .authorize_request(header_value.as_deref(), query_token(&target));
    }
    let context = state.context.clone();
    tokio::task::spawn_blocking(move || {
        context.authorize_request(header_value.as_deref(), query_token(&target))
    })
    .await
    .unwrap_or(false)
}

fn identify_route_values(
    context: &GatewayContext,
    path: &str,
    target: &str,
    bearer_header: Option<&str>,
) -> Result<GatewayIdentity, Response> {
    if is_management_route(path) {
        if query_token(target).is_some() {
            return Err(unauthorized());
        }
        return match context.identify_header(bearer_header) {
            Some(GatewayIdentity::SuperAdmin) => Ok(GatewayIdentity::SuperAdmin),
            Some(GatewayIdentity::Key { .. }) => Err(forbidden()),
            None => Err(unauthorized()),
        };
    }
    context
        .identify_request(bearer_header, query_token(target))
        .ok_or_else(unauthorized)
}

fn is_management_route(path: &str) -> bool {
    let decoded = percent_decoded(path);
    let decoded = String::from_utf8_lossy(&decoded);
    management_prefix(path) || management_prefix(decoded.as_ref())
}

fn management_prefix(path: &str) -> bool {
    path == MANAGEMENT_PATH || path.starts_with("/api/v1/keys/")
}

fn percent_decoded(path: &str) -> Vec<u8> {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(byte) = bytes.get(index).copied() {
        if byte == b'%'
            && let Some(value) = bytes
                .get(index + 1)
                .copied()
                .and_then(hex_value)
                .zip(bytes.get(index + 2).copied().and_then(hex_value))
                .map(|(high, low)| (high << 4) | low)
        {
            decoded.push(value);
            index += 3;
            continue;
        }
        decoded.push(byte);
        index += 1;
    }
    decoded
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn forbidden() -> Response {
    from_extension(GatewayHttpResponse::error(
        403,
        "FORBIDDEN",
        "管理面只接受超管凭据，普通 Key 一律拒绝",
        None,
    ))
}
