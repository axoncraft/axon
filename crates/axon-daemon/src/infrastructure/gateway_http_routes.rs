//! Gateway HTTP 路由、准入与访问日志。
//!
//! HTTP 语义（路径匹配、方法、连接管理）全部交给 axum；这里只保留网关自己的
//! 准入规则与业务分派。同步业务统一在线程池执行，运行时的 IO 线程不再被
//! 慢请求占住，因此单个慢请求不会堵住其后所有请求。

use super::gateway_http_events::{GatewayRoute, audit_submit_rejection, normalized_event};
use super::gateway_http_notifications::{NOTIFICATIONS_ITEM_PATH, NOTIFICATIONS_PATH};
use super::gateway_http_notifications_http::{dismiss_notification, notifications_collection};
use super::gateway_http_response::{
    accepted, accepts_gzip, bearer, chunked_transfer, close_if_unread_body, declared_length,
    from_extension_negotiated, json_error, json_error_reason, json_ok, media_type,
    request_head_bytes, request_may_have_body, unauthorized, unified_not_found,
};
use super::gateway_route_limits::{BodyAdmission, admit_body, body_limit};
use super::{
    BlockingClass, GatewayHttpState, MAX_HEADER_BYTES, SATURATION_WAIT, SLOW_REQUEST_MS,
    WsSessionGuard,
};
use crate::infrastructure::gateway_auth::KeyClientInfo;
use crate::infrastructure::gateway_kernel::GatewayKernelError;
use crate::infrastructure::gateway_websocket::{
    GatewayWsSocket, MAX_WS_FRAME_BYTES, MAX_WS_MESSAGE_BYTES, serve_ws_session,
};
use axum::Router;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::middleware::{self, Next};
use axum::response::IntoResponse;

/// 读数之间饱和（读池排队超时）的累计次数。
static READ_SATURATION_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 提交侧饱和（提交池排队超时）的累计次数。
static SUBMIT_SATURATION_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
use axum::response::Response;
use axum::routing::any;
use std::sync::Arc;
use std::time::Instant;

/// 路由鉴权与管理面判定子模块。
#[path = "gateway_http_routes_auth.rs"]
mod auth;
/// 会话级固定接口：上下文快照与静默轮次收口。
#[path = "gateway_session_endpoints.rs"]
mod session_endpoints;
/// 发布渠道代理下载：供移动端直连/穿透隧道流式拉取安装包。
#[path = "gateway_http_routes_update_asset.rs"]
mod update_asset;
/// 发布渠道代理下载缓存：异步单飞、磁盘索引与流式写盘校验。
#[path = "gateway_http_routes_update_cache.rs"]
mod update_cache;
/// 发布渠道升级检测：最新 Release 与按渠道挑资产。
#[path = "gateway_http_routes_update.rs"]
mod update_check;

/// 附件媒体的 Range 流式路由。
#[path = "gateway_http_media.rs"]
mod media;

use auth::{authorize_header_async, identify_route_async, peer_address};
pub(in crate::infrastructure) use auth::{authorize_request_async, identify_header_async};

/// 构造网关路由。
pub(super) fn router(state: Arc<GatewayHttpState>, max_body_bytes: usize) -> Router {
    Router::new()
        .route("/gateway/v1/events", any(event_generic))
        .route("/gateway/v1/events/{provider}", any(event_envelope))
        .route("/gateway/v1/events/{provider}/raw", any(event_raw))
        .route(NOTIFICATIONS_PATH, any(notifications_collection))
        .route(NOTIFICATIONS_ITEM_PATH, any(dismiss_notification))
        .route(
            "/gateway/v1/interactions/{interaction_id}",
            any(interaction),
        )
        .route("/gateway/v1/pair/redeem", any(pair_redeem))
        .route("/gateway/v1/ws", any(gateway_ws_upgrade))
        .route("/api/v1/voice", any(super::gateway_voice::voice_ws))
        .route("/api/v1/media", any(media::media_stream))
        .route("/api/v1/media/chunk", any(media::media_chunk))
        .route(
            "/api/v1/mobile/push/ws",
            any(super::gateway_mobile_push_ws::mobile_push_ws),
        )
        .route(
            "/api/v1/voice/status",
            any(super::gateway_voice_tts::voice_status),
        )
        .route(
            "/api/v1/voice/tts",
            any(super::gateway_voice_tts::voice_tts),
        )
        .route(
            "/api/v1/voice/cue",
            any(super::gateway_voice_tts::voice_cue),
        )
        .route("/api/v1/update/check", any(update_check::update_check))
        .route("/api/v1/update/asset", any(update_asset::update_asset))
        .route(
            "/api/v1/update/asset/chunk",
            any(update_asset::update_asset_chunk),
        )
        .route("/api/v1/{*rest}", any(custom))
        .route(
            "/api/v1/sessions/{session_id}/context-snapshot",
            any(session_endpoints::context_snapshot),
        )
        .route(
            "/api/v1/sessions/{session_id}/live",
            any(session_endpoints::live),
        )
        .route(
            "/api/v1/sessions/{session_id}/settle-silent-turn",
            any(session_endpoints::settle_silent_turn),
        )
        .fallback(unknown)
        .with_state(Arc::clone(&state))
        .layer(middleware::from_fn_with_state(state, access_log))
        .layer(DefaultBodyLimit::max(max_body_bytes))
}

/// 访问日志：状态码、耗时与慢请求标记落在同一行，偶发卡顿事后可归因。
///
/// 分级：只有服务端错误（5xx）记 WARNING；慢请求与客户端 4xx 记 INFO 并带
/// `slow=true` 便于检索；快速成功的 2xx 降为 DEBUG，桌面端轮询占绝大多数，
/// 实测单日 8600 余条，全量落 INFO 会把真告警淹没并把日志文件推到 MB 级。
/// 需要全量访问日志时把 log_level 调到 debug 即可。
async fn access_log(
    State(state): State<Arc<GatewayHttpState>>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method().as_str().to_owned();
    let path = request.uri().path().to_owned();
    let started = Instant::now();
    let response = next.run(request).await;
    let elapsed_ms = started.elapsed().as_millis();
    let status = response.status().as_u16();
    let slow = elapsed_ms >= SLOW_REQUEST_MS;
    let level = if status >= 500 {
        "WARNING"
    } else if slow || status >= 400 {
        "INFO"
    } else {
        "DEBUG"
    };
    state.log_access(
        level,
        &format!(
            "gateway-http method={method} path={path} status={status} elapsed_ms={elapsed_ms} slow={slow}"
        ),
    );
    response
}

async fn gateway_ws_upgrade(
    State(state): State<Arc<GatewayHttpState>>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if !authorize_header_async(&state, &headers).await {
        return unauthorized();
    }
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(rejection) => return rejection.into_response(),
    };
    let context = state.context.clone();
    let stop = Arc::clone(&state.stop);
    let session_guard = WsSessionGuard::enter(&state);
    upgrade
        .max_frame_size(MAX_WS_FRAME_BYTES)
        .max_message_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            let _session_guard = session_guard;
            if let Err(error) = serve_ws_session(GatewayWsSocket::Axum(socket), context, stop).await
            {
                axon_logger::debug(&format!("[gateway-http-ws] 会话结束 原因={error}"));
            }
        })
}

const MAX_PAIR_REDEEM_BODY_BYTES: usize = 4 * 1024;

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PairRedeemBody {
    #[serde(default)]
    pair_token: Option<String>,
    #[serde(default)]
    device_name: Option<String>,
    #[serde(default)]
    device_tag: Option<String>,
    #[serde(default)]
    device_model: Option<String>,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    os_version: Option<String>,
    #[serde(default)]
    app_version: Option<String>,
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// 移动端扫描配对二维码后，凭一次性 `pairToken` 兑换受限普通 Key。
async fn pair_redeem(State(state): State<Arc<GatewayHttpState>>, request: Request) -> Response {
    let socket_ip = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|axum::extract::ConnectInfo(address)| address.ip());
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
    let socket_peer = socket_ip.map(|ip| ip.to_string());
    let (parts, body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return close_if_unread_body(json_error(431, "headers_too_large"), may_have_body);
    }
    if parts.method != Method::POST {
        return close_if_unread_body(json_error(405, "method_not_allowed"), may_have_body);
    }
    if !media_type(&parts.headers).eq_ignore_ascii_case("application/json") {
        return close_if_unread_body(json_error(415, "content_type_required"), may_have_body);
    }
    let Some(declared) = declared_length(&parts.headers) else {
        return close_if_unread_body(json_error(411, "content_length_required"), may_have_body);
    };
    if declared > MAX_PAIR_REDEEM_BODY_BYTES {
        return close_if_unread_body(json_error(413, "body_too_large"), may_have_body);
    }
    let allowed = state
        .pair_redeem_limiter
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .check_and_record(socket_ip);
    if !allowed {
        return close_if_unread_body(json_error(429, "rate_limited"), may_have_body);
    }
    let bearer_token = bearer(&parts.headers)
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let peer = peer_address(&parts.headers).or(socket_peer);
    let body = match axum::body::to_bytes(body, MAX_PAIR_REDEEM_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => return close_if_unread_body(json_error(413, "body_too_large"), true),
    };
    let job_state = Arc::clone(&state);
    run_blocking(&state, BlockingClass::Submit, move || {
        let _permit = permit;
        let (Some(pairing_store), Some(key_store)) = (
            job_state.pairing_store.as_ref(),
            job_state.context.key_store(),
        ) else {
            return json_error(503, "pairing_unavailable");
        };
        let parsed: PairRedeemBody = if body.is_empty() {
            PairRedeemBody::default()
        } else {
            let Ok(parsed) = serde_json::from_slice(&body) else {
                return json_error(400, "invalid_json");
            };
            parsed
        };
        let Some(token) = bearer_token
            .or(parsed.pair_token)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
        else {
            return json_error(401, "pairing_token_invalid");
        };
        let request_id = parsed
            .request_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let invalid_request_id = request_id.is_some_and(|request_id| {
            request_id.len() > 64
                || !request_id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        });
        if invalid_request_id {
            return json_error(400, "invalid_request_id");
        }
        let client_info = KeyClientInfo {
            platform: parsed.platform,
            os_version: parsed.os_version,
            app_version: parsed.app_version,
        };
        let client_info = (!client_info.is_empty()).then_some(&client_info);
        match pairing_store.redeem_with_request_id(
            &token,
            &key_store,
            super::PairingDevice {
                name: parsed.device_name.as_deref(),
                tag: parsed.device_tag.as_deref(),
                model: parsed.device_model.as_deref(),
            },
            client_info,
            peer.as_deref(),
            request_id,
        ) {
            Ok(issued) => json_ok(&serde_json::json!({
                "id": issued.id,
                "label": issued.label,
                "plaintext": issued.plaintext,
                "createdAtMs": unix_now_ms(),
            })),
            Err(super::GatewayPairingError::InvalidOrExpired) => {
                json_error(401, "pairing_token_invalid")
            }
            Err(error) => {
                job_state.log_access(
                    "WARNING",
                    &format!("gateway-http pair_redeem 内部失败：{error}"),
                );
                json_error(500, "pairing_failed")
            }
        }
    })
    .await
}

async fn event_generic(State(state): State<Arc<GatewayHttpState>>, request: Request) -> Response {
    serve_route(state, request, GatewayRoute::Generic).await
}

async fn event_envelope(
    State(state): State<Arc<GatewayHttpState>>,
    Path(provider): Path<String>,
    request: Request,
) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    match GatewayRoute::provider(&provider, false) {
        Some(route) => serve_route(state, request, route).await,
        None => close_if_unread_body(json_error(404, "not_found"), may_have_body),
    }
}

async fn event_raw(
    State(state): State<Arc<GatewayHttpState>>,
    Path(provider): Path<String>,
    request: Request,
) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    match GatewayRoute::provider(&provider, true) {
        Some(route) => serve_route(state, request, route).await,
        None => close_if_unread_body(json_error(404, "not_found"), may_have_body),
    }
}

async fn interaction(
    State(state): State<Arc<GatewayHttpState>>,
    Path(interaction_id): Path<String>,
    request: Request,
) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    match GatewayRoute::interaction(&interaction_id) {
        Some(route) => serve_route(state, request, route).await,
        None => close_if_unread_body(json_error(404, "not_found"), may_have_body),
    }
}

/// 网关自身路由的统一分派：准入、方法、鉴权、报文校验，最后落到阻塞池执行业务。
async fn serve_route(
    state: Arc<GatewayHttpState>,
    request: Request,
    route: GatewayRoute,
) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    // 连接名额先于一切：与既有实现一致，拥塞时不会先做鉴权与解析。
    let permit = match state.context.try_acquire_connection() {
        Ok(permit) => permit,
        Err(GatewayKernelError::ConnectionLimitReached(_)) => {
            return close_if_unread_body(json_error(429, "gateway_busy"), may_have_body);
        }
        Err(_) => {
            return close_if_unread_body(json_error(503, "gateway_unavailable"), may_have_body);
        }
    };
    let socket_is_loopback = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .is_some_and(|axum::extract::ConnectInfo(address)| address.ip().is_loopback());
    let (parts, body) = request.into_parts();
    let is_local_loopback = socket_is_loopback && peer_address(&parts.headers).is_none();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return close_if_unread_body(json_error(431, "headers_too_large"), may_have_body);
    }
    // 方法口径与既有实现逐分支一致：GET 只服务交互查询，POST 只服务事件提交，
    // 命中了路由但方法不匹配时按路径族分别给 404 或 405。
    let is_event = !matches!(route, GatewayRoute::Interaction(_));
    match parts.method.as_str() {
        "GET" => {
            if is_event {
                return close_if_unread_body(json_error(404, "not_found"), may_have_body);
            }
        }
        "POST" => {
            if !is_event {
                return close_if_unread_body(json_error(404, "not_found"), may_have_body);
            }
        }
        _ => return close_if_unread_body(json_error(405, "method_not_allowed"), may_have_body),
    }
    if let Some(response) =
        guard_event_request(&state, &parts.method, &parts.uri, &parts.headers).await
    {
        return close_if_unread_body(response, may_have_body);
    }
    let body = match axum::body::to_bytes(body, state.max_body_bytes).await {
        Ok(bytes) => bytes,
        Err(_) => return close_if_unread_body(json_error(413, "body_too_large"), true),
    };
    let job_state = Arc::clone(&state);
    // 交互结果查询是只读，事件提交是写入：两者分池，读数不占提交的名额。
    let class = BlockingClass::of(&parts.method);
    run_blocking(&state, class, move || {
        // 名额持有到响应生成，连接上限覆盖整个请求生命周期。
        let _permit = permit;
        match route {
            GatewayRoute::Interaction(id) => interaction_response(&job_state, &id),
            other => submit_event(&job_state, &other, &body, is_local_loopback),
        }
    })
    .await
}

/// 事件/交互路由的鉴权与报文校验；通过时返回 None。
async fn guard_event_request(
    state: &GatewayHttpState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Option<Response> {
    if !authorize_request_async(state, headers, uri).await {
        return Some(json_error(401, "unauthorized"));
    }
    if method != Method::POST {
        return None;
    }
    if !media_type(headers).eq_ignore_ascii_case("application/json") {
        return Some(json_error(415, "content_type_required"));
    }
    let Some(content_length) = declared_length(headers) else {
        return Some(json_error(411, "content_length_required"));
    };
    (content_length > state.max_body_bytes).then(|| json_error(413, "body_too_large"))
}

/// 自定义扩展路由族：`/api/v1/*` 一律交给注入的处理器，未命中按统一模型 404。
async fn custom(State(state): State<Arc<GatewayHttpState>>, request: Request) -> Response {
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
    /*
     * 直连场景的来源 IP：由 `into_make_service_with_connect_info` 注入到请求扩展里。
     *
     * 必须在拆包之前取：拆包之后请求本体已经交出去了。它只用于审计，不参与鉴权。
     */
    let socket_peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|axum::extract::ConnectInfo(address)| address.ip().to_string());
    let (parts, body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return close_if_unread_body(json_error(431, "headers_too_large"), may_have_body);
    }
    // 身份在路由层解析：管理面禁止查询串通道这条规则必须落在这里，适配器拿不到豁免权。
    let identity = match identify_route_async(&state, &parts.headers, &parts.uri).await {
        Ok(identity) => identity,
        Err(response) => return close_if_unread_body(response, may_have_body),
    };
    // 正文上限逐路由取，不跟随 router 级取值：超限与非法分块都在读取正文之前拒绝，
    // 内存占用由路由契约决定，不由对端声明的体积决定。
    let route_limit = body_limit(parts.method.as_str(), parts.uri.path());
    let limit = match admit_body(
        route_limit,
        declared_length(&parts.headers),
        chunked_transfer(&parts.headers),
    ) {
        BodyAdmission::Allowed(limit) => limit,
        BodyAdmission::TooLarge => {
            return close_if_unread_body(json_error(413, "body_too_large"), may_have_body);
        }
        BodyAdmission::LengthRequired => {
            return close_if_unread_body(json_error(411, "content_length_required"), may_have_body);
        }
    };
    let Some(handler) = state.route_handler.clone() else {
        return close_if_unread_body(unified_not_found(), may_have_body);
    };
    let method = parts.method.as_str().to_owned();
    let blocking_class = BlockingClass::of(&parts.method);
    let accepts_gzip = accepts_gzip(&parts.headers);
    let path = parts.uri.path().to_owned();
    let query = parts.uri.query().map(str::to_owned);
    // 对端地址：反代场景取转发头，直连场景取连接的对端地址。两者都只用于审计。
    let peer = peer_address(&parts.headers).or(socket_peer);
    let body = match axum::body::to_bytes(body, limit).await {
        Ok(bytes) => bytes,
        Err(_) => return close_if_unread_body(json_error(413, "body_too_large"), true),
    };
    run_blocking(&state, blocking_class, move || {
        let _permit = permit;
        handler
            .handle_request_as(
                &method,
                &path,
                query.as_deref(),
                &body,
                Some(&identity),
                peer.as_deref(),
            )
            .map_or_else(unified_not_found, |response| {
                from_extension_negotiated(response, accepts_gzip)
            })
    })
    .await
}

/// 未命中任何路由。
///
/// `/api/v1/` 前缀内一律按自定义路由族处理（鉴权后统一 404），前缀之外按
/// 既有口径给 404 或 405。
async fn unknown(State(state): State<Arc<GatewayHttpState>>, request: Request) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    let (parts, _body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return close_if_unread_body(json_error(431, "headers_too_large"), may_have_body);
    }
    if parts.uri.path().starts_with("/api/v1/") {
        if !authorize_request_async(&state, &parts.headers, &parts.uri).await {
            return close_if_unread_body(unauthorized(), may_have_body);
        }
        return close_if_unread_body(unified_not_found(), may_have_body);
    }
    let response = match parts.method.as_str() {
        "GET" | "POST" => json_error(404, "not_found"),
        _ => json_error(405, "method_not_allowed"),
    };
    close_if_unread_body(response, may_have_body)
}

/// 交互结果查询。
fn interaction_response(state: &GatewayHttpState, interaction_id: &str) -> Response {
    let Ok(id) = axon_domain::InteractionId::new(interaction_id) else {
        return json_error(400, "invalid_interaction_id");
    };
    match state.context.get_interaction_response(&id) {
        Ok(Some(response)) => json_ok(&response),
        Ok(None) => json_error(404, "interaction_not_found"),
        Err(_) => json_error(500, "gateway_error"),
    }
}

/// 外部事件提交。
///
/// 被入口策略拒绝时，回执带 `reason` 与 `message`，同时留一条带原因的审计日志：
/// 只有一行 403 的访问日志无法区分附件过多、已过期与时钟偏差。
fn submit_event(
    state: &GatewayHttpState,
    route: &GatewayRoute,
    body: &[u8],
    is_local_loopback: bool,
) -> Response {
    let audit = |level: &str, message: &str| state.log(level, message);
    let mut event = match normalized_event(route, body, &state.providers, &audit) {
        Ok(event) => event,
        Err(response) => return response,
    };
    if let Some(location) = event.client_location.as_mut() {
        location.local_loopback = is_local_loopback.then_some(true);
    }
    // 审计要用到事件身份，但它随后会被 move 进 ingress。
    let identity = event.audit_identity();
    match state.context.submit_external_event(event) {
        Ok(receipt) => accepted(&receipt),
        Err(
            error @ (GatewayKernelError::IngressRejected { .. } | GatewayKernelError::Ingress(_)),
        ) => {
            let (reason, message) = error.ingress_rejection();
            audit_submit_rejection(&audit, &identity, reason, message);
            json_error_reason(403, "event_rejected", reason, message)
        }
        Err(GatewayKernelError::NotFound(_)) => json_error(404, "not_found"),
        Err(GatewayKernelError::InvalidQuery(_)) => json_error(400, "invalid_pagination"),
        Err(GatewayKernelError::Preparation(_)) => json_error(503, "event_prepare_failed"),
        Err(GatewayKernelError::InvalidLifecycle(_)) => json_error(503, "gateway_unavailable"),
        Err(GatewayKernelError::ConnectionLimitReached(_)) => json_error(429, "gateway_busy"),
        Err(
            GatewayKernelError::Adapter { .. }
            | GatewayKernelError::DuplicateAdapter(_)
            | GatewayKernelError::EmptyAdapterId,
        ) => json_error(503, "gateway_unavailable"),
    }
}

/// 在阻塞池执行同步业务；阻塞池满载时按排队预算快速失败，不无限排队。
///
/// 池按请求类别分开：读数走自己的池，提交因此不会因为读数多而在闸门外排队。
pub(super) async fn run_blocking<F>(
    state: &GatewayHttpState,
    class: BlockingClass,
    job: F,
) -> Response
where
    F: FnOnce() -> Response + Send + 'static,
{
    let permit = match tokio::time::timeout(
        SATURATION_WAIT,
        Arc::clone(state.blocking_pool(class)).acquire_owned(),
    )
    .await
    {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) => return json_error(503, "gateway_unavailable"),
        Err(_) => {
            /*
             * 闸门排队超时：读数与提交各自计数，每满一百次留一条 WARNING。
             *
             * 饱和原本只有访问日志里的一行 429，看不出「哪个池」、也看不出趋势；
             * 这两个计数器让「读数把自己挤满」与「提交被堵」在事后可区分。
             */
            let counter = match class {
                BlockingClass::Read => &READ_SATURATION_TOTAL,
                BlockingClass::Submit => &SUBMIT_SATURATION_TOTAL,
            };
            let total = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if total % 100 == 1 {
                axon_logger::warning(&format!("网关闸门饱和：class={:?} 累计={}", class, total));
            }
            return json_error(429, "gateway_busy");
        }
    };
    let response = tokio::task::spawn_blocking(job)
        .await
        .unwrap_or_else(|_| json_error(500, "gateway_error"));
    drop(permit);
    response
}
