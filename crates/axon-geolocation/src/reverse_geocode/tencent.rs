//! 腾讯位置服务逆地址解析适配器。

use std::time::Duration;

use url::Url;

use super::{fetch_json, json_string};
use crate::{GeocodeProvider, ResolvedAddress, ReverseGeocodeError};

const TENCENT_GEOCODER_ENDPOINT: &str = "https://apis.map.qq.com/ws/geocoder/v1/";

pub(super) fn lookup(
    api_key: &str,
    gcj_lat: f64,
    gcj_lng: f64,
    timeout: Duration,
) -> Result<ResolvedAddress, ReverseGeocodeError> {
    let request_url = build_url(api_key, gcj_lat, gcj_lng)?;
    let json = fetch_json(&request_url, api_key, timeout)?;
    parse_response(&json)
}

pub(super) fn build_url(
    api_key: &str,
    gcj_lat: f64,
    gcj_lng: f64,
) -> Result<String, ReverseGeocodeError> {
    let mut url = Url::parse(TENCENT_GEOCODER_ENDPOINT)
        .map_err(|_| ReverseGeocodeError::Transport("腾讯位置服务地址无效".to_owned()))?;
    url.query_pairs_mut()
        .append_pair("location", &format!("{gcj_lat:.6},{gcj_lng:.6}"))
        .append_pair("key", api_key)
        .append_pair("get_poi", "0");
    Ok(url.into())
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
    use super::{build_url, parse_response};
    use crate::{GeocodeProvider, ReverseGeocodeError};

    #[test]
    fn builds_lat_lng_ordered_query() {
        let url = build_url("secret-qq-key", 31.2397, 121.4998).expect("url should build");
        assert!(url.contains("location=31.239700%2C121.499800"));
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
