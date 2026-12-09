//! 地理位置 HTTP 适配器：提供状态查询、网关刷新、密钥连通性测试与坐标逆地理接口。

use std::path::PathBuf;

use axon_daemon::{GatewayHttpResponse, GatewayHttpRouteHandler};
use serde_json::{Value, json};

use crate::location_service;

const LOCATION_STATUS_PATH: &str = "/api/v1/location/status";
const LOCATION_REFRESH_PATH: &str = "/api/v1/location/refresh";
const LOCATION_TEST_PATH: &str = "/api/v1/location/test";
const LOCATION_RESOLVE_PATH: &str = "/api/v1/location/resolve";

/// 地理位置管理与解析 HTTP 适配器。
pub(crate) struct LocationHttpAdapter {
    runtime_root: PathBuf,
    config_path: PathBuf,
}

impl LocationHttpAdapter {
    /// 以运行时根目录与配置文件路径构造适配器。
    pub(crate) fn new(runtime_root: impl Into<PathBuf>, config_path: impl Into<PathBuf>) -> Self {
        Self {
            runtime_root: runtime_root.into(),
            config_path: config_path.into(),
        }
    }

    fn handle_status(&self) -> GatewayHttpResponse {
        match location_service::location_status(&self.runtime_root, &self.config_path) {
            Ok(status) => GatewayHttpResponse::json(200, &status),
            Err(message) => error_response(500, "location_status_failed", &message),
        }
    }

    fn handle_refresh(&self) -> GatewayHttpResponse {
        match location_service::refresh_daemon_location(&self.runtime_root, &self.config_path) {
            Ok(status) => GatewayHttpResponse::json(200, &status),
            Err(message) => error_response(400, "location_refresh_failed", &message),
        }
    }

    fn handle_test(&self, body: &[u8]) -> GatewayHttpResponse {
        let provider = if body.is_empty() {
            None
        } else {
            let Ok(value) = serde_json::from_slice::<Value>(body) else {
                return error_response(400, "invalid_json", "请求体不是合法的 JSON");
            };
            value
                .get("provider")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(ToOwned::to_owned)
        };
        match location_service::test_provider(&self.config_path, provider.as_deref()) {
            Ok(result) => GatewayHttpResponse::json(200, &result),
            Err(message) => error_response(400, "location_test_failed", &message),
        }
    }

    fn handle_resolve(&self, body: &[u8]) -> GatewayHttpResponse {
        let Ok(value) = serde_json::from_slice::<Value>(body) else {
            return error_response(400, "invalid_json", "请求体不是合法的 JSON");
        };
        let Some(latitude) = value.get("latitude").and_then(Value::as_f64) else {
            return error_response(400, "invalid_coordinates", "缺少有效的 latitude 字段");
        };
        let Some(longitude) = value.get("longitude").and_then(Value::as_f64) else {
            return error_response(400, "invalid_coordinates", "缺少有效的 longitude 字段");
        };
        let accuracy_meters = value.get("accuracyMeters").and_then(Value::as_f64);
        let source = value
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let background = value
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        match location_service::resolve_client_coords(
            &self.runtime_root,
            &self.config_path,
            latitude,
            longitude,
            accuracy_meters,
            source,
            background,
        ) {
            Ok(result) => GatewayHttpResponse::json(200, &result),
            Err(message) => error_response(400, "location_resolve_failed", &message),
        }
    }
}

impl GatewayHttpRouteHandler for LocationHttpAdapter {
    fn handle_request(
        &self,
        method: &str,
        path: &str,
        _query: Option<&str>,
        body: &[u8],
    ) -> Option<GatewayHttpResponse> {
        match path {
            LOCATION_STATUS_PATH => Some(if method == "GET" {
                self.handle_status()
            } else {
                method_not_allowed()
            }),
            LOCATION_REFRESH_PATH => Some(if method == "POST" {
                self.handle_refresh()
            } else {
                method_not_allowed()
            }),
            LOCATION_TEST_PATH => Some(if method == "POST" {
                self.handle_test(body)
            } else {
                method_not_allowed()
            }),
            LOCATION_RESOLVE_PATH => Some(if method == "POST" {
                self.handle_resolve(body)
            } else {
                method_not_allowed()
            }),
            _ => None,
        }
    }
}

fn error_response(status: u16, code: &str, message: &str) -> GatewayHttpResponse {
    GatewayHttpResponse::json(status, &json!({ "error": code, "message": message }))
}

fn method_not_allowed() -> GatewayHttpResponse {
    GatewayHttpResponse::json(405, &json!({ "error": "method_not_allowed" }))
}
