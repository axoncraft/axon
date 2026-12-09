//! 高德开放平台与腾讯位置服务逆地理编码统一分发器。

mod amap;
mod tencent;

use std::{sync::OnceLock, time::Duration};

use crate::{
    GeocodeProvider, REVERSE_GEOCODE_TIMEOUT_MS, ResolvedAddress, ReverseGeocodeError, coords,
};

static SHARED_HTTP_AGENT: OnceLock<ureq::Agent> = OnceLock::new();

fn shared_http_agent() -> &'static ureq::Agent {
    SHARED_HTTP_AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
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
    api_key: &str,
    wgs84_lat: f64,
    wgs84_lng: f64,
) -> Result<ResolvedAddress, ReverseGeocodeError> {
    reverse_geocode_with_timeout(
        provider,
        api_key,
        wgs84_lat,
        wgs84_lng,
        Duration::from_millis(REVERSE_GEOCODE_TIMEOUT_MS),
    )
}

/// 带自定义超时时间的逆地理编码请求。
pub fn reverse_geocode_with_timeout(
    provider: GeocodeProvider,
    api_key: &str,
    wgs84_lat: f64,
    wgs84_lng: f64,
    timeout: Duration,
) -> Result<ResolvedAddress, ReverseGeocodeError> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err(ReverseGeocodeError::MissingApiKey);
    }
    if !wgs84_lat.is_finite() || !wgs84_lng.is_finite() {
        return Err(ReverseGeocodeError::ProviderRejected(
            "坐标值无效".to_owned(),
        ));
    }
    let (gcj_lat, gcj_lng) = coords::wgs84_to_gcj02(wgs84_lat, wgs84_lng);
    match provider {
        GeocodeProvider::Amap => amap::lookup(key, gcj_lat, gcj_lng, timeout),
        GeocodeProvider::Tencent => tencent::lookup(key, gcj_lat, gcj_lng, timeout),
    }
}

pub(super) fn fetch_json(
    url: &str,
    api_key: &str,
    timeout: Duration,
) -> Result<serde_json::Value, ReverseGeocodeError> {
    let mut response = shared_http_agent()
        .get(url)
        .config()
        .timeout_global(Some(timeout))
        .build()
        .call()
        .map_err(|error| {
            ReverseGeocodeError::Transport(redact_secret(&error.to_string(), api_key))
        })?;
    let status = response.status().as_u16();
    let body = response.body_mut().read_to_string().map_err(|error| {
        ReverseGeocodeError::Transport(redact_secret(&error.to_string(), api_key))
    })?;
    if !(200..300).contains(&status) {
        return Err(ReverseGeocodeError::ProviderRejected(format!(
            "HTTP {status}"
        )));
    }
    serde_json::from_str(&body)
        .map_err(|_| ReverseGeocodeError::ProviderRejected("地图服务返回非 JSON 响应".to_owned()))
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
