//! `axon notify` 的网关 HTTP 客户端。

use std::path::Path;
use std::time::Duration;

use axon_config::{ConfigLoader, DEFAULT_GATEWAY_API_TOKEN_ENV, provider_credential};
use serde_json::Value;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const NOTIFICATIONS_PATH: &str = "/gateway/v1/notifications";

/// 通知网关客户端。
#[derive(Debug, Clone)]
pub(crate) struct NotifyClient {
    base_url: String,
    token: Option<String>,
}

impl NotifyClient {
    /// 从配置加载网关地址与凭据；凭据缺失时不发匿名请求。
    pub(crate) fn from_config(config_path: &Path) -> Result<Self, String> {
        let loaded = ConfigLoader::load_from_path(config_path)
            .map_err(|error| format!("加载配置失败：{error:?}"))?;
        let token = provider_credential(DEFAULT_GATEWAY_API_TOKEN_ENV)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                format!(
                    "未找到网关凭据：请设置环境变量 {DEFAULT_GATEWAY_API_TOKEN_ENV}，或在配置相邻 .env 中提供"
                )
            })?;
        Ok(Self {
            base_url: format!(
                "http://{}",
                bind_to_connect_addr(&loaded.config.remote.gateway.http_bind)
            ),
            token: Some(token),
        })
    }

    /// 提交通知。
    pub(crate) fn submit(&self, payload: &Value) -> Result<Value, String> {
        let url = format!("{}{NOTIFICATIONS_PATH}", self.base_url);
        self.request_json("POST", &url, Some(payload))
    }

    /// 列出通知。
    pub(crate) fn list(&self, session_id: &str, limit: u32) -> Result<Value, String> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("sessionId", session_id)
            .append_pair("limit", &limit.to_string())
            .finish();
        let url = format!("{}{NOTIFICATIONS_PATH}?{query}", self.base_url);
        self.request_json("GET", &url, None)
    }

    /// 撤回通知。
    pub(crate) fn dismiss(&self, session_id: &str, notification_id: &str) -> Result<Value, String> {
        let encoded =
            url::form_urlencoded::byte_serialize(notification_id.as_bytes()).collect::<String>();
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("sessionId", session_id)
            .finish();
        let url = format!("{}{NOTIFICATIONS_PATH}/{encoded}?{query}", self.base_url);
        self.request_json("DELETE", &url, None)
    }

    fn request_json(
        &self,
        method: &str,
        url: &str,
        payload: Option<&Value>,
    ) -> Result<Value, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .proxy(axon_proxy::ureq_support::proxy())
            .timeout_global(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .new_agent();
        let response = match method {
            "POST" => {
                let Some(payload) = payload else {
                    return Err("提交通知缺少请求体".to_owned());
                };
                let request = self.authorize(
                    agent
                        .post(url)
                        .header("accept", "application/json")
                        .header("content-type", "application/json"),
                );
                request.send(payload.to_string())
            }
            "GET" => self
                .authorize(agent.get(url).header("accept", "application/json"))
                .call(),
            "DELETE" => self
                .authorize(agent.delete(url).header("accept", "application/json"))
                .call(),
            _ => return Err(format!("不支持的通知请求方法：{method}")),
        }
        .map_err(|error| format!("请求网关失败：{error}"))?;
        let status = response.status().as_u16();
        let body = response
            .into_body()
            .read_to_string()
            .map_err(|error| format!("读取网关响应失败：{error}"))?;
        let value = serde_json::from_str::<Value>(&body)
            .map_err(|_| format!("网关响应不是合法 JSON（HTTP {status}）"))?;
        if !(200..300).contains(&status) {
            return Err(gateway_error_message(status, &value));
        }
        Ok(value)
    }

    fn authorize<S>(&self, request: ureq::RequestBuilder<S>) -> ureq::RequestBuilder<S> {
        match self.token.as_deref() {
            Some(token) => request.header("authorization", &format!("Bearer {token}")),
            None => request,
        }
    }
}

fn gateway_error_message(status: u16, value: &Value) -> String {
    let code = value
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let explanation = match code {
        "invalid_json" => "请求 JSON 无法解析",
        "invalid_event" => "通知字段不合规",
        "session_missing" => "目标会话不存在",
        "workspace_mismatch" => "会话与 Workspace 归属不匹配",
        "event_expired" => "通知已过期",
        "rate_limited" => "通知提交过于频繁",
        "unauthorized" => "网关凭据缺失或不匹配",
        "gateway_unavailable" => "通知服务暂不可用",
        _ => "网关拒绝了通知请求",
    };
    if message.is_empty() {
        format!("{explanation}（HTTP {status}，{code}）")
    } else if code.is_empty() {
        format!("{message}（HTTP {status}）")
    } else {
        format!("{message}（HTTP {status}，{code}）")
    }
}

fn bind_to_connect_addr(http_bind: &str) -> String {
    let trimmed = http_bind.trim();
    if let Some(rest) = trimmed.strip_prefix("0.0.0.0:") {
        return format!("127.0.0.1:{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("[::]:") {
        return format!("[::1]:{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix(":::") {
        return format!("[::1]:{rest}");
    }
    trimmed.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_wildcard_binds_to_loopback() {
        assert_eq!(bind_to_connect_addr("0.0.0.0:3143"), "127.0.0.1:3143");
        assert_eq!(bind_to_connect_addr("[::]:3143"), "[::1]:3143");
        assert_eq!(bind_to_connect_addr("127.0.0.1:3143"), "127.0.0.1:3143");
    }

    #[test]
    fn gateway_errors_keep_stable_code() {
        let value = serde_json::json!({"error":"rate_limited","message":"通知提交过于频繁"});
        let message = gateway_error_message(429, &value);
        assert!(message.contains("rate_limited"));
        assert!(message.contains("通知提交过于频繁"));
    }
}
