//! 高德开放平台与腾讯位置服务逆地理编码统一分发器。

mod amap;
mod tencent;

use std::{
    sync::{Mutex, OnceLock},
    time::Duration,
};

use crate::{
    GeocodeProvider, REVERSE_GEOCODE_TIMEOUT_MS, ResolvedAddress, ReverseGeocodeError, coords,
};

/// 逆地理编码服务商凭据：API Key 与可选的签名密钥（SK）。
///
/// SK 目前仅腾讯位置服务使用：控制台为 Key 开启「签名校验」后，每个请求都需携带 `sig`。
/// `Debug` 输出不包含任何密钥原文。
#[derive(Clone, PartialEq, Eq)]
pub struct GeocodeCredentials {
    /// 服务商 API Key。
    pub api_key: String,
    /// 签名密钥（SK）；为空表示不签名。
    pub secret_key: Option<String>,
}

impl GeocodeCredentials {
    /// 构造凭据；两端空白会被裁掉，空白 SK 视为未配置。
    #[must_use]
    pub fn new(api_key: impl AsRef<str>, secret_key: Option<&str>) -> Self {
        Self {
            api_key: api_key.as_ref().trim().to_owned(),
            secret_key: secret_key
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        }
    }
}

impl std::fmt::Debug for GeocodeCredentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GeocodeCredentials")
            .field("api_key", &"<redacted>")
            .field(
                "secret_key",
                &self.secret_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

fn shared_http_agent() -> ureq::Agent {
    static HTTP_AGENT: OnceLock<Mutex<Option<(String, ureq::Agent)>>> = OnceLock::new();
    axon_proxy::ureq_support::cached_agent(&HTTP_AGENT, |proxy| {
        ureq::Agent::config_builder()
            .proxy(proxy)
            .http_status_as_error(false)
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .new_agent()
    })
}

/// 将 WGS-84 坐标纠偏为 GCJ-02（仅中国大陆境内）并向指定厂商发起逆地理编码。
///
/// 错误信息已剥离 URL Query 中的密钥参数，绝不会向日志或调用方泄露 API Key。
pub fn reverse_geocode(
    provider: GeocodeProvider,
    credentials: &GeocodeCredentials,
    wgs84_lat: f64,
    wgs84_lng: f64,
) -> Result<ResolvedAddress, ReverseGeocodeError> {
    reverse_geocode_with_timeout(
        provider,
        credentials,
        wgs84_lat,
        wgs84_lng,
        Duration::from_millis(REVERSE_GEOCODE_TIMEOUT_MS),
    )
}

/// 带自定义超时时间的逆地理编码请求。
pub fn reverse_geocode_with_timeout(
    provider: GeocodeProvider,
    credentials: &GeocodeCredentials,
    wgs84_lat: f64,
    wgs84_lng: f64,
    timeout: Duration,
) -> Result<ResolvedAddress, ReverseGeocodeError> {
    let credentials =
        GeocodeCredentials::new(&credentials.api_key, credentials.secret_key.as_deref());
    if credentials.api_key.is_empty() {
        return Err(ReverseGeocodeError::MissingApiKey);
    }
    if !wgs84_lat.is_finite() || !wgs84_lng.is_finite() {
        return Err(ReverseGeocodeError::ProviderRejected(
            "坐标值无效".to_owned(),
        ));
    }
    let (gcj_lat, gcj_lng) = coords::wgs84_to_gcj02(wgs84_lat, wgs84_lng);
    match provider {
        GeocodeProvider::Amap => amap::lookup(&credentials.api_key, gcj_lat, gcj_lng, timeout),
        GeocodeProvider::Tencent => tencent::lookup(&credentials, gcj_lat, gcj_lng, timeout),
    }
}

pub(super) fn fetch_json(
    url: &str,
    secrets: &[&str],
    timeout: Duration,
) -> Result<serde_json::Value, ReverseGeocodeError> {
    let mut response = shared_http_agent()
        .get(url)
        .config()
        .timeout_global(Some(timeout))
        .build()
        .call()
        .map_err(|error| {
            ReverseGeocodeError::Transport(redact_secrets(&error.to_string(), secrets))
        })?;
    let status = response.status().as_u16();
    let body = response.body_mut().read_to_string().map_err(|error| {
        ReverseGeocodeError::Transport(redact_secrets(&error.to_string(), secrets))
    })?;
    if !(200..300).contains(&status) {
        return Err(ReverseGeocodeError::ProviderRejected(format!(
            "HTTP {status}"
        )));
    }
    serde_json::from_str(&body)
        .map_err(|_| ReverseGeocodeError::ProviderRejected("地图服务返回非 JSON 响应".to_owned()))
}

pub(super) fn redact_secrets(text: &str, secrets: &[&str]) -> String {
    secrets.iter().fold(text.to_owned(), |masked, secret| {
        redact_secret(&masked, secret)
    })
}

pub(super) fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_owned();
    }
    let encoded: String = url::form_urlencoded::byte_serialize(secret.as_bytes()).collect();
    let masked = text.replace(secret, "<redacted>");
    if encoded != secret && !encoded.is_empty() {
        masked.replace(&encoded, "<redacted>")
    } else {
        masked
    }
}

pub(super) fn json_string(value: Option<&serde_json::Value>) -> String {
    value
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::redact_secret;

    #[test]
    fn redacts_raw_and_percent_encoded_secrets() {
        let secret = "key+with/slash=123";
        let url_error = "request failed for https://example.com?key=key%2Bwith%2Fslash%3D123";
        let masked = redact_secret(url_error, secret);
        assert!(!masked.contains("key+with"));
        assert!(!masked.contains("key%2Bwith"));
        assert!(masked.contains("<redacted>"));
    }
}
