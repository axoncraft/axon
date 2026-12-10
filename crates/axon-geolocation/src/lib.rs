//! 跨平台地理位置采集、反代理 IP 漂移过滤、坐标纠偏与逆地理编码核心库。
//!
//! - 所有平台层超时、精度阈值、位移阈值与多层缓存 TTL 均收口为本 crate 的内置常量，
//!   避免上层重复定义或产生策略分叉。
//! - 严禁使用公网 IP 定位：在 Clash TUN 等全流量代理场景下，出口 IP 定位必定漂移到
//!   代理节点所在地，本库仅采信硬件/射频来源且误差半径在 [`MAX_ACCURACY_METERS`] 以内的位置。

pub mod coords;
pub mod filter;

#[cfg(feature = "native")]
pub mod native;

#[cfg(feature = "reverse-geocode")]
pub mod reverse_geocode;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 移动端 L1 缓存默认有效期（10 分钟）。
pub const MOBILE_L1_TTL_MS: u64 = 10 * 60 * 1_000;
/// 桌面端 L1 缓存默认有效期（4 小时）。
pub const DESKTOP_L1_TTL_MS: u64 = 240 * 60 * 1_000;
/// 网关 Daemon L1 缓存默认有效期（24 小时）。
pub const DAEMON_L1_TTL_MS: u64 = 1_440 * 60 * 1_000;
/// 缓存到期后触发重解析的最小位移阈值（米）。
pub const DISTANCE_THRESHOLD_METERS: f64 = 150.0;
/// 允许采信的最大定位误差半径（米）；超过视为粗定位或 IP 漂移来源并拒收。
pub const MAX_ACCURACY_METERS: f64 = 500.0;
/// 桌面端 / 网关原生定位单次等待上限（毫秒）。
pub const NATIVE_TIMEOUT_DESKTOP_MS: u64 = 2_500;
/// 手动刷新原生定位的单次等待上限（毫秒）。
///
/// 用户主动点「刷新」时不在发消息热路径上，可以等系统定位引擎冷启动：
/// 桌面端与网关共用这一预算，避免首次点击必然报「获取本机位置超时」。
pub const NATIVE_TIMEOUT_MANUAL_MS: u64 = 10_000;
/// 移动端原生定位单次等待上限（毫秒）。
pub const NATIVE_TIMEOUT_MOBILE_MS: u64 = 3_000;
/// 逆地理编码 HTTP 单次超时上限（毫秒）。
pub const REVERSE_GEOCODE_TIMEOUT_MS: u64 = 2_500;
/// Daemon L2 空间网格缓存有效期（7 天）。
pub const GRID_CACHE_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
/// Daemon L2 空间网格缓存最大条目数。
pub const GRID_CACHE_MAX_ENTRIES: usize = 1_024;

/// 逆地理编码地图服务商。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GeocodeProvider {
    /// 高德开放平台 Web 服务 API。
    Amap,
    /// 腾讯位置服务 WebService API。
    Tencent,
}

impl GeocodeProvider {
    /// 解析配置字符串为服务商枚举。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "amap" => Some(Self::Amap),
            "tencent" => Some(Self::Tencent),
            _ => None,
        }
    }

    /// 规范化配置字符串标识。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Amap => "amap",
            Self::Tencent => "tencent",
        }
    }

    /// 中文展示名。
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Amap => "高德开放平台",
            Self::Tencent => "腾讯位置服务",
        }
    }
}

/// 操作系统定位来源分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeoPositionSource {
    /// 卫星定位（GPS / 北斗等）。
    Satellite,
    /// 周边 Wi-Fi BSSID 射频定位。
    Wifi,
    /// 移动蜂窝基站定位。
    Cellular,
    /// 公网 IP 反查定位（Clash TUN 下会漂移，必须拦截）。
    IpAddress,
    /// 未标明来源或通用融合定位。
    Unknown,
}

impl GeoPositionSource {
    /// 转为稳定标识字符串。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Satellite => "satellite",
            Self::Wifi => "wifi",
            Self::Cellular => "cellular",
            Self::IpAddress => "ip_address",
            Self::Unknown => "unknown",
        }
    }

    /// 解析来源字符串。
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "satellite" | "gps" => Self::Satellite,
            "wifi" => Self::Wifi,
            "cellular" => Self::Cellular,
            "ip_address" | "ip" => Self::IpAddress,
            _ => Self::Unknown,
        }
    }
}

/// 经纬度与精度采样（统一采用 WGS-84 坐标系）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeoCoordinates {
    /// 纬度（[-90, 90]）。
    pub latitude: f64,
    /// 经度（[-180, 180]）。
    pub longitude: f64,
    /// 定位误差半径（米）。
    pub accuracy_meters: f64,
    /// 定位来源。
    pub source: GeoPositionSource,
    /// 采样时间戳（Unix 毫秒）。
    pub captured_at_ms: u64,
}

/// 原生定位错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum NativeLocationError {
    /// 系统未授予当前应用位置权限，或系统位置服务总开关未开启。
    #[error("系统未开启定位服务或未授予位置权限")]
    PermissionDenied,
    /// 硬件定位结果被反 IP 漂移过滤器拒收。
    #[error("{0}")]
    Filtered(String),
    /// 在超时预算内未能获取有效硬件位置。
    #[error("获取本机位置超时")]
    Timeout,
    /// 当前平台或宿主设备不支持原生定位能力。
    #[error("{0}")]
    Unavailable(String),
}

/// 逆地理编码解析结果（精确到街道级别的可读文本）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAddress {
    /// 面向模型上下文与界面展示的完整街道文本。
    pub formatted_address: String,
    /// 省 / 直辖市。
    pub province: String,
    /// 城市。
    pub city: String,
    /// 区 / 县。
    pub district: String,
    /// 街道 / 乡镇 / 路名。
    pub street: String,
    /// 解析所使用的厂商。
    pub provider: GeocodeProvider,
}

/// 逆地理编码错误（所有错误文本均已脱敏，绝不包含 API Key）。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ReverseGeocodeError {
    /// 缺少对应厂商的 API Key。
    #[error("未配置地图服务商 API 密钥")]
    MissingApiKey,
    /// HTTP 传输失败或超时。
    #[error("请求地图服务失败：{0}")]
    Transport(String),
    /// 服务端返回业务错误码或无效响应体。
    #[error("地图服务返回错误：{0}")]
    ProviderRejected(String),
    /// 返回内容中未包含有效街道地址。
    #[error("地图服务未返回有效街道地址")]
    EmptyAddress,
}

/// 当前进程 Unix 毫秒时间戳。
#[must_use]
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}
