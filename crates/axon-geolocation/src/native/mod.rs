//! 跨平台操作系统原生硬件定位入口。

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use crate::{GeoCoordinates, NativeLocationError};

/// 宿主机原生定位能力状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeCapabilityStatus {
    /// 可尝试调用系统硬件/Wi-Fi 定位。
    Available,
    /// 系统关闭了位置服务或未授予本应用权限。
    PermissionDenied,
    /// 当前运行环境不支持原生定位。
    Unsupported(String),
}

impl NativeCapabilityStatus {
    /// 转为稳定前端状态标识。
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::PermissionDenied => "permission_denied",
            Self::Unsupported(_) => "unsupported",
        }
    }

    /// 面向用户与日志的中文说明。
    #[must_use]
    pub fn description(&self) -> &str {
        match self {
            Self::Available => "系统原生定位可用",
            Self::PermissionDenied => "系统未开启定位服务或未授予位置权限",
            Self::Unsupported(reason) => reason.as_str(),
        }
    }
}

/// 探测当前宿主机原生定位能力与授权状态（不触发耗时采集）。
#[must_use]
pub fn probe_native_capability() -> NativeCapabilityStatus {
    #[cfg(target_os = "windows")]
    {
        windows::probe_capability()
    }
    #[cfg(target_os = "macos")]
    {
        macos::probe_capability()
    }
    #[cfg(target_os = "linux")]
    {
        linux::probe_capability()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        NativeCapabilityStatus::Unsupported("当前平台未实现桌面原生定位".to_owned())
    }
}

/// 在给定超时预算内采一次宿主机原生定位，并强制经过反 IP 漂移过滤。
pub fn capture_native_location(timeout_ms: u64) -> Result<GeoCoordinates, NativeLocationError> {
    #[cfg(target_os = "windows")]
    {
        windows::capture(timeout_ms)
    }
    #[cfg(target_os = "macos")]
    {
        macos::capture(timeout_ms)
    }
    #[cfg(target_os = "linux")]
    {
        linux::capture(timeout_ms)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = timeout_ms;
        Err(NativeLocationError::Unavailable(
            "当前平台不支持桌面原生定位".to_owned(),
        ))
    }
}
