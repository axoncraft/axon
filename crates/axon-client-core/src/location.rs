//! 跨端共享的地理位置协议 DTO、网关调用与 L1 缓存辅助逻辑。
//!
//! 桌面端（4 小时 L1）与移动端（10 分钟 L1）共用同一套网关协议、反代理 IP 过滤规则
//! 与 Haversine 150 米位移阈值计算。

use std::f64::consts::PI;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::gateway;

/// 移动端 L1 缓存默认有效期（10 分钟）。
pub const MOBILE_L1_TTL_MS: u64 = 10 * 60 * 1_000;
/// 桌面端 L1 缓存默认有效期（4 小时）。
pub const DESKTOP_L1_TTL_MS: u64 = 240 * 60 * 1_000;
/// 网关软状态缓存有效期（60 秒），减少发消息前的频繁 `/api/v1/location/status` 查询。
pub const STATUS_SOFT_TTL_MS: u64 = 60 * 1_000;
/// 网关位置总开关处于关闭态时的软缓存有效期（5 分钟），避免频繁请求。
pub const STATUS_SOFT_DISABLED_TTL_MS: u64 = 5 * 60 * 1_000;
/// 发消息热路径探测网关位置状态的快速超时上限。
const STATUS_FAST_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(600);
/// 缓存到期后触发重解析的最小位移阈值（米）。
pub const DISPLACEMENT_THRESHOLD_METERS: f64 = 150.0;
/// 允许采信的最大定位误差半径（米）；超过视为粗定位或 IP 漂移来源并拒收。
pub const MAX_ACCURACY_METERS: f64 = 500.0;

const EARTH_RADIUS_METERS: f64 = 6_371_000.0;
const LOCATION_STATUS_ROUTE: &str = "/location/status";
const LOCATION_REFRESH_ROUTE: &str = "/location/refresh";
const LOCATION_TEST_ROUTE: &str = "/location/test";
const LOCATION_RESOLVE_ROUTE: &str = "/location/resolve";

/// 客户端随消息提交给网关的地理位置采样（camelCase）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientLocationSubmission {
    /// WGS-84 纬度。
    pub latitude: f64,
    /// WGS-84 经度。
    pub longitude: f64,
    /// 定位误差半径（米）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accuracy_meters: Option<f64>,
    /// 定位来源分类（gps / wifi / cellular / fused / unknown）。
    pub source: String,
    /// 采样时间戳（Unix 毫秒）。
    pub captured_at_ms: u64,
    /// 客户端 L1 缓存中已有的街道地址（用于网关直接复用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_address: Option<String>,
    /// 与 `cached_address` 配套的服务商标识。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_provider: Option<String>,
    /// 发起方客户端类型（desktop / app）。
    pub client_kind: String,
}

impl PartialEq for ClientLocationSubmission {
    fn eq(&self, other: &Self) -> bool {
        self.latitude.to_bits() == other.latitude.to_bits()
            && self.longitude.to_bits() == other.longitude.to_bits()
            && self.accuracy_meters.map(f64::to_bits) == other.accuracy_meters.map(f64::to_bits)
            && self.source == other.source
            && self.captured_at_ms == other.captured_at_ms
            && self.cached_address == other.cached_address
            && self.cached_provider == other.cached_provider
            && self.client_kind == other.client_kind
    }
}

impl Eq for ClientLocationSubmission {}

/// 网关侧位置与开关状态只读视图。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonLocationStatus {
    /// 是否开启地理位置上下文总开关。
    pub enabled: bool,
    /// 当前启用的逆地理编码厂商（tencent / amap）。
    pub provider: String,
    /// 当前厂商对应的密钥环境变量名。
    pub api_key_env: String,
    /// 密钥是否已在配置或进程环境中存在。
    pub api_key_configured: bool,
    /// 腾讯签名密钥（SK）环境变量名；为空表示不签名，旧网关不返回该字段。
    #[serde(default)]
    pub secret_key_env: String,
    /// 签名密钥是否已就绪。
    #[serde(default)]
    pub secret_key_configured: bool,
    /// 网关最近一次解析得到的街道地址。
    #[serde(default)]
    pub daemon_address: Option<String>,
    /// 网关位置最近一次更新时间戳（Unix 毫秒）。
    #[serde(default)]
    pub daemon_updated_at_ms: Option<u64>,
    /// 网关当前定位状态中文描述。
    pub daemon_status: String,
    /// 网关 L2 空间网格缓存条目数。
    #[serde(default)]
    pub l2_cache_entries: usize,
}

/// 地图服务商连通性测试回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationTestResult {
    /// 是否连通且返回有效街道地址。
    pub ok: bool,
    /// 参与测试的服务商标识。
    pub provider: String,
    /// 测试样本返回的可读街道地址。
    #[serde(default)]
    pub address: Option<String>,
    /// 测试结论或失败原因说明。
    pub message: String,
    /// 本次外部调用耗时（毫秒）。
    pub latency_ms: u64,
}

/// 坐标逆地理编码解析回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationResolveResult {
    /// 解析得到的完整街道文本。
    pub address: String,
    /// 执行本次解析的服务商标识。
    pub provider: String,
    /// 是否命中网关 L2 空间网格缓存。
    pub cached: bool,
    /// 解析完成时间戳（Unix 毫秒）。
    pub resolved_at_ms: u64,
}

/// 客户端本地磁盘缓存的最近一次位置快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientLocationCacheEntry {
    /// WGS-84 纬度。
    pub latitude: f64,
    /// WGS-84 经度。
    pub longitude: f64,
    /// 定位误差半径（米）。
    #[serde(default)]
    pub accuracy_meters: Option<f64>,
    /// 定位来源分类。
    pub source: String,
    /// 采样时间戳（Unix 毫秒）。
    pub captured_at_ms: u64,
    /// 最近一次解析得到的街道文本。
    #[serde(default)]
    pub address: Option<String>,
    /// 对应服务商标识。
    #[serde(default)]
    pub provider: Option<String>,
}

/// 前端「位置」设置页展示的本机位置状态视图。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientLocationStateView {
    /// 本机最近一次解析到的街道地址。
    #[serde(default)]
    pub address: Option<String>,
    /// 本机定位来源分类。
    #[serde(default)]
    pub source: Option<String>,
    /// 本机定位误差半径（米）。
    #[serde(default)]
    pub accuracy_meters: Option<f64>,
    /// 本机定位最后更新时间戳（Unix 毫秒）。
    #[serde(default)]
    pub updated_at_ms: Option<u64>,
    /// 本机定位状态中文描述。
    pub status: String,
    /// 本机是否具备原生定位或权限能力。
    pub available: bool,
    /// 缓存街道地址对应的地图服务商标识（用于切厂商时过滤旧地址）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// 查询网关地理位置开关、服务商配置及网关所在位置。
pub fn location_status() -> Result<DaemonLocationStatus, String> {
    let raw = gateway::get_json(LOCATION_STATUS_ROUTE)?;
    serde_json::from_value(raw).map_err(|error| format!("解析位置状态响应失败：{error}"))
}

/// 在消息发送热路径快速读取网关位置状态（限定 600ms 超时，防止阻塞发消息）。
pub fn location_status_fast() -> Result<DaemonLocationStatus, String> {
    let raw = gateway::get_json_at_with_timeout(
        &format!("/api/v1{LOCATION_STATUS_ROUTE}"),
        STATUS_FAST_TIMEOUT,
    )?;
    serde_json::from_value(raw).map_err(|error| format!("解析位置状态响应失败：{error}"))
}

/// 请求网关立即重新采集并解析网关所在位置。
pub fn location_refresh_daemon() -> Result<DaemonLocationStatus, String> {
    let raw = gateway::post_json(LOCATION_REFRESH_ROUTE, &json!({}))?;
    serde_json::from_value(raw).map_err(|error| format!("解析网关位置刷新响应失败：{error}"))
}

/// 请求网关测试高德或腾讯逆地理编码服务商连通性。
pub fn location_test_provider(provider: Option<&str>) -> Result<LocationTestResult, String> {
    let payload = match provider.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => json!({ "provider": value }),
        None => Value::Object(serde_json::Map::new()),
    };
    let raw = gateway::post_json(LOCATION_TEST_ROUTE, &payload)?;
    serde_json::from_value(raw).map_err(|error| format!("解析位置服务测试响应失败：{error}"))
}

/// 将客户端采集到的硬件坐标提交给网关执行反漂移过滤与逆地理编码。
pub fn location_resolve_coords(
    latitude: f64,
    longitude: f64,
    accuracy_meters: Option<f64>,
    source: &str,
) -> Result<LocationResolveResult, String> {
    location_resolve_coords_with_mode(latitude, longitude, accuracy_meters, source, false)
}

/// 后台静默回填专用逆地理编码请求：若网关位置总开关关闭则自动短路。
pub fn location_resolve_coords_background(
    latitude: f64,
    longitude: f64,
    accuracy_meters: Option<f64>,
    source: &str,
) -> Result<LocationResolveResult, String> {
    location_resolve_coords_with_mode(latitude, longitude, accuracy_meters, source, true)
}

fn location_resolve_coords_with_mode(
    latitude: f64,
    longitude: f64,
    accuracy_meters: Option<f64>,
    source: &str,
    background: bool,
) -> Result<LocationResolveResult, String> {
    let raw = gateway::post_json(
        LOCATION_RESOLVE_ROUTE,
        &json!({
            "latitude": latitude,
            "longitude": longitude,
            "accuracyMeters": accuracy_meters,
            "source": source,
            "background": background,
        }),
    )?;
    serde_json::from_value(raw).map_err(|error| format!("解析坐标逆地理编码响应失败：{error}"))
}

/// 返回当前进程 Unix 毫秒时间戳。
#[must_use]
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

/// 判断客户端 L1 缓存是否仍在有效期内。
#[must_use]
pub const fn is_l1_fresh(captured_at_ms: u64, now_ms: u64, ttl_ms: u64) -> bool {
    now_ms.saturating_sub(captured_at_ms) <= ttl_ms
}

/// 计算两个 WGS-84 坐标点之间的球面距离（米）。
#[must_use]
pub fn haversine_distance_meters(lat1: f64, lng1: f64, lat2: f64, lng2: f64) -> f64 {
    if !lat1.is_finite() || !lng1.is_finite() || !lat2.is_finite() || !lng2.is_finite() {
        return f64::INFINITY;
    }
    let d_lat = (lat2 - lat1) * (PI / 180.0);
    let d_lng = (lng2 - lng1) * (PI / 180.0);
    let r_lat1 = lat1 * (PI / 180.0);
    let r_lat2 = lat2 * (PI / 180.0);
    let a = (d_lat / 2.0).sin().powi(2) + r_lat1.cos() * r_lat2.cos() * (d_lng / 2.0).sin().powi(2);
    let c = 2.0 * a.sqrt().atan2((1.0 - a).sqrt());
    EARTH_RADIUS_METERS * c
}

/// 判断新采样与上次缓存坐标位移是否在 150 米以内（可直接复用已有街道文本）。
#[must_use]
pub fn should_reuse_address_by_distance(prev_lat: f64, prev_lng: f64, lat: f64, lng: f64) -> bool {
    haversine_distance_meters(prev_lat, prev_lng, lat, lng) <= DISPLACEMENT_THRESHOLD_METERS
}

/// 校验客户端采集的坐标是否符合反 Clash TUN / IP 漂移标准。
#[must_use]
pub fn is_hardware_sample_acceptable(
    latitude: f64,
    longitude: f64,
    accuracy_meters: Option<f64>,
    source: &str,
) -> bool {
    if !latitude.is_finite()
        || !longitude.is_finite()
        || !(-90.0..=90.0).contains(&latitude)
        || !(-180.0..=180.0).contains(&longitude)
    {
        return false;
    }
    let normalized = source.trim().to_ascii_lowercase();
    if normalized == "ip" || normalized == "ip_address" {
        return false;
    }
    match accuracy_meters {
        Some(acc) => {
            if !acc.is_finite() || acc < 0.0 || acc > MAX_ACCURACY_METERS {
                return false;
            }
        }
        None => {
            if normalized != "satellite" && normalized != "gps" {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{
        DESKTOP_L1_TTL_MS, MOBILE_L1_TTL_MS, is_hardware_sample_acceptable, is_l1_fresh,
        should_reuse_address_by_distance,
    };

    #[test]
    fn l1_freshness_respects_ttl_bounds() {
        assert!(is_l1_fresh(
            1_000,
            1_000 + MOBILE_L1_TTL_MS,
            MOBILE_L1_TTL_MS
        ));
        assert!(!is_l1_fresh(
            1_000,
            1_000 + MOBILE_L1_TTL_MS + 1,
            MOBILE_L1_TTL_MS
        ));
        assert!(is_l1_fresh(
            1_000,
            1_000 + DESKTOP_L1_TTL_MS,
            DESKTOP_L1_TTL_MS
        ));
    }

    #[test]
    fn hardware_filter_blocks_ip_and_coarse_samples() {
        assert!(!is_hardware_sample_acceptable(
            31.2397,
            121.4998,
            Some(20.0),
            "ip_address"
        ));
        assert!(!is_hardware_sample_acceptable(
            31.2397,
            121.4998,
            Some(900.0),
            "wifi"
        ));
        assert!(is_hardware_sample_acceptable(
            31.2397,
            121.4998,
            Some(35.0),
            "wifi"
        ));
        assert!(is_hardware_sample_acceptable(
            31.2397, 121.4998, None, "gps"
        ));
        assert!(!is_hardware_sample_acceptable(
            31.2397, 121.4998, None, "wifi"
        ));
        assert!(!is_hardware_sample_acceptable(
            31.2397, 121.4998, None, "unknown"
        ));
    }

    #[test]
    fn distance_reuse_matches_150_meter_threshold() {
        assert!(should_reuse_address_by_distance(
            31.2397, 121.4998, 31.2402, 121.4998
        ));
        assert!(!should_reuse_address_by_distance(
            31.2397, 121.4998, 31.2450, 121.4998
        ));
    }
}
