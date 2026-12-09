//! macOS `CoreLocation` 原生定位适配器。
//!
//! 仅本模块包含与 `objc2-core-location` 对接的 FFI `unsafe` 调用；公开接口与其余模块均安全封装。

use std::{thread, time::Duration};

use objc2_core_location::{CLAuthorizationStatus, CLLocationManager};
use objc2_foundation::{NSDate, NSRunLoop};

use super::NativeCapabilityStatus;
use crate::{GeoCoordinates, GeoPositionSource, NativeLocationError, filter, now_unix_ms};

/// 允许采信的系统缓存定位最大新鲜度（秒），避免返回数小时前的陈旧或 IP 缓存坐标。
const MAX_CACHED_LOCATION_AGE_SECS: f64 = 600.0;

pub(super) fn probe_capability() -> NativeCapabilityStatus {
    // SAFETY: CLLocationManager 类/实例方法遵循 macOS CoreLocation 线程调用契约。
    unsafe {
        let manager = CLLocationManager::new();
        if !manager.locationServicesEnabled() {
            return NativeCapabilityStatus::PermissionDenied;
        }
        match manager.authorizationStatus() {
            CLAuthorizationStatus::Denied | CLAuthorizationStatus::Restricted => {
                NativeCapabilityStatus::PermissionDenied
            }
            _ => NativeCapabilityStatus::Available,
        }
    }
}

pub(super) fn capture(timeout_ms: u64) -> Result<GeoCoordinates, NativeLocationError> {
    // SAFETY: 在有效初始化的 CLLocationManager 上调用只读状态与一次位置采样接口。
    unsafe {
        let manager = CLLocationManager::new();
        if !manager.locationServicesEnabled() {
            return Err(NativeLocationError::PermissionDenied);
        }
        let status = manager.authorizationStatus();
        if status == CLAuthorizationStatus::Denied || status == CLAuthorizationStatus::Restricted {
            return Err(NativeLocationError::PermissionDenied);
        }
        if status == CLAuthorizationStatus::NotDetermined {
            manager.requestWhenInUseAuthorization();
        }
        manager.startUpdatingLocation();

        let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms.max(300));
        let mut captured = None;
        while std::time::Instant::now() < deadline {
            if let Some(loc) = manager.location() {
                let coord = loc.coordinate();
                let accuracy = loc.horizontalAccuracy();
                let age_secs = loc.timestamp().timeIntervalSinceNow().abs();
                if accuracy >= 0.0
                    && age_secs.is_finite()
                    && age_secs <= MAX_CACHED_LOCATION_AGE_SECS
                {
                    captured = Some((coord.latitude, coord.longitude, accuracy));
                    break;
                }
            }
            let step_start = std::time::Instant::now();
            let limit_date = NSDate::dateWithTimeIntervalSinceNow(0.1);
            NSRunLoop::currentRunLoop().runUntilDate(&limit_date);
            let elapsed = step_start.elapsed();
            if elapsed < Duration::from_millis(50) {
                thread::sleep(Duration::from_millis(50) - elapsed);
            }
        }
        manager.stopUpdatingLocation();

        let Some((latitude, longitude, accuracy_meters)) = captured else {
            return Err(NativeLocationError::Timeout);
        };
        let coords = GeoCoordinates {
            latitude,
            longitude,
            accuracy_meters,
            source: GeoPositionSource::Unknown,
            captured_at_ms: now_unix_ms(),
        };
        filter::filter_coordinates(coords)
            .map_err(|rejection| NativeLocationError::Filtered(rejection.message()))
    }
}
