//! 高德开放平台逆地理编码适配器。

use std::time::Duration;

use url::Url;

use super::{fetch_json, json_string};
use crate::{GeocodeProvider, ResolvedAddress, ReverseGeocodeError};

const AMAP_REGEO_ENDPOINT: &str = "https://restapi.amap.com/v3/geocode/regeo";

pub(super) fn lookup(
    api_key: &str,
    gcj_lat: f64,
    gcj_lng: f64,
    timeout: Duration,
) -> Result<ResolvedAddress, ReverseGeocodeError> {
    let request_url = build_url(api_key, gcj_lat, gcj_lng)?;
    let json = fetch_json(&request_url, &[api_key], timeout)?;
    parse_response(&json)
}

pub(super) fn build_url(
    api_key: &str,
    gcj_lat: f64,
    gcj_lng: f64,
) -> Result<String, ReverseGeocodeError> {
    let mut url = Url::parse(AMAP_REGEO_ENDPOINT)
        .map_err(|_| ReverseGeocodeError::Transport("高德接口地址无效".to_owned()))?;
    url.query_pairs_mut()
        .append_pair("key", api_key)
        .append_pair("location", &format!("{gcj_lng:.6},{gcj_lat:.6}"))
        .append_pair("extensions", "base")
        .append_pair("output", "JSON");
    Ok(url.into())
}

pub(super) fn parse_response(
    json: &serde_json::Value,
) -> Result<ResolvedAddress, ReverseGeocodeError> {
    let status = json.get("status").and_then(serde_json::Value::as_str);
    if status != Some("1") {
        let info = json_string(json.get("info"));
        let infocode = json_string(json.get("infocode"));
        let detail = match (info.is_empty(), infocode.is_empty()) {
            (false, false) => format!("{info}（code={infocode}）"),
            (false, true) => info,
            _ => "高德逆地理编码返回失败状态".to_owned(),
        };
        return Err(ReverseGeocodeError::ProviderRejected(detail));
    }

    let Some(regeocode) = json.get("regeocode") else {
        return Err(ReverseGeocodeError::EmptyAddress);
    };
    let comp = regeocode.get("addressComponent");
    let province = json_string(comp.and_then(|v| v.get("province")));
    // 高德在直辖市时 `city` 可能是空数组 `[]`
    let city = json_string(comp.and_then(|v| v.get("city")));
    let district = json_string(comp.and_then(|v| v.get("district")));
    let township = json_string(comp.and_then(|v| v.get("township")));
    let street_num = comp.and_then(|v| v.get("streetNumber"));
    let road = json_string(street_num.and_then(|v| v.get("street")));
    let number = json_string(street_num.and_then(|v| v.get("number")));

    let street = match (township.is_empty(), road.is_empty()) {
        (false, false) => format!("{township}{road}{number}"),
        (false, true) => township,
        (true, false) => format!("{road}{number}"),
        (true, true) => String::new(),
    };

    let raw_formatted = json_string(regeocode.get("formatted_address"));
    let formatted_address = if !raw_formatted.is_empty() {
        raw_formatted
    } else {
        let mut assembled = String::new();
        for part in [&province, &city, &district, &street] {
            if !part.is_empty() && !assembled.contains(part.as_str()) {
                assembled.push_str(part);
            }
        }
        assembled
    };

    if formatted_address.is_empty() {
        return Err(ReverseGeocodeError::EmptyAddress);
    }

    Ok(ResolvedAddress {
        formatted_address,
        province,
        city,
        district,
        street,
        provider: GeocodeProvider::Amap,
    })
}

#[cfg(test)]
mod tests {
    use super::{build_url, parse_response};
    use crate::{GeocodeProvider, ReverseGeocodeError, reverse_geocode::redact_secret};

    #[test]
    fn builds_lng_lat_ordered_query_and_redacts_key() {
        let url = build_url("secret-amap-key", 31.2397, 121.4998).expect("url should build");
        assert!(url.contains("location=121.499800%2C31.239700"));
        let masked = redact_secret(&url, "secret-amap-key");
        assert!(!masked.contains("secret-amap-key"));
        assert!(masked.contains("<redacted>"));
    }

    #[test]
    fn parses_municipality_with_array_city_gracefully() {
        let fixture = serde_json::json!({
            "status": "1",
            "info": "OK",
            "regeocode": {
                "formatted_address": "上海市浦东新区陆家嘴街道世纪大道88号",
                "addressComponent": {
                    "province": "上海市",
                    "city": [],
                    "district": "浦东新区",
                    "township": "陆家嘴街道",
                    "streetNumber": {
                        "street": "世纪大道",
                        "number": "88号"
                    }
                }
            }
        });
        let parsed = parse_response(&fixture).expect("should parse");
        assert_eq!(parsed.provider, GeocodeProvider::Amap);
        assert_eq!(
            parsed.formatted_address,
            "上海市浦东新区陆家嘴街道世纪大道88号"
        );
        assert_eq!(parsed.city, "");
        assert_eq!(parsed.street, "陆家嘴街道世纪大道88号");
    }

    #[test]
    fn rejects_error_status_with_readable_reason() {
        let fixture = serde_json::json!({
            "status": "0",
            "info": "INVALID_USER_KEY",
            "infocode": "10001"
        });
        let err = parse_response(&fixture).expect_err("should fail");
        assert_eq!(
            err,
            ReverseGeocodeError::ProviderRejected("INVALID_USER_KEY（code=10001）".to_owned())
        );
    }
}
