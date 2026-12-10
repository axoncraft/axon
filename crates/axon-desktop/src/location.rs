//! 桌面端地理位置采集、4 小时 L1 磁盘缓存与网关状态联动 IPC。
//!
//! 只有当网关返回 `location.enabled = true` 且已配置对应厂商 API 密钥时，才在
//! 发送消息前按需采集本机坐标；关闭开关时直接短路，不触发操作系统定位权限或硬件定位。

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
        DESKTOP_L1_TTL_MS, DaemonLocationStatus, LocationTestResult, STATUS_SOFT_DISABLED_TTL_MS,
        STATUS_SOFT_TTL_MS, is_l1_fresh, location_refresh_daemon as core_refresh_daemon,
        location_resolve_coords as core_resolve_coords,
        location_resolve_coords_background as core_resolve_coords_background,
        location_status as core_location_status, location_status_fast as core_location_status_fast,
        location_test_provider as core_test_provider, should_reuse_address_by_distance,
    },
};
use axon_config::atomic_write::replace_file_atomically;
use axon_geolocation::{
    NATIVE_TIMEOUT_DESKTOP_MS, NATIVE_TIMEOUT_MANUAL_MS, NativeLocationError,
    native::{NativeCapabilityStatus, capture_native_location, probe_native_capability},
    now_unix_ms,
};
use serde_json::Value;

const DESKTOP_CACHE_FILE: &str = "desktop-location-cache.json";
const CLIENT_HARD_FAILURE_BACKOFF_MS: u64 = 10 * 60 * 1_000;
const CLIENT_SOFT_FAILURE_BACKOFF_MS: u64 = 2 * 60 * 1_000;
const CAPABILITY_PROBE_TTL_MS: u64 = 5 * 60 * 1_000;
const BACKFILL_DELAY_MS: u64 = 1_200;

static DESKTOP_LOCATION_RUNTIME: OnceLock<Mutex<DesktopLocationRuntime>> = OnceLock::new();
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
struct DesktopLocationRuntime {
    status_cache: Option<SoftStatusCache>,
    l1_loaded: bool,
    l1_cache: Option<ClientLocationCacheEntry>,
    last_error: Option<String>,
    capture_failure_until_ms: Option<u64>,
    capability_cache: Option<(NativeCapabilityStatus, u64)>,
}

fn runtime_mutex() -> &'static Mutex<DesktopLocationRuntime> {
    DESKTOP_LOCATION_RUNTIME.get_or_init(|| Mutex::new(DesktopLocationRuntime::default()))
}

fn cache_file_path() -> PathBuf {
    client_root().join(DESKTOP_CACHE_FILE)
}

fn ensure_l1_loaded(state: &mut DesktopLocationRuntime) {
    if state.l1_loaded {
        return;
    }
    state.l1_loaded = true;
    let path = cache_file_path();
    let Ok(raw) = fs::read_to_string(&path) else {
        return;
    };
    if let Ok(entry) = serde_json::from_str::<ClientLocationCacheEntry>(&raw) {
        state.l1_cache = Some(entry);
    }
}

fn persist_l1_entry(entry: &ClientLocationCacheEntry) {
    let Ok(serialized) = serde_json::to_string_pretty(entry) else {
        return;
    };
    let _ = replace_file_atomically(&cache_file_path(), serialized.as_bytes());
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

/// 使网关位置开关软缓存与失败退避失效（在设置页切换开关、厂商、切档或保存密钥后立即调用）。
pub fn invalidate_status_cache() {
    {
        let mut guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.status_cache = None;
        guard.capture_failure_until_ms = None;
        guard.capability_cache = None;
    }
    spawn_background_status_refresh();
}

/// 网关连通后异步预热位置开关状态，使默认关闭态首条消息达到 0ms 零阻塞。
pub fn prewarm_status_async() {
    let should_fetch = {
        let guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.status_cache.is_none()
    };
    if should_fetch {
        spawn_background_status_refresh();
    }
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
        // stale-while-revalidate：无论开关启用或关闭，过期后均由后台异步刷新，热路径保持 0ms。
        spawn_background_status_refresh();
        return Some(entry);
    }

    let fresh = core_location_status_fast().ok()?;
    Some(update_status_cache(&fresh))
}

fn probe_native_capability_cached(now_ms: u64) -> NativeCapabilityStatus {
    {
        let guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((ref status, cached_at)) = guard.capability_cache
            && now_ms.saturating_sub(cached_at) <= CAPABILITY_PROBE_TTL_MS
        {
            return status.clone();
        }
    }
    let probed = probe_native_capability();
    let mut guard = runtime_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.capability_cache = Some((probed.clone(), now_unix_ms()));
    probed
}

fn failure_backoff_ms(error: &NativeLocationError) -> u64 {
    match error {
        NativeLocationError::Timeout => CLIENT_SOFT_FAILURE_BACKOFF_MS,
        NativeLocationError::PermissionDenied
        | NativeLocationError::Unavailable(_)
        | NativeLocationError::Filtered(_) => CLIENT_HARD_FAILURE_BACKOFF_MS,
    }
}

/// 发送消息前按需采集桌面端硬件位置（开关关闭、无密钥或退避期内立即返回 `None`）。
#[must_use]
pub fn capture_for_message_send() -> Option<ClientLocationSubmission> {
    let status = read_soft_status()?;
    if !status.enabled || !status.api_key_configured {
        return None;
    }

    let now = now_unix_ms();
    let mut updated_entry_to_persist = None;
    let cached_hit = {
        let mut guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_l1_loaded(&mut guard);
        if let Some(entry) = guard.l1_cache.as_mut()
            && is_l1_fresh(entry.captured_at_ms, now, DESKTOP_L1_TTL_MS)
        {
            if entry.provider.as_deref() == Some(status.provider.as_str()) {
                Some(ClientLocationSubmission {
                    latitude: entry.latitude,
                    longitude: entry.longitude,
                    accuracy_meters: entry.accuracy_meters,
                    source: entry.source.clone(),
                    captured_at_ms: entry.captured_at_ms,
                    cached_address: entry.address.clone(),
                    cached_provider: entry.provider.clone(),
                    client_kind: "desktop".to_owned(),
                })
            } else {
                // 切换服务商时复用 4h 新鲜坐标，不重采硬件定位，由网关按新厂商补齐街道。
                entry.provider = Some(status.provider.clone());
                entry.address = None;
                updated_entry_to_persist = Some(entry.clone());
                Some(ClientLocationSubmission {
                    latitude: entry.latitude,
                    longitude: entry.longitude,
                    accuracy_meters: entry.accuracy_meters,
                    source: entry.source.clone(),
                    captured_at_ms: entry.captured_at_ms,
                    cached_address: None,
                    cached_provider: None,
                    client_kind: "desktop".to_owned(),
                })
            }
        } else if guard
            .capture_failure_until_ms
            .is_some_and(|until_ms| now < until_ms)
        {
            return None;
        } else {
            None
        }
    };
    if let Some(entry) = updated_entry_to_persist {
        persist_l1_entry(&entry);
    }
    if let Some(hit) = cached_hit {
        return Some(hit);
    }

    let coords = match capture_native_location(NATIVE_TIMEOUT_DESKTOP_MS) {
        Ok(coords) => coords,
        Err(error) => {
            let mut guard = runtime_mutex()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.last_error = Some(error.to_string());
            guard.capture_failure_until_ms =
                Some(now_unix_ms().saturating_add(failure_backoff_ms(&error)));
            return None;
        }
    };

    let mut cached_address = None;
    let mut cached_provider = None;
    let mut updated_entry = ClientLocationCacheEntry {
        latitude: coords.latitude,
        longitude: coords.longitude,
        accuracy_meters: Some(coords.accuracy_meters),
        source: coords.source.as_str().to_owned(),
        captured_at_ms: coords.captured_at_ms,
        address: None,
        provider: Some(status.provider.clone()),
    };

    {
        let mut guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_l1_loaded(&mut guard);
        if let Some(prev) = guard.l1_cache.as_ref()
            && prev.provider.as_deref() == Some(status.provider.as_str())
            && prev
                .address
                .as_ref()
                .is_some_and(|text| !text.trim().is_empty())
            && should_reuse_address_by_distance(
                prev.latitude,
                prev.longitude,
                coords.latitude,
                coords.longitude,
            )
        {
            cached_address = prev.address.clone();
            cached_provider = prev.provider.clone();
            updated_entry.address = cached_address.clone();
        }
        guard.l1_cache = Some(updated_entry.clone());
        guard.last_error = None;
        guard.capture_failure_until_ms = None;
    }
    persist_l1_entry(&updated_entry);

    Some(ClientLocationSubmission {
        latitude: coords.latitude,
        longitude: coords.longitude,
        accuracy_meters: Some(coords.accuracy_meters),
        source: coords.source.as_str().to_owned(),
        captured_at_ms: coords.captured_at_ms,
        cached_address,
        cached_provider,
        client_kind: "desktop".to_owned(),
    })
}

/// 消息成功提交网关后，按需在后台回填桌面端 L1 缓存中的街道地址，避免提交失败时白耗额度。
pub fn schedule_backfill_after_submit(submission: Option<&ClientLocationSubmission>) {
    let Some(sample) = submission else {
        return;
    };
    if sample.cached_address.is_some() {
        return;
    }
    let expected_provider = {
        let guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .status_cache
            .as_ref()
            .map(|status| status.provider.clone())
    };
    let Some(provider) = expected_provider else {
        return;
    };
    spawn_l1_address_backfill(
        sample.latitude,
        sample.longitude,
        sample.accuracy_meters,
        sample.source.clone(),
        sample.captured_at_ms,
        provider,
    );
}

/// 读取网关侧地理位置总状态与网关当前位置。
///
/// # Errors
///
/// 网关不可达或返回格式无效时返回中文原因。
#[tauri::command(async)]
pub fn location_status() -> Result<DaemonLocationStatus, String> {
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
    core_refresh_daemon()
}

/// 测试高德或腾讯逆地理编码连通性与 API 密钥有效性。
///
/// # Errors
///
/// 网关不可达或请求格式异常时返回中文原因。
#[tauri::command(async)]
pub fn location_test_provider(provider: Option<String>) -> Result<LocationTestResult, String> {
    core_test_provider(provider.as_deref())
}

/// 读取桌面端本机当前已缓存的位置状态。
#[tauri::command(async)]
pub fn client_location_state() -> Result<ClientLocationStateView, String> {
    let (matching_entry, last_error, status_enabled) = {
        let mut guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_l1_loaded(&mut guard);
        let active_provider = guard
            .status_cache
            .as_ref()
            .map(|status| status.provider.clone());
        let status_enabled = guard.status_cache.as_ref().map(|status| status.enabled);
        let matching_entry = guard.l1_cache.as_ref().and_then(|entry| {
            let matches_provider = match active_provider.as_deref() {
                Some(active) => entry.provider.as_deref() == Some(active),
                None => true,
            };
            if matches_provider {
                Some(entry.clone())
            } else {
                None
            }
        });
        (matching_entry, guard.last_error.clone(), status_enabled)
    };

    if let Some(entry) = matching_entry {
        let status_text = if entry.address.is_some() {
            "已获取".to_owned()
        } else {
            "待解析".to_owned()
        };
        return Ok(ClientLocationStateView {
            address: entry.address,
            source: Some(entry.source),
            accuracy_meters: entry.accuracy_meters,
            updated_at_ms: Some(entry.captured_at_ms),
            status: status_text,
            available: true,
            provider: entry.provider,
        });
    }

    if let Some(err) = last_error {
        return Ok(ClientLocationStateView {
            address: None,
            source: None,
            accuracy_meters: None,
            updated_at_ms: None,
            status: err,
            available: false,
            provider: None,
        });
    }

    if status_enabled == Some(false) {
        return Ok(ClientLocationStateView {
            address: None,
            source: None,
            accuracy_meters: None,
            updated_at_ms: None,
            status: "未获取".to_owned(),
            available: false,
            provider: None,
        });
    }

    let capability = probe_native_capability_cached(now_unix_ms());
    let available = capability == NativeCapabilityStatus::Available;
    let status = if available {
        "未获取".to_owned()
    } else {
        capability.description().to_owned()
    };
    Ok(ClientLocationStateView {
        address: None,
        source: None,
        accuracy_meters: None,
        updated_at_ms: None,
        status,
        available,
        provider: None,
    })
}

/// 手动触发一次桌面端硬件定位并通过网关解析成街道文本。
///
/// # Errors
///
/// 系统位置权限未授予、获取超时、反代理过滤拦截或网关逆地理编码失败时返回中文原因。
#[tauri::command(async)]
pub fn client_refresh_location() -> Result<ClientLocationStateView, String> {
    {
        let mut guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.capture_failure_until_ms = None;
        guard.capability_cache = None;
    }
    let coords = capture_native_location(NATIVE_TIMEOUT_MANUAL_MS).map_err(|error| {
        let message = error.to_string();
        let mut guard = runtime_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last_error = Some(message.clone());
        message
    })?;

    let resolved = core_resolve_coords(
        coords.latitude,
        coords.longitude,
        Some(coords.accuracy_meters),
        coords.source.as_str(),
    )?;

    let entry = ClientLocationCacheEntry {
        latitude: coords.latitude,
        longitude: coords.longitude,
        accuracy_meters: Some(coords.accuracy_meters),
        source: coords.source.as_str().to_owned(),
        captured_at_ms: coords.captured_at_ms,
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
        source: Some(entry.source),
        accuracy_meters: entry.accuracy_meters,
        updated_at_ms: Some(entry.captured_at_ms),
        status: "已刷新".to_owned(),
        available: true,
        provider: entry.provider,
    })
}

/// 调试桥命令分派：保持桌面窗口与 `--serve` 调试桥行为一致。
pub(crate) fn dispatch_dev_command(command: &str, args: &Value) -> Option<Result<Value, String>> {
    let result = match command {
        "location_status" => location_status()
            .and_then(|val| serde_json::to_value(val).map_err(|err| err.to_string())),
        "location_refresh_daemon" => location_refresh_daemon()
            .and_then(|val| serde_json::to_value(val).map_err(|err| err.to_string())),
        "location_test_provider" => {
            let provider = args
                .get("provider")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            location_test_provider(provider)
                .and_then(|val| serde_json::to_value(val).map_err(|err| err.to_string()))
        }
        "client_location_state" => client_location_state()
            .and_then(|val| serde_json::to_value(val).map_err(|err| err.to_string())),
        "client_refresh_location" => client_refresh_location()
            .and_then(|val| serde_json::to_value(val).map_err(|err| err.to_string())),
        _ => return None,
    };
    Some(result)
}
