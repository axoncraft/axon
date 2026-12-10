//! 网关客户端：桌面端访问 Axon 运行态的唯一入口。
//!
//! 桌面端不直连运行态数据库，也不链接会话子系统，一律经网关 HTTP 协议读写，
//! 从而与后端实现解耦。
//!
//! 本模块只保留 HTTP 动词层：地址、凭据与 TLS 信任来源都由
//! [`crate::connection::endpoint`] 解析，连接档案一换，这里的所有请求自动跟着换。
//! 网关有**两个协议面**：工作台扩展面以 [`API_PREFIX`] 为前缀，交互事件面则是
//! `/gateway/v1/*`。两者共用同一份地址与凭据，因此地址组装只在这里实现一次。

use std::time::Duration;

use axon_config::ConfigLoader;

use crate::connection::endpoint;
use crate::transport::{TransportError, active_transport};

/// 网关 HTTP 监听地址配置键。
pub use crate::connection::endpoint::KEY_HTTP_BIND;
/// 把通配绑定地址映射成可连接的探测地址。
pub use crate::connection::endpoint::probe_target;

// 语音相关的网关调用在 `gateway_voice`；调用方仍按 `gateway::xxx` 取，路径不因拆分而变。
pub use crate::gateway_voice::{
    VoiceTtsError, get_voice_runtime_status, post_voice_tts, voice_websocket_url,
};

/// 单次请求超时。
const REQUEST_TIMEOUT: Duration = endpoint::REQUEST_TIMEOUT;

/// 读取配置项文本值。
///
/// 只服务诊断类读数（系统信息、服务修复引导），**不在请求路径上**：请求路径的
/// 地址与凭据一律取 [`crate::connection`] 的生效档案，不在这里读盘。
pub fn config_text(key: &str) -> Option<String> {
    let path = ConfigLoader::default_user_config_path().ok()?;
    axon_config::raw_string_value(&path, key)
}

/// 网关根地址，形如 `http://127.0.0.1:3143`。
///
/// # Errors
///
/// 当前实现不会失败：地址总有兜底值。保留 `Result` 形态是为了不改变既有调用点。
pub fn base_url() -> Result<String, String> {
    Ok(endpoint::http_base())
}

/// 网关 WebSocket 根地址，形如 `ws://127.0.0.1:3143`。
///
/// # Errors
///
/// 同 [`base_url`]。
pub fn websocket_base_url() -> Result<String, String> {
    Ok(endpoint::websocket_base())
}

/// 网关凭据；未配置时返回 None。
pub fn api_token() -> Option<String> {
    endpoint::api_token()
}

/// 构造带超时的 HTTP 请求代理。
pub fn agent_with_timeout(timeout: Duration) -> ureq::Agent {
    endpoint::http_agent(timeout)
}

/// 网关请求共用的路径前缀。
const API_PREFIX: &str = "/api/v1";

/// 组装完整地址。
pub(crate) fn endpoint(path: &str) -> Result<String, String> {
    Ok(format!("{}{API_PREFIX}{path}", base_url()?))
}

/// 组装不经工作台前缀的完整地址。
///
/// 交互事件面（`/gateway/v1/*`）与工作台面同源同凭据，但不共用前缀，
/// 因此这里显式接受完整路径，避免调用方各自拼字符串。
pub fn endpoint_at(path: &str) -> Result<String, String> {
    Ok(format!("{}{path}", base_url()?))
}

/// 把统一传输层错误还原为网关请求的中文结论。
fn transport_error_message(error: TransportError) -> String {
    match error {
        TransportError::Timeout { message, .. }
        | TransportError::Unreachable { message, .. }
        | TransportError::BodyRead { message } => message,
    }
}

/// GET 一个网关接口并解析 JSON。
pub fn get_json(path: &str) -> Result<serde_json::Value, String> {
    let (status, body) = get_raw(path)?;
    if !(200..300).contains(&status) {
        return Err(http_error_message(status, &body));
    }
    serde_json::from_str(&body).map_err(|_| "网关响应不是合法 JSON".to_string())
}

/// 非 2xx 的结论：带上网关给出的错误码与说明。
///
/// 只报状态码会让「交互标识非法 / 这一轮已被清理 / 网关内部错误」三件事都读成数字，
/// 而它们的修复动作完全不同（改参数、放弃、重启后台）。网关的 400/404/500 响应体里
/// 有 `error` 与可选 `message`，这里原样带出来，取不到就退回状态码。
fn http_error_message(status: u16, body: &str) -> String {
    let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
    let code = parsed
        .as_ref()
        .and_then(|value| value.get("error"))
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty());
    let message = parsed
        .as_ref()
        .and_then(|value| value.get("message"))
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty());
    match (code, message) {
        (Some(code), Some(message)) => format!("网关返回状态码 {status}（{code}）：{message}"),
        (Some(code), None) => format!("网关返回状态码 {status}（{code}）"),
        (None, Some(message)) => format!("网关返回状态码 {status}：{message}"),
        (None, None) => format!("网关返回状态码 {status}"),
    }
}

/// GET 一个网关接口，返回状态码与响应体。
///
/// 探测需要区分状态码：401 是凭据问题，404 是服务端不含该接口（版本过旧），
/// 二者修复动作完全不同，必须分别归类而不是笼统报「接口调用失败」。
pub fn get_raw(path: &str) -> Result<(u16, String), String> {
    get_raw_with_timeout(path, REQUEST_TIMEOUT)
}

/// GET 一个网关接口，并使用调用方指定的总超时。
pub fn get_raw_with_timeout(path: &str, timeout: Duration) -> Result<(u16, String), String> {
    let url = endpoint(path)?;
    execute_get(&url, timeout)
}

/// GET 一个**完整路径**的网关接口（路径自带 `/api/v1` 前缀）。
///
/// 与 [`get_raw`] 的分工必须写清楚：`get_raw` 收的是相对路径，由本模块补前缀；
/// 本函数收的是完整路径，不再补。配置类客户端自己保管完整路由常量，两者混用会
/// 拼出 `/api/v1/api/v1/...` 这种必然 404 的地址，而 404 又会被翻成「后台服务
/// 版本过旧」，把一个拼装错误说成后端太旧。
pub fn get_raw_at(path: &str) -> Result<(u16, String), String> {
    get_raw_at_with_timeout(path, REQUEST_TIMEOUT)
}

/// GET 一个完整路径的网关接口，并使用调用方指定的总超时。
pub fn get_raw_at_with_timeout(path: &str, timeout: Duration) -> Result<(u16, String), String> {
    let url = endpoint_at(path)?;
    execute_get(&url, timeout)
}

/// 发一次带鉴权的 GET 并读回状态码与正文。
fn execute_get(url: &str, timeout: Duration) -> Result<(u16, String), String> {
    let token = api_token();
    active_transport()
        .get(url, token.as_deref(), timeout)
        .map_err(transport_error_message)
}

/// 传输层失败的结论。
///
/// 「超时」与「不可达」的修复动作完全不同：前者是这次请求在预算内没回来（网关正在
/// 排队、或一条大会话的历史还没读完），后者是端口没人接受连接。把两者都说成
/// 「网关不可达」，会让人去重启一个其实好好的后台服务，而这正是历史回放最容易
/// 撞上的那一次失败。
pub(crate) fn transport_failure_message(error: &ureq::Error) -> String {
    match error {
        // 连接阶段超时是「握手没等到」，等同于连不上；其余阶段超时都是「慢」。
        ureq::Error::Timeout(ureq::Timeout::Connect) => format!("网关不可达：{error}"),
        ureq::Error::Timeout(_) | ureq::Error::BodyStalled => format!("网关响应超时：{error}"),
        _ => format!("网关不可达：{error}"),
    }
}

/// 探活失败的原因分类：决定桌面端给用户哪一句话、要不要重试。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeFailure {
    /// 请求在预算内没有完成：网关可能正在排队，也可能是连接挂住。
    Timeout,
    /// 连接层失败：端口无人接受连接，或链路根本不通。
    Unreachable,
    /// 网关已经应答，但响应体没能读完。
    BodyRead,
}

/// 带失败分类的 GET。
///
/// 口径与 [`get_raw_with_timeout`] 完全一致，只是把传输层错误分成「超时」与
/// 「不可达」两类：二者的修复动作不同，笼统报一句不可达会把排队误报成宕机。
pub fn probe_raw_with_timeout(
    path: &str,
    timeout: Duration,
) -> Result<(u16, String), ProbeFailure> {
    let url = endpoint(path).map_err(|_| ProbeFailure::Unreachable)?;
    let token = api_token();
    active_transport()
        .get(&url, token.as_deref(), timeout)
        .map_err(|error| match error {
            TransportError::Timeout { .. } => ProbeFailure::Timeout,
            TransportError::BodyRead { .. } => ProbeFailure::BodyRead,
            TransportError::Unreachable { .. } => ProbeFailure::Unreachable,
        })
}

/// GET 一个绝对路径接口，要求 2xx 并把响应解析为 JSON。
pub fn get_json_at(path: &str) -> Result<serde_json::Value, String> {
    get_json_at_with_timeout(path, REQUEST_TIMEOUT)
}

/// 同 [`get_json_at`]，但用调用方给的预算。
///
/// 历史帧页读的是持久日志：一条大会话的一页本身就要扫成千上万帧，通用的 15 秒预算
/// 会把「还在读」报成「网关不可达」。这类调用方自己声明预算，别让通路口径替它决定。
pub fn get_json_at_with_timeout(
    path: &str,
    timeout: Duration,
) -> Result<serde_json::Value, String> {
    let url = endpoint_at(path)?;
    let (status, body) = execute_get(&url, timeout)?;
    decode_json(status, &body)
}

/// POST 一个网关接口，返回状态码与响应体。
///
/// 需要按状态码分档的调用方走这一层：403 与 401 的修复动作不同，只拿到一句话就没法分开
/// 告诉用户「换个超管凭据」还是「凭据失效了」。只关心成败的调用方继续用 [`post_json`]。
pub fn post_raw(path: &str, payload: &serde_json::Value) -> Result<(u16, String), String> {
    post_raw_at(&format!("{API_PREFIX}{path}"), payload)
}

/// POST 一个**完整路径**的网关接口（自带 `/api/v1` 前缀），返回状态码与响应体。
pub fn post_raw_at(full_path: &str, payload: &serde_json::Value) -> Result<(u16, String), String> {
    let url = endpoint_at(full_path)?;
    let token = api_token();
    active_transport()
        .post_json(
            &url,
            token.as_deref(),
            &payload.to_string(),
            REQUEST_TIMEOUT,
        )
        .map_err(transport_error_message)
}

/// 以二进制请求体 POST 一个**完整路径**的网关接口（自带 `/api/v1` 前缀）。
///
/// 附件上传是 `multipart/form-data`，JSON 动词层承载不了；这里把字节体交给统一传输
/// 端口，直连与穿透两条路径都不会再去用通用 URL 解析器吃 `axon-tunnel://`。
///
/// # Errors
///
/// 地址拼装失败、传输不可达、超时、读体失败，或该传输不支持二进制体。
pub fn post_bytes_at(
    full_path: &str,
    content_type: &str,
    body: &[u8],
    timeout: Duration,
) -> Result<(u16, String), String> {
    let url = endpoint_at(full_path)?;
    let token = api_token();
    active_transport()
        .post_bytes(&url, token.as_deref(), content_type, body, timeout)
        .map_err(transport_error_message)
}

/// PUT 一个**完整路径**的网关接口（自带 `/api/v1` 前缀），返回状态码与响应体。
pub fn put_raw_at(full_path: &str, payload: &serde_json::Value) -> Result<(u16, String), String> {
    let url = endpoint_at(full_path)?;
    let token = api_token();
    active_transport()
        .put_json(
            &url,
            token.as_deref(),
            &payload.to_string(),
            REQUEST_TIMEOUT,
        )
        .map_err(transport_error_message)
}

/// POST 一个网关接口并解析 JSON。
pub fn post_json(path: &str, payload: &serde_json::Value) -> Result<serde_json::Value, String> {
    let (status, body) = post_raw(path, payload)?;
    decode_json(status, &body)
}

/// PATCH 一个网关接口，返回状态码与响应体。
///
/// 局部更新必须走 PATCH：[`post_raw`] 的语义是「整条记录由此覆盖」，用它改一个字段
/// 等于把没提到的字段一并重置。需要按状态码分档的调用方（例如 404 表示会话还不在
/// 运行态登记里）走这一层，只关心成败的调用方自己决定怎么翻译。
pub fn patch_raw(path: &str, payload: &serde_json::Value) -> Result<(u16, String), String> {
    patch_raw_at(&format!("{API_PREFIX}{path}"), payload)
}

/// 同 [`patch_raw`]，但传**完整路径**（自带 `/api/v1` 前缀）。
///
/// 会话清单这类路径常量本身就是完整地址（列表读取走 [`get_json_at`]），再经
/// [`endpoint`] 拼一次就会变成 `/api/v1/api/v1/...`，网关如实回 404。
pub fn patch_raw_at(full_path: &str, payload: &serde_json::Value) -> Result<(u16, String), String> {
    let url = endpoint_at(full_path)?;
    let token = api_token();
    active_transport()
        .patch_json(
            &url,
            token.as_deref(),
            &payload.to_string(),
            REQUEST_TIMEOUT,
        )
        .map_err(transport_error_message)
}

/// DELETE 一个网关接口，返回状态码与响应体。
pub fn delete_raw(path: &str) -> Result<(u16, String), String> {
    let url = endpoint(path)?;
    let token = api_token();
    active_transport()
        .delete(&url, token.as_deref(), REQUEST_TIMEOUT)
        .map_err(transport_error_message)
}

/// DELETE 一个网关接口并解析 JSON。
pub fn delete_json(path: &str) -> Result<serde_json::Value, String> {
    let (status, body) = delete_raw(path)?;
    decode_json(status, &body)
}

/// 2xx 才解析 JSON；非 2xx 一律翻译成可执行的中文说明。
///
/// 动词层与需要自己看状态码的调用方共用这一处，避免出现两套错误口径。
pub(crate) fn decode_json(status: u16, body: &str) -> Result<serde_json::Value, String> {
    if !(200..300).contains(&status) {
        return Err(gateway_status_message(status, body));
    }
    serde_json::from_str(body).map_err(|_| "网关响应不是合法 JSON".to_string())
}

/// POST 一个绝对路径接口，要求 2xx 并把响应解析为 JSON。
pub fn post_json_at(path: &str, payload: &serde_json::Value) -> Result<serde_json::Value, String> {
    let url = endpoint_at(path)?;
    let token = api_token();
    let (status, body) = active_transport()
        .post_json(
            &url,
            token.as_deref(),
            &payload.to_string(),
            REQUEST_TIMEOUT,
        )
        .map_err(transport_error_message)?;
    decode_json(status, &body)
}

/// DELETE 一个绝对路径接口，要求 2xx 并把响应解析为 JSON。
///
/// 与 [`post_json_at`] 同一套路径与错误口径：路径自带 `/api/v1` 前缀，因此走
/// 不补前缀的那条组装；DELETE 不带请求体，网关对这类路由也不声明正文。
pub fn delete_json_at(path: &str) -> Result<serde_json::Value, String> {
    let url = endpoint_at(path)?;
    let token = api_token();
    let (status, body) = active_transport()
        .delete(&url, token.as_deref(), REQUEST_TIMEOUT)
        .map_err(transport_error_message)?;
    decode_json(status, &body)
}

/// 把非 2xx 响应翻译成可执行的中文说明。
///
/// 401 是凭据问题、404 是服务端不含该接口（版本过旧），二者修复动作完全不同，
/// 不能笼统报「调用失败」；网关自身的错误码原样附在后面，便于定位。
pub(crate) fn gateway_status_message(status: u16, body: &str) -> String {
    let payload = serde_json::from_str::<serde_json::Value>(body).ok();
    let code = payload
        .as_ref()
        .and_then(|value| {
            value.get("error").and_then(|error| {
                error.as_str().map(str::to_owned).or_else(|| {
                    error
                        .get("code")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                })
            })
        })
        .unwrap_or_default();
    let suffix = if code.is_empty() {
        String::new()
    } else {
        format!("（{code}）")
    };
    // 没有专用分支的状态码必须带上网关给出的具体原因：只报状态码与错误码时，
    // 「上游配额用尽」和「请求参数非法」读起来一模一样，用户不知道该改配置还是该重试。
    let hint = payload
        .as_ref()
        .and_then(|value| value.get("message"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    match status {
        // 401 是凭据问题，403 是网关入口策略拒绝了这条事件（字段、附件或时效不合规）：
        // 两者的修复动作不同，共用一句「凭据不匹配」会把内容问题报成配置问题。
        401 => format!("网关拒绝访问：凭据缺失或不匹配{suffix}"),
        403 if code == "event_rejected" => {
            // 服务端补了 reason/message 时直接照它的说法报：附件过多、已过期与时钟
            // 偏差的处置完全不同，三选一的猜测只会让用户原样重发同一条消息。
            let payload = payload.unwrap_or_default();
            let server_reason = payload
                .get("reason")
                .and_then(|value| value.as_str())
                .unwrap_or_default();
            let message = payload
                .get("message")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .trim();
            if message.is_empty() {
                format!("网关拒绝了这条消息：内容、附件或时效不合规{suffix}")
            } else if server_reason.is_empty() {
                format!("网关拒绝了这条消息：{message}{suffix}")
            } else {
                format!("网关拒绝了这条消息：{message}（{server_reason}）")
            }
        }
        403 => format!("网关拒绝访问：凭据缺失或不匹配{suffix}"),
        // 目标详情 404 说「这个目标不在了」，路由缺失 404 说「后台版本过旧」：
        // 两者的下一步完全不同，因此这条分支必须排在通用 404 之前。
        404 if code == "goal_not_found" => format!("目标不存在或已被清理{suffix}"),
        // 历史帧 404 是「这条交互记录不在了」，同样不是路由缺失：夹在通用 404
        // 之前，否则正文读取失败会被误报成后台版本旧。
        404 if code == "interaction_not_found" => {
            format!("交互记录不存在或已被清理{suffix}")
        }
        404 => format!("网关不含该接口，后台服务版本可能过旧{suffix}"),
        429 => format!("网关繁忙，请稍后重试{suffix}"),
        _ => match hint {
            Some(hint) => format!("网关返回状态码 {status}{suffix}：{hint}"),
            None => format!("网关返回状态码 {status}{suffix}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{gateway_status_message, transport_failure_message};

    #[test]
    fn a_slow_gateway_is_not_reported_as_an_unreachable_one() {
        // 慢与断是两件事：预算内没回来该等或该减少单页体量，连不上才该去重启后台。
        let slow = ureq::Error::Timeout(ureq::Timeout::Global);
        let message = transport_failure_message(&slow);
        assert!(message.starts_with("网关响应超时"), "{message}");
        assert!(!message.contains("网关不可达"), "{message}");

        let handshake = ureq::Error::Timeout(ureq::Timeout::Connect);
        assert!(
            transport_failure_message(&handshake).starts_with("网关不可达"),
            "连接阶段超时按不可达归类"
        );
    }

    #[test]
    fn credential_and_ingress_rejections_give_different_advice() {
        let unauthorized = gateway_status_message(401, r#"{"error":"unauthorized"}"#);
        assert!(unauthorized.contains("凭据"), "{unauthorized}");

        let rejected = gateway_status_message(403, r#"{"error":"event_rejected"}"#);
        assert!(rejected.contains("内容、附件或时效"), "{rejected}");
        assert!(!rejected.contains("凭据"), "{rejected}");
        assert!(rejected.contains("event_rejected"), "{rejected}");
    }

    #[test]
    fn classified_rejection_uses_the_server_reason_instead_of_a_guess() {
        // 服务端给了分类原因时必须照它报：只回「不合规」会让用户原样重发同一条消息。
        let message = gateway_status_message(
            403,
            r#"{"error":"event_rejected","reason":"attachments_too_many","message":"单条事件最多携带 15 个附件，本次 12 个"}"#,
        );
        assert!(
            message.contains("单条事件最多携带 15 个附件，本次 12 个"),
            "{message}"
        );
        assert!(message.contains("attachments_too_many"), "{message}");
        assert!(!message.contains("内容、附件或时效不合规"), "{message}");
        assert!(!message.contains("凭据"), "{message}");
    }

    #[test]
    fn goal_not_found_is_reported_as_a_missing_goal_not_an_old_service() {
        // 目标详情 404 与路由缺失 404 是两件事：前者重试无用，后者要升级后台。
        let missing = gateway_status_message(
            404,
            r#"{"error":{"code":"goal_not_found","message":"目标不存在或已被清理","details":null}}"#,
        );
        assert_eq!(missing, "目标不存在或已被清理（goal_not_found）");

        // 通用 404 文案保持不变：没有错误码的路由缺失仍归因到版本过旧。
        let no_route = gateway_status_message(404, "");
        assert_eq!(no_route, "网关不含该接口，后台服务版本可能过旧");
        let other_code = gateway_status_message(404, r#"{"error":{"code":"NOT_FOUND"}}"#);
        assert_eq!(
            other_code,
            "网关不含该接口，后台服务版本可能过旧（NOT_FOUND）"
        );
    }

    #[test]
    fn unattributed_status_keeps_the_gateway_reason() {
        // 位置刷新这类失败只回状态码与错误码时，用户看不出是配额、密钥还是参数问题；
        // 网关给了具体原因就必须带出来。
        let message = gateway_status_message(
            400,
            r#"{"error":"location_resolve_failed","message":"地图服务返回错误：此key每日调用量已达到上限（status=121）"}"#,
        );
        assert_eq!(
            message,
            "网关返回状态码 400（location_resolve_failed）：地图服务返回错误：此key每日调用量已达到上限（status=121）"
        );

        // 没有 message 时退回原口径，不额外拼接空冒号。
        let bare = gateway_status_message(400, r#"{"error":"invalid_coordinates"}"#);
        assert_eq!(bare, "网关返回状态码 400（invalid_coordinates）");
    }

    #[test]
    fn interaction_not_found_is_reported_as_a_missing_interaction() {
        // 历史帧 404 是「这条交互记录不在了」，不能归因到后台版本过旧。
        let missing = gateway_status_message(
            404,
            r#"{"error":{"code":"interaction_not_found","message":"历史目标 Interaction 不存在","details":null}}"#,
        );
        assert_eq!(missing, "交互记录不存在或已被清理（interaction_not_found）");
    }
}
