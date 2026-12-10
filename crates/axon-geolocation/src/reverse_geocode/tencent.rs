//! 腾讯位置服务逆地址解析适配器。

use std::time::Duration;

use md5::{Digest, Md5};
use url::Url;

use super::{GeocodeCredentials, fetch_json, json_string};
use crate::{GeocodeProvider, ResolvedAddress, ReverseGeocodeError};

const TENCENT_GEOCODER_ENDPOINT: &str = "https://apis.map.qq.com/ws/geocoder/v1/";

pub(super) fn lookup(
    credentials: &GeocodeCredentials,
    gcj_lat: f64,
    gcj_lng: f64,
    timeout: Duration,
) -> Result<ResolvedAddress, ReverseGeocodeError> {
    let secret_key = credentials.secret_key.as_deref();
    let request_url = build_url(&credentials.api_key, secret_key, gcj_lat, gcj_lng)?;
    let mut secrets = vec![credentials.api_key.as_str()];
    secrets.extend(secret_key);
    let json = fetch_json(&request_url, &secrets, timeout)?;
    parse_response(&json)
}

/// 构造请求地址；提供签名密钥（SK）时追加 `sig` 参数。
pub(super) fn build_url(
    api_key: &str,
    secret_key: Option<&str>,
    gcj_lat: f64,
    gcj_lng: f64,
) -> Result<String, ReverseGeocodeError> {
    let mut url = Url::parse(TENCENT_GEOCODER_ENDPOINT)
        .map_err(|_| ReverseGeocodeError::Transport("腾讯位置服务地址无效".to_owned()))?;
    let location = format!("{gcj_lat:.6},{gcj_lng:.6}");
    let params = [
        ("location", location.as_str()),
        ("key", api_key),
        ("get_poi", "0"),
    ];
    let signature = secret_key.map(|secret| sign_request(url.path(), &params, secret));
    {
        let mut query = url.query_pairs_mut();
        for (name, value) in params {
            query.append_pair(name, value);
        }
        if let Some(sig) = signature.as_deref() {
            query.append_pair("sig", sig);
        }
    }
    Ok(url.into())
}

/// 计算腾讯位置服务 WebService 签名：
/// `md5(请求路径 + "?" + 按参数名升序拼接的原始参数 + SK)`，结果为 32 位小写十六进制。
/// 参数值使用未经 URL 编码的原文，`sig` 自身不参与签名。
fn sign_request(path: &str, params: &[(&str, &str)], secret_key: &str) -> String {
    let mut sorted = params.to_vec();
    sorted.sort_by(|left, right| left.0.cmp(right.0));
    let query = sorted
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    let mut hasher = Md5::new();
    hasher.update(format!("{path}?{query}{secret_key}").as_bytes());
    format!("{:x}", hasher.finalize())
}

pub(super) fn parse_response(
    json: &serde_json::Value,
) -> Result<ResolvedAddress, ReverseGeocodeError> {
    let status = json.get("status").and_then(serde_json::Value::as_i64);
    if status != Some(0) {
        let message = json_string(json.get("message"));
        let code_text = status.map_or_else(|| "unknown".to_owned(), |code| code.to_string());
        let detail = if message.is_empty() {
            format!("腾讯位置服务返回错误（status={code_text}）")
        } else {
            format!("{message}（status={code_text}）")
        };
        return Err(ReverseGeocodeError::ProviderRejected(detail));
    }

    let Some(result) = json.get("result") else {
        return Err(ReverseGeocodeError::EmptyAddress);
    };
    let comp = result.get("address_component");
    let province = json_string(comp.and_then(|v| v.get("province")));
    let city = json_string(comp.and_then(|v| v.get("city")));
    let district = json_string(comp.and_then(|v| v.get("district")));
    let street = json_string(comp.and_then(|v| v.get("street")));
    let street_number = json_string(comp.and_then(|v| v.get("street_number")));
    let recommend = json_string(
        result
            .get("formatted_addresses")
            .and_then(|v| v.get("recommend")),
    );
    let base_address = json_string(result.get("address"));

    let mut formatted_address = String::new();
    for part in [&province, &city, &district] {
        if !part.is_empty() && !formatted_address.contains(part.as_str()) {
            formatted_address.push_str(part);
        }
    }
    if !recommend.is_empty() {
        if !formatted_address.is_empty() && recommend.starts_with(&formatted_address) {
            formatted_address = recommend;
        } else {
            formatted_address.push_str(&recommend);
        }
    } else if !base_address.is_empty() {
        formatted_address = base_address;
    } else if !street_number.is_empty() {
        formatted_address.push_str(&street_number);
    } else if !street.is_empty() {
        formatted_address.push_str(&street);
    }

    if formatted_address.is_empty() {
        return Err(ReverseGeocodeError::EmptyAddress);
    }

    let street_summary = if !street_number.is_empty() {
        street_number
    } else {
        street
    };

    Ok(ResolvedAddress {
        formatted_address,
        province,
        city,
        district,
        street: street_summary,
        provider: GeocodeProvider::Tencent,
    })
}

#[cfg(test)]
mod tests {
    use super::{build_url, parse_response, sign_request};
    use crate::{GeocodeProvider, ReverseGeocodeError};

    #[test]
    fn builds_lat_lng_ordered_query() {
        let url = build_url("secret-qq-key", None, 31.2397, 121.4998).expect("url should build");
        assert!(url.contains("location=31.239700%2C121.499800"));
        assert!(!url.contains("sig="), "未配置 SK 时不应附带签名");
    }

    #[test]
    fn signature_matches_reference_md5() {
        // 参考值由独立 MD5 工具对下列原文计算：
        // /ws/geocoder/v1/?get_poi=0&key=KEY123&location=39.984154,116.307490SK456
        let sig = sign_request(
            "/ws/geocoder/v1/",
            &[
                ("location", "39.984154,116.307490"),
                ("key", "KEY123"),
                ("get_poi", "0"),
            ],
            "SK456",
        );
        assert_eq!(sig, "9ac3fa32df9d53a94cf3f680c1e1525c");
    }

    #[test]
    fn appends_signature_when_secret_key_is_present() {
        let url = build_url("KEY123", Some("SK456"), 39.984_154, 116.307_49).expect("build");
        assert!(url.contains("sig=9ac3fa32df9d53a94cf3f680c1e1525c"));
        assert!(!url.contains("SK456"), "SK 原文不得出现在请求地址");
    }

    #[test]
    fn prefers_deduplicated_admin_prefix_plus_recommend() {
        let fixture = serde_json::json!({
            "status": 0,
            "message": "query ok",
            "result": {
                "address": "上海市浦东新区世纪大道",
                "formatted_addresses": {
                    "recommend": "陆家嘴环路金茂大厦东侧约50米"
                },
                "address_component": {
                    "province": "上海市",
                    "city": "上海市",
                    "district": "浦东新区",
                    "street": "世纪大道",
                    "street_number": "世纪大道88号"
                }
            }
        });
        let parsed = parse_response(&fixture).expect("should parse");
        assert_eq!(parsed.provider, GeocodeProvider::Tencent);
        assert_eq!(
            parsed.formatted_address,
            "上海市浦东新区陆家嘴环路金茂大厦东侧约50米"
        );
        assert_eq!(parsed.street, "世纪大道88号");
    }

    #[test]
    fn rejects_quota_or_key_error() {
        let fixture = serde_json::json!({
            "status": 121,
            "message": "此key每日调用量已达到上限"
        });
        let err = parse_response(&fixture).expect_err("should fail");
        assert_eq!(
            err,
            ReverseGeocodeError::ProviderRejected(
                "此key每日调用量已达到上限（status=121）".to_owned()
            )
        );
    }
}
