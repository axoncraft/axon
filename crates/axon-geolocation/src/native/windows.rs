//! Windows WinRT `Windows.Devices.Geolocation` 原生定位适配器（100% 安全代码）。

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use windows::Devices::Geolocation::{
    GeolocationAccessStatus, Geolocator, PositionAccuracy, PositionSource,
};

use super::NativeCapabilityStatus;
use crate::{GeoCoordinates, GeoPositionSource, NativeLocationError, filter, now_unix_ms};

/// 进程内缓存系统位置权限已放行标记：已授权后跳过重复 `RequestAccessAsync` 线程往返。
static ACCESS_ALLOWED_CACHED: AtomicBool = AtomicBool::new(false);

enum AsyncOutcome<T> {
    Completed(windows::core::Result<T>),
    TimedOut,
}

fn await_async_with_cancel<O, T, J, C>(
    op: O,
    timeout: Duration,
    join_fn: J,
    cancel_fn: C,
) -> AsyncOutcome<T>
where
    O: Clone + Send + 'static,
    T: Send + 'static,
    J: FnOnce(O) -> windows::core::Result<T> + Send + 'static,
    C: FnOnce(&O),
{
    let cancel_handle = op.clone();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(join_fn(op));
    });
    match rx.recv_timeout(timeout) {
        Ok(result) => AsyncOutcome::Completed(result),
        Err(_) => {
            cancel_fn(&cancel_handle);
            AsyncOutcome::TimedOut
        }
    }
}

pub(super) fn probe_capability() -> NativeCapabilityStatus {
    let Ok(op) = Geolocator::RequestAccessAsync() else {
        return NativeCapabilityStatus::Unsupported("无法查询系统位置服务状态".to_owned());
    };
    match await_async_with_cancel(
        op,
        Duration::from_millis(800),
        |async_op| async_op.join(),
        |async_op| {
            let _ = async_op.Cancel();
        },
    ) {
        AsyncOutcome::Completed(Ok(GeolocationAccessStatus::Allowed)) => {
            ACCESS_ALLOWED_CACHED.store(true, Ordering::Release);
            NativeCapabilityStatus::Available
        }
        AsyncOutcome::Completed(Ok(GeolocationAccessStatus::Denied)) => {
            ACCESS_ALLOWED_CACHED.store(false, Ordering::Release);
            NativeCapabilityStatus::PermissionDenied
        }
        AsyncOutcome::Completed(Ok(_)) => {
            NativeCapabilityStatus::Unsupported("系统位置权限状态未就绪".to_owned())
        }
        AsyncOutcome::Completed(Err(error)) => {
            NativeCapabilityStatus::Unsupported(format!("无法查询系统位置服务状态：{error}"))
        }
        AsyncOutcome::TimedOut => {
            NativeCapabilityStatus::Unsupported("系统位置权限检查超时".to_owned())
        }
    }
}

pub(super) fn capture(timeout_ms: u64) -> Result<GeoCoordinates, NativeLocationError> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(500));

    if !ACCESS_ALLOWED_CACHED.load(Ordering::Acquire) {
        let access_op = Geolocator::RequestAccessAsync().map_err(|error| {
            NativeLocationError::Unavailable(format!("位置服务不可用：{error}"))
        })?;
        let remaining_for_access = deadline.saturating_duration_since(Instant::now());
        if remaining_for_access.is_zero() {
            return Err(NativeLocationError::Timeout);
        }
        let access = match await_async_with_cancel(
            access_op,
            remaining_for_access,
            |async_op| async_op.join(),
            |async_op| {
                let _ = async_op.Cancel();
            },
        ) {
            AsyncOutcome::Completed(Ok(status)) => status,
            AsyncOutcome::Completed(Err(error)) => {
                return Err(NativeLocationError::Unavailable(format!(
                    "位置服务不可用：{error}"
                )));
            }
            AsyncOutcome::TimedOut => return Err(NativeLocationError::Timeout),
        };
        if access != GeolocationAccessStatus::Allowed {
            ACCESS_ALLOWED_CACHED.store(false, Ordering::Release);
            return Err(NativeLocationError::PermissionDenied);
        }
        ACCESS_ALLOWED_CACHED.store(true, Ordering::Release);
    }

    let geolocator = Geolocator::new()
        .map_err(|error| NativeLocationError::Unavailable(format!("初始化定位器失败：{error}")))?;
    let _ = geolocator.SetDesiredAccuracy(PositionAccuracy::High);
    let pos_op = geolocator.GetGeopositionAsync().map_err(|error| {
        ACCESS_ALLOWED_CACHED.store(false, Ordering::Release);
        NativeLocationError::Unavailable(format!("采集系统位置失败：{error}"))
    })?;
    let remaining_for_pos = deadline.saturating_duration_since(Instant::now());
    if remaining_for_pos.is_zero() {
        return Err(NativeLocationError::Timeout);
    }
    let position = match await_async_with_cancel(
        pos_op,
        remaining_for_pos,
        |async_op| async_op.join(),
        |async_op| {
            let _ = async_op.Cancel();
        },
    ) {
        AsyncOutcome::Completed(Ok(pos)) => pos,
        AsyncOutcome::Completed(Err(error)) => {
            ACCESS_ALLOWED_CACHED.store(false, Ordering::Release);
            return Err(NativeLocationError::Unavailable(format!(
                "采集系统位置失败：{error}"
            )));
        }
        AsyncOutcome::TimedOut => return Err(NativeLocationError::Timeout),
    };
    let coordinate = position
        .Coordinate()
        .map_err(|error| NativeLocationError::Unavailable(format!("读取坐标对象失败：{error}")))?;
    let point = coordinate
        .Point()
        .and_then(|pt| pt.Position())
        .map_err(|error| NativeLocationError::Unavailable(format!("读取经纬度失败：{error}")))?;
    let accuracy_meters = coordinate
        .Accuracy()
        .map_err(|error| NativeLocationError::Unavailable(format!("读取定位精度失败：{error}")))?;
    let position_source = coordinate
        .PositionSource()
        .map(map_position_source)
        .unwrap_or(GeoPositionSource::Unknown);

    let coords = GeoCoordinates {
        latitude: point.Latitude,
        longitude: point.Longitude,
        accuracy_meters,
        source: position_source,
        captured_at_ms: now_unix_ms(),
    };
    filter::filter_coordinates(coords)
        .map_err(|rejection| NativeLocationError::Filtered(rejection.message()))
}

fn map_position_source(source: PositionSource) -> GeoPositionSource {
    match source {
        PositionSource::Satellite => GeoPositionSource::Satellite,
        PositionSource::WiFi => GeoPositionSource::Wifi,
        PositionSource::Cellular => GeoPositionSource::Cellular,
        // Default / Obfuscated 在无硬件定位源时也可能来自 IP，但仍交由 accuracy_meters <= 500m 门控；
        // IPAddress 则直接零容忍拦截。
        PositionSource::IPAddress => GeoPositionSource::IpAddress,
        _ => GeoPositionSource::Unknown,
    }
}
