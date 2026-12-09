//! Linux `GeoClue2` D-Bus 原生定位适配器（100% 安全代码）。

use std::{sync::mpsc, thread, time::Duration};

use zbus::{
    blocking::{Connection, Proxy},
    zvariant::OwnedObjectPath,
};

use super::NativeCapabilityStatus;
use crate::{GeoCoordinates, GeoPositionSource, NativeLocationError, filter, now_unix_ms};

const GEOCLUE_DEST: &str = "org.freedesktop.GeoClue2";
const GEOCLUE_MANAGER_PATH: &str = "/org/freedesktop/GeoClue2/Manager";
const GEOCLUE_MANAGER_IFACE: &str = "org.freedesktop.GeoClue2.Manager";
const GEOCLUE_CLIENT_IFACE: &str = "org.freedesktop.GeoClue2.Client";
const GEOCLUE_LOCATION_IFACE: &str = "org.freedesktop.GeoClue2.Location";

pub(super) fn probe_capability() -> NativeCapabilityStatus {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = Connection::system().and_then(|conn| {
            Proxy::new(
                &conn,
                GEOCLUE_DEST,
                GEOCLUE_MANAGER_PATH,
                GEOCLUE_MANAGER_IFACE,
            )?
            .get_property::<bool>("InUse")
        });
        let _ = tx.send(result);
    });
    match rx.recv_timeout(Duration::from_millis(800)) {
        Ok(Ok(_)) => NativeCapabilityStatus::Available,
        Ok(Err(error)) => {
            NativeCapabilityStatus::Unsupported(format!("GeoClue2 定位服务不可用：{error}"))
        }
        Err(_) => NativeCapabilityStatus::Unsupported("GeoClue2 定位服务检查超时".to_owned()),
    }
}

pub(super) fn capture(timeout_ms: u64) -> Result<GeoCoordinates, NativeLocationError> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(capture_blocking(timeout_ms));
    });
    match rx.recv_timeout(Duration::from_millis(timeout_ms.max(500))) {
        Ok(result) => result,
        Err(_) => Err(NativeLocationError::Timeout),
    }
}

fn capture_blocking(timeout_ms: u64) -> Result<GeoCoordinates, NativeLocationError> {
    let conn = Connection::system().map_err(|error| {
        NativeLocationError::Unavailable(format!("连接系统 D-Bus 失败：{error}"))
    })?;
    let manager = Proxy::new(
        &conn,
        GEOCLUE_DEST,
        GEOCLUE_MANAGER_PATH,
        GEOCLUE_MANAGER_IFACE,
    )
    .map_err(|error| NativeLocationError::Unavailable(format!("连接 GeoClue2 失败：{error}")))?;
    let client_path: OwnedObjectPath = manager.call("GetClient", &()).map_err(|error| {
        NativeLocationError::Unavailable(format!("获取 GeoClue2 客户端失败：{error}"))
    })?;
    let client = Proxy::new(
        &conn,
        GEOCLUE_DEST,
        client_path.as_str(),
        GEOCLUE_CLIENT_IFACE,
    )
    .map_err(|error| {
        NativeLocationError::Unavailable(format!("初始化 GeoClue2 客户端失败：{error}"))
    })?;

    let _ = client.set_property("DesktopId", "com.axon.desktop");
    // GeoClue2 精度等级：6 = STREET，8 = EXACT
    let _ = client.set_property("RequestedAccuracyLevel", 8u32);
    client.call::<_, _, ()>("Start", &()).map_err(|error| {
        let text = error.to_string();
        if text.contains("AccessDenied") || text.contains("disabled") {
            NativeLocationError::PermissionDenied
        } else {
            NativeLocationError::Unavailable(format!("启动 GeoClue2 定位失败：{text}"))
        }
    })?;

    struct GeoClueStopGuard<'a>(&'a Proxy<'a>);
    impl Drop for GeoClueStopGuard<'_> {
        fn drop(&mut self) {
            let _ = self.0.call::<_, _, ()>("Stop", &());
        }
    }
    let _stop_guard = GeoClueStopGuard(&client);

    let deadline =
        std::time::Instant::now() + Duration::from_millis(timeout_ms.saturating_sub(150));
    let mut location_path: Option<OwnedObjectPath> = None;
    loop {
        if let Ok(path) = client.get_property::<OwnedObjectPath>("Location")
            && path.as_str() != "/"
        {
            location_path = Some(path);
            break;
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(120));
    }
    drop(_stop_guard);

    let Some(path) = location_path else {
        return Err(NativeLocationError::Timeout);
    };
    let location = Proxy::new(&conn, GEOCLUE_DEST, path.as_str(), GEOCLUE_LOCATION_IFACE).map_err(
        |error| NativeLocationError::Unavailable(format!("读取 GeoClue2 位置失败：{error}")),
    )?;
    let latitude: f64 = location
        .get_property("Latitude")
        .map_err(|error| NativeLocationError::Unavailable(format!("读取纬度失败：{error}")))?;
    let longitude: f64 = location
        .get_property("Longitude")
        .map_err(|error| NativeLocationError::Unavailable(format!("读取经度失败：{error}")))?;
    let accuracy_meters: f64 = location
        .get_property("Accuracy")
        .map_err(|error| NativeLocationError::Unavailable(format!("读取精度失败：{error}")))?;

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
