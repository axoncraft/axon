//! 移动端地理位置采集（Android 原生 LocationManager / iOS 浏览器回传）、10 分钟 L1 缓存与网关联动 IPC。

use std::{
    fs,
    path::PathBuf,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axon_client_core::{
    connection::store::client_root,
    location::{
        ClientLocationCacheEntry, ClientLocationStateView, ClientLocationSubmission,
        DaemonLocationStatus, LocationTestResult, MOBILE_L1_TTL_MS, STATUS_SOFT_DISABLED_TTL_MS,
        STATUS_SOFT_TTL_MS, is_hardware_sample_acceptable, is_l1_fresh,
        location_refresh_daemon as core_refresh_daemon,
        location_resolve_coords as core_resolve_coords,
        location_resolve_coords_background as core_resolve_coords_background,
        location_status as core_location_status, location_status_fast as core_location_status_fast,
        location_test_provider as core_test_provider, now_unix_ms,
        should_reuse_address_by_distance,
    },
};

use crate::android_tls;

const MOBILE_CACHE_FILE: &str = "mobile-location-cache.json";
const CLIENT_HARD_FAILURE_BACKOFF_MS: u64 = 10 * 60 * 1_000;
const CLIENT_SOFT_FAILURE_BACKOFF_MS: u64 = 2 * 60 * 1_000;
const BACKFILL_DELAY_MS: u64 = 1_200;
#[cfg(target_os = "android")]
const ANDROID_NATIVE_TIMEOUT_MS: i64 = 3_000;
#[cfg(target_os = "android")]
const ANDROID_PERMISSION_TIMEOUT_MS: i64 = 25_000;

static MOBILE_LOCATION_RUNTIME: OnceLock<Mutex<MobileLocationRuntime>> = OnceLock::new();
static STATUS_REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static BACKFILL_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct FlagResetGuard(&'static AtomicBool);

impl Drop for FlagResetGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Debug, Clone)]
struct SoftStatusCache {
    enabled: bool,
    provider: String,
    api_key_configured: bool,
    fetched_at_ms: u64,
}

#[derive(Default)]
struct MobileLocationRuntime {
    status_cache: Option<SoftStatusCache>,
    l1_loaded: bool,
    l1_cache: Option<ClientLocationCacheEntry>,
    last_error: Option<String>,
    capture_failure_until_ms: Option<u64>,
}

fn runtime_mutex() -> &'static Mutex<MobileLocationRuntime> {
    MOBILE_LOCATION_RUNTIME.get_or_init(|| Mutex::new(MobileLocationRuntime::default()))
}

fn cache_file_path() -> PathBuf {
    client_root().join(MOBILE_CACHE_FILE)
}

fn ensure_l1_loaded(state: &mut MobileLocationRuntime) {
    if state.l1_loaded {
        return;
    }
    state.l1_loaded = true;
    let Ok(raw) = fs::read_to_string(cache_file_path()) else {
        return;
    };
    if let Ok(entry) = serde_json::from_str::<ClientLocationCacheEntry>(&raw) {
        state.l1_cache = Some(entry);
    }
}

fn persist_l1_entry(entry: &ClientLocationCacheEntry) {
    let path = cache_file_path();
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let Ok(serialized) = serde_json::to_string_pretty(entry) else {
        return;
    };
    let tmp_path = parent.join(format!("{MOBILE_CACHE_FILE}.tmp"));
    if fs::write(&tmp_path, serialized.as_bytes()).is_ok() {
        let _ = fs::rename(tmp_path, path);
    }
}

fn update_status_cache(status: &DaemonLocationStatus) -> SoftStatusCache {
    let soft = SoftStatusCache {
        enabled: status.enabled,
        provider: status.provider.clone(),
        api_key_configured: status.api_key_configured,
        fetched_at_ms: now_unix_ms(),
    };
    let mut guard = runtime_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.status_cache = Some(soft.clone());
    soft
}

/// 使网关位置开关软缓存与失败退避失效（在设置页修改开关、厂商、切档或保存密钥后立即调用）。
pub fn invalidate_status_cache() {
    let mut guard = runtime_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.status_cache = None;
    guard.capture_failure_until_ms = None;
}

fn spawn_background_status_refresh() {
    if STATUS_REFRESH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    std::thread::spawn(|| {
        let _reset = FlagResetGuard(&STATUS_REFRESH_IN_FLIGHT);
        if let Ok(fresh) = core_location_status_fast() {
            let _ = update_status_cache(&fresh);
        }
    });
}

fn spawn_l1_address_backfill(
    latitude: f64,
    longitude: f64,
    accuracy_meters: Option<f64>,
    source: String,
    captured_at_ms: u64,
    expected_provider: String,
) {
    if BACKFILL_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    std::thread::spawn(move || {
        let _reset = FlagResetGuard(&BACKFILL_IN_FLIGHT);
        // 错峰等待随本轮消息发往网关的解析先写入服务端 L2 网格，避免同坐标双倍调用外部地图 API。
        std::thread::sleep(Duration::from_millis(BACKFILL_DELAY_MS));
        let Ok(resolved) =
            core_resolve_coords_background(latitude, longitude, accuracy_meters, &source)
        else {
            return;
        };
        if resolved.provider != expected_provider {
            return;
        }
        let updated = {
            let mut guard = runtime_mutex()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ensure_l1_loaded(&mut guard);
            let Some(entry) = guard.l1_cache.as_mut() else {
                return;
            };
            if entry.provider.as_deref() != Some(expected_provider.as_str()) {
                return;
            }
            let same_or_close = entry.captured_at_ms == captured_at_ms
                || should_reuse_address_by_distance(
                    entry.latitude,
                    entry.longitude,
                    latitude,
                    longitude,
                );
            if !same_or_close || entry.address.is_some() {
                return;
            }
            entry.address = Some(resolved.address);
            entry.clone()
        };
        persist_l1_entry(&updated);
    });
}

fn read_soft_status() -> Option<SoftStatusCache> {
    let now = now_unix_ms();
    let cached = {
        let guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.status_cache.clone()
    };
    if let Some(entry) = cached {
        let ttl = if entry.enabled {
            STATUS_SOFT_TTL_MS
        } else {
            STATUS_SOFT_DISABLED_TTL_MS
        };
        if now.saturating_sub(entry.fetched_at_ms) <= ttl {
            return Some(entry);
        }
        if !entry.enabled {
            spawn_background_status_refresh();
            return Some(entry);
        }
    }

    let fresh = core_location_status_fast().ok()?;
    Some(update_status_cache(&fresh))
}

#[cfg(target_os = "android")]
fn invoke_android_capture_json() -> Result<String, String> {
    use jni::objects::{JString, JValue};

    android_tls::with_android_bridge(|env, handles| {
        let value = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("captureLocationJson"),
            jni::jni_sig!("(Landroid/content/Context;J)Ljava/lang/String;"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Long(ANDROID_NATIVE_TIMEOUT_MS),
            ],
        )?;
        let obj = value.l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let j_str = env.cast_local::<JString>(obj)?;
        j_str.try_to_string(env).map(Some)
    })?
    .ok_or_else(|| "Android 原生定位返回为空".to_owned())
}

#[cfg(target_os = "android")]
fn request_android_location_permission() -> bool {
    use jni::objects::JValue;

    android_tls::with_android_bridge(|env, handles| {
        let value = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("requestLocationPermissionBlocking"),
            jni::jni_sig!("(Landroid/content/Context;J)Z"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Long(ANDROID_PERMISSION_TIMEOUT_MS),
            ],
        )?;
        value.z()
    })
    .unwrap_or(false)
}

#[cfg(target_os = "android")]
fn capture_android_sample(
    request_permission_if_missing: bool,
) -> Result<(f64, f64, Option<f64>, String, u64), String> {
    let mut raw_json = invoke_android_capture_json()?;
    let mut parsed = serde_json::from_str::<serde_json::Value>(&raw_json)
        .map_err(|error| format!("解析 Android 定位数据失败：{error}"))?;
    if request_permission_if_missing
        && parsed.get("error").and_then(serde_json::Value::as_str) == Some("permission_denied")
        && request_android_location_permission()
    {
        raw_json = invoke_android_capture_json()?;
        parsed = serde_json::from_str::<serde_json::Value>(&raw_json)
            .map_err(|error| format!("解析 Android 定位数据失败：{error}"))?;
    }
    if let Some(code) = parsed.get("error").and_then(serde_json::Value::as_str) {
        return Err(match code {
            "permission_denied" => "系统未授予位置权限或定位服务未开启".to_owned(),
            "timeout" => "获取移动端位置超时".to_owned(),
            _ => "Android 原生定位服务不可用".to_owned(),
        });
    }

    let latitude = parsed
        .get("latitude")
        .and_then(serde_json::Value::as_f64)
        .ok_or_else(|| "Android 定位缺少纬度".to_owned())?;
    let longitude = parsed
        .get("longitude")
        .and_then(serde_json::Value::as_f64)
        .ok_or_else(|| "Android 定位缺少经度".to_owned())?;
    let accuracy_meters = parsed
        .get("accuracyMeters")
        .and_then(serde_json::Value::as_f64);
    let source = parsed
        .get("source")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let captured_at_ms = parsed
        .get("capturedAtMs")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_else(now_unix_ms);

    if !is_hardware_sample_acceptable(latitude, longitude, accuracy_meters, &source) {
        return Err("移动端定位结果未通过反代理精度校验，已忽略".to_owned());
    }
    Ok((latitude, longitude, accuracy_meters, source, captured_at_ms))
}

#[cfg(not(target_os = "android"))]
fn capture_android_sample(
    _request_permission_if_missing: bool,
) -> Result<(f64, f64, Option<f64>, String, u64), String> {
    Err("USE_WEB_GEOLOCATION".to_owned())
}

fn update_cache_from_sample(
    latitude: f64,
    longitude: f64,
    accuracy_meters: Option<f64>,
    source: &str,
    captured_at_ms: u64,
    provider: &str,
) -> ClientLocationSubmission {
    let mut cached_address = None;
    let mut cached_provider = None;
    let mut entry = ClientLocationCacheEntry {
        latitude,
        longitude,
        accuracy_meters,
        source: source.to_owned(),
        captured_at_ms,
        address: None,
        provider: Some(provider.to_owned()),
    };
    {
        let mut guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_l1_loaded(&mut guard);
        if let Some(prev) = guard.l1_cache.as_ref()
            && prev.provider.as_deref() == Some(provider)
            && prev
                .address
                .as_ref()
                .is_some_and(|text| !text.trim().is_empty())
            && should_reuse_address_by_distance(prev.latitude, prev.longitude, latitude, longitude)
        {
            cached_address = prev.address.clone();
            cached_provider = prev.provider.clone();
            entry.address = cached_address.clone();
        }
        guard.l1_cache = Some(entry.clone());
        guard.last_error = None;
        guard.capture_failure_until_ms = None;
    }
    persist_l1_entry(&entry);

    if cached_address.is_none() {
        spawn_l1_address_backfill(
            latitude,
            longitude,
            accuracy_meters,
            source.to_owned(),
            captured_at_ms,
            provider.to_owned(),
        );
    }

    ClientLocationSubmission {
        latitude,
        longitude,
        accuracy_meters,
        source: source.to_owned(),
        captured_at_ms,
        cached_address,
        cached_provider,
        client_kind: "app".to_owned(),
    }
}

/// 发送消息前按需采集移动端硬件位置（开关关闭、无密钥或退避期内立即返回 `None`）。
#[must_use]
pub fn capture_for_message_send() -> Option<ClientLocationSubmission> {
    let status = read_soft_status()?;
    if !status.enabled || !status.api_key_configured {
        return None;
    }

    let now = now_unix_ms();
    {
        let mut guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_l1_loaded(&mut guard);
        if let Some(entry) = guard.l1_cache.as_ref()
            && is_l1_fresh(entry.captured_at_ms, now, MOBILE_L1_TTL_MS)
            && entry.provider.as_deref() == Some(status.provider.as_str())
        {
            if entry.address.is_none() {
                spawn_l1_address_backfill(
                    entry.latitude,
                    entry.longitude,
                    entry.accuracy_meters,
                    entry.source.clone(),
                    entry.captured_at_ms,
                    status.provider.clone(),
                );
            }
            return Some(ClientLocationSubmission {
                latitude: entry.latitude,
                longitude: entry.longitude,
                accuracy_meters: entry.accuracy_meters,
                source: entry.source.clone(),
                captured_at_ms: entry.captured_at_ms,
                cached_address: entry.address.clone(),
                cached_provider: entry.provider.clone(),
                client_kind: "app".to_owned(),
            });
        }
        if guard
            .capture_failure_until_ms
            .is_some_and(|until_ms| now < until_ms)
        {
            return None;
        }
    }

    match capture_android_sample(false) {
        Ok((lat, lng, acc, source, captured_at_ms)) => Some(update_cache_from_sample(
            lat,
            lng,
            acc,
            &source,
            captured_at_ms,
            &status.provider,
        )),
        Err(reason) => {
            if reason != "USE_WEB_GEOLOCATION" {
                let backoff = if reason.contains("超时") {
                    CLIENT_SOFT_FAILURE_BACKOFF_MS
                } else {
                    CLIENT_HARD_FAILURE_BACKOFF_MS
                };
                let mut guard = runtime_mutex()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.last_error = Some(reason);
                guard.capture_failure_until_ms = Some(now_unix_ms().saturating_add(backoff));
            }
            None
        }
    }
}

/// 读取网关侧地理位置状态与网关当前位置。
///
/// # Errors
///
/// 网关不可达时返回中文原因。
#[tauri::command(async)]
pub fn location_status() -> Result<DaemonLocationStatus, String> {
    android_tls::wait_ready();
    let status = core_location_status()?;
    let _ = update_status_cache(&status);
    Ok(status)
}

/// 请求网关立即刷新所在位置。
///
/// # Errors
///
/// 网关不可达、未配置密钥或定位失败时返回中文原因。
#[tauri::command(async)]
pub fn location_refresh_daemon() -> Result<DaemonLocationStatus, String> {
    android_tls::wait_ready();
    core_refresh_daemon()
}

/// 测试高德或腾讯逆地理编码连通性与 API 密钥有效性。
///
/// # Errors
///
/// 网关不可达时返回中文原因。
#[tauri::command(async)]
pub fn location_test_provider(provider: Option<String>) -> Result<LocationTestResult, String> {
    android_tls::wait_ready();
    core_test_provider(provider.as_deref())
}

/// 读取移动端本机当前已缓存的位置状态。
#[tauri::command(async)]
pub fn client_location_state() -> Result<ClientLocationStateView, String> {
    let mut guard = runtime_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ensure_l1_loaded(&mut guard);
    let active_provider = guard
        .status_cache
        .as_ref()
        .map(|status| status.provider.as_str());
    let matching = guard.l1_cache.as_ref().filter(|entry| {
        active_provider.is_none_or(|active| entry.provider.as_deref() == Some(active))
    });
    if let Some(entry) = matching {
        let status = if entry.address.is_some() {
            "已获取".to_owned()
        } else {
            "待解析".to_owned()
        };
        return Ok(ClientLocationStateView {
            address: entry.address.clone(),
            source: Some(entry.source.clone()),
            accuracy_meters: entry.accuracy_meters,
            updated_at_ms: Some(entry.captured_at_ms),
            status,
            available: true,
            provider: entry.provider.clone(),
        });
    }
    let status = guard
        .last_error
        .clone()
        .unwrap_or_else(|| "未获取".to_owned());
    Ok(ClientLocationStateView {
        address: None,
        source: None,
        accuracy_meters: None,
        updated_at_ms: None,
        status,
        available: true,
        provider: None,
    })
}

/// 手动触发一次移动端硬件定位并解析街道文本。
///
/// # Errors
///
/// 系统未授权、定位超时、非 Android 宿主需回退网页定位或网关解析失败时返回中文原因。
#[tauri::command(async)]
pub fn client_refresh_location() -> Result<ClientLocationStateView, String> {
    android_tls::wait_ready();
    {
        let mut guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.capture_failure_until_ms = None;
    }
    let (latitude, longitude, accuracy_meters, source, captured_at_ms) =
        capture_android_sample(true).map_err(|error| {
            let mut guard = runtime_mutex()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if error != "USE_WEB_GEOLOCATION" {
                guard.last_error = Some(error.clone());
            }
            error
        })?;
    mobile_set_client_location_sample_internal(
        latitude,
        longitude,
        accuracy_meters,
        Some(source),
        Some(captured_at_ms),
    )
}

fn mobile_set_client_location_sample_internal(
    latitude: f64,
    longitude: f64,
    accuracy_meters: Option<f64>,
    source: Option<String>,
    captured_at_ms: Option<u64>,
) -> Result<ClientLocationStateView, String> {
    let source = source.unwrap_or_else(|| "unknown".to_owned());
    if !is_hardware_sample_acceptable(latitude, longitude, accuracy_meters, &source) {
        return Err("定位采样精度超出 500 米上限、缺少精度或属于代理 IP 来源，已拒收".to_owned());
    }
    let captured_at_ms = captured_at_ms.unwrap_or_else(now_unix_ms);
    let resolved = core_resolve_coords(latitude, longitude, accuracy_meters, &source)?;
    let entry = ClientLocationCacheEntry {
        latitude,
        longitude,
        accuracy_meters,
        source: source.clone(),
        captured_at_ms,
        address: Some(resolved.address.clone()),
        provider: Some(resolved.provider.clone()),
    };
    {
        let mut guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.l1_loaded = true;
        guard.l1_cache = Some(entry.clone());
        guard.last_error = None;
        guard.capture_failure_until_ms = None;
    }
    persist_l1_entry(&entry);
    Ok(ClientLocationStateView {
        address: Some(resolved.address),
        source: Some(source),
        accuracy_meters,
        updated_at_ms: Some(captured_at_ms),
        status: "已刷新".to_owned(),
        available: true,
        provider: entry.provider,
    })
}

/// 接收前端（iOS / WebView `navigator.geolocation` 回退路径）上报的硬件坐标并写入 L1 缓存。
///
/// # Errors
///
/// 坐标未通过反代理精度校验或网关逆地理编码失败时返回中文原因。
#[tauri::command(async)]
pub fn mobile_set_client_location_sample(
    latitude: f64,
    longitude: f64,
    accuracy_meters: Option<f64>,
    source: Option<String>,
) -> Result<ClientLocationStateView, String> {
    android_tls::wait_ready();
    mobile_set_client_location_sample_internal(latitude, longitude, accuracy_meters, source, None)
}
