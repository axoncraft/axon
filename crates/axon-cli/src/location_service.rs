//! 地理位置解析服务：Daemon / Client L1+L2 缓存、反代理漂移与高德/腾讯逆地理编码。
//!
//! 严格按需解析：只有配置 `location.enabled = true` 时才在消息发送路径触发定位或逆地理；
//! 设置页的「测试解析」「立即刷新」不受运行态总开关关闭限制，用于提前验证密钥与硬件权限。

use std::{
    path::Path,
    time::{Duration, Instant},
};

use axon_config::{
    AxonConfig, ConfigLoader, load_provider_credentials_from_env_file, provider_credential,
};
use axon_geolocation::{
    GeoCoordinates, GeoPositionSource, GeocodeProvider, NATIVE_TIMEOUT_DESKTOP_MS,
    NATIVE_TIMEOUT_MANUAL_MS, NativeLocationError, REVERSE_GEOCODE_TIMEOUT_MS, ResolvedAddress,
    filter::{LocationFilterRejection, filter_coordinates},
    native::{NativeCapabilityStatus, capture_native_location},
    now_unix_ms,
    reverse_geocode::{self, GeocodeCredentials},
};
use serde::Serialize;
use serde_json::Value;

use crate::location_cache::{
    DAEMON_HARD_FAILURE_BACKOFF_MS, DAEMON_SOFT_FAILURE_BACKOFF_MS, DaemonLocationCache,
    L2FlightAcquire, acquire_or_wait_l2_flight, insert_l2,
    invalidate_daemon_backoff_and_capability, is_daemon_in_failure_backoff, lookup_l2, make_l2_key,
    probe_native_capability_cached, read_daemon_l1_coords_if_fresh, read_daemon_l1_if_fresh,
    record_daemon_failure, record_env_file_loaded, reuse_daemon_l1_by_distance,
    should_reload_env_file, snapshot_daemon_status, store_daemon_l1, try_acquire_daemon_capture,
};

const ENV_FILE_NAME: &str = ".env";
const TEST_BENCHMARK_LAT: f64 = 39.9042;
const TEST_BENCHMARK_LNG: f64 = 116.4074;

/// 单轮消息上下文中的已解析位置。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ResolvedTurnLocations {
    pub(crate) client_location: Option<String>,
    pub(crate) daemon_location: Option<String>,
}

/// 网关与整体位置状态只读视图。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DaemonLocationStatusView {
    pub(crate) enabled: bool,
    pub(crate) provider: String,
    pub(crate) api_key_env: String,
    pub(crate) api_key_configured: bool,
    /// 腾讯签名密钥（SK）环境变量名；留空表示不签名，高德无此项。
    pub(crate) secret_key_env: String,
    pub(crate) secret_key_configured: bool,
    pub(crate) daemon_address: Option<String>,
    pub(crate) daemon_updated_at_ms: Option<u64>,
    pub(crate) daemon_status: String,
    pub(crate) l2_cache_entries: usize,
}

/// 地图服务商连通性测试结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocationTestResponse {
    pub(crate) ok: bool,
    pub(crate) provider: String,
    pub(crate) address: Option<String>,
    pub(crate) message: String,
    pub(crate) latency_ms: u64,
}

/// 经纬度解析回执（供客户端刷新本机地址并写入客户端 L1 缓存）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocationResolveResponse {
    pub(crate) address: String,
    pub(crate) provider: String,
    pub(crate) cached: bool,
    pub(crate) resolved_at_ms: u64,
}

#[derive(Debug)]
struct ClientTransportSample {
    coords: GeoCoordinates,
    cached_address: Option<String>,
    cached_provider: Option<String>,
    is_local_desktop: bool,
}

fn read_non_empty_credential(env_name: &str) -> Option<String> {
    provider_credential(env_name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// 读取当前服务商的签名密钥环境变量名；仅腾讯位置服务支持签名，空值表示不签名。
fn secret_env_name(config: &AxonConfig, provider: GeocodeProvider) -> Option<String> {
    match provider {
        GeocodeProvider::Amap => None,
        GeocodeProvider::Tencent => Some(config.location.tencent_secret_key_env.trim().to_owned())
            .filter(|name| !name.is_empty()),
    }
}

fn read_credentials(env_name: &str, secret_env: Option<&str>) -> Option<GeocodeCredentials> {
    let api_key = read_non_empty_credential(env_name)?;
    let secret_key = secret_env.and_then(read_non_empty_credential);
    Some(GeocodeCredentials::new(api_key, secret_key.as_deref()))
}

fn resolve_provider_and_key(
    config: &AxonConfig,
    config_path: &Path,
    provider_override: Option<&str>,
    force_reload_env: bool,
) -> Result<(GeocodeProvider, String, Option<GeocodeCredentials>), String> {
    let raw_provider = provider_override.unwrap_or(config.location.provider.as_str());
    let provider = GeocodeProvider::parse(raw_provider)
        .ok_or_else(|| "location.provider 必须为 tencent 或 amap".to_owned())?;
    let env_name = match provider {
        GeocodeProvider::Amap => config.location.amap_api_key_env.trim().to_owned(),
        GeocodeProvider::Tencent => config.location.tencent_api_key_env.trim().to_owned(),
    };
    let secret_env = secret_env_name(config, provider);
    if let Some(parent) = config_path.parent() {
        let env_path = parent.join(ENV_FILE_NAME);
        if should_reload_env_file(&env_path, force_reload_env) {
            let _ = load_provider_credentials_from_env_file(&env_path);
            record_env_file_loaded(&env_path);
        }
    }
    let credentials = read_credentials(&env_name, secret_env.as_deref());
    Ok((provider, env_name, credentials))
}

/// 当前服务商的签名密钥是否已就绪；高德或未配置 SK 变量名时恒为假。
fn secret_key_configured(config: &AxonConfig, provider: GeocodeProvider) -> bool {
    secret_env_name(config, provider)
        .as_deref()
        .and_then(read_non_empty_credential)
        .is_some()
}
fn resolve_coords_with_l2(
    runtime_root: &Path,
    provider: GeocodeProvider,
    credentials: &GeocodeCredentials,
    lat: f64,
    lng: f64,
    allow_remote_http: bool,
) -> Result<(String, bool, u64), String> {
    if let Some(hit) = lookup_l2(runtime_root, provider, lat, lng) {
        return Ok((hit.address, true, hit.resolved_at_ms));
    }
    if !allow_remote_http {
        return Err("子代理轮次仅复用缓存".to_owned());
    }
    let l2_key = make_l2_key(provider, lat, lng);
    let _flight_guard = match acquire_or_wait_l2_flight(
        &l2_key,
        Duration::from_millis(REVERSE_GEOCODE_TIMEOUT_MS + 500),
    ) {
        L2FlightAcquire::Leader(guard) => Some(guard),
        L2FlightAcquire::Waited => {
            if let Some(hit) = lookup_l2(runtime_root, provider, lat, lng) {
                return Ok((hit.address, true, hit.resolved_at_ms));
            }
            None
        }
    };
    if let Some(hit) = lookup_l2(runtime_root, provider, lat, lng) {
        return Ok((hit.address, true, hit.resolved_at_ms));
    }
    let resolved: ResolvedAddress = reverse_geocode::reverse_geocode_with_timeout(
        provider,
        credentials,
        lat,
        lng,
        Duration::from_millis(REVERSE_GEOCODE_TIMEOUT_MS),
    )
    .map_err(|error| error.to_string())?;
    let resolved_at_ms = now_unix_ms();
    insert_l2(
        runtime_root,
        provider,
        lat,
        lng,
        &resolved.formatted_address,
        resolved_at_ms,
    );
    Ok((resolved.formatted_address, false, resolved_at_ms))
}

fn effective_accuracy_meters(
    accuracy_meters: Option<f64>,
    source: GeoPositionSource,
) -> Result<f64, String> {
    match accuracy_meters {
        Some(acc) => Ok(acc),
        None if source == GeoPositionSource::Satellite => Ok(50.0),
        None => Err("定位采样缺少误差半径且非卫星来源，已忽略".to_owned()),
    }
}

fn parse_client_sample(transport_context: Option<&Value>) -> Option<ClientTransportSample> {
    let payload = transport_context?.get("clientLocation")?;
    let latitude = payload.get("latitude").and_then(Value::as_f64)?;
    let longitude = payload.get("longitude").and_then(Value::as_f64)?;
    let source = payload
        .get("source")
        .and_then(Value::as_str)
        .map(GeoPositionSource::parse)
        .unwrap_or(GeoPositionSource::Unknown);
    let accuracy_meters = match effective_accuracy_meters(
        payload.get("accuracyMeters").and_then(Value::as_f64),
        source,
    ) {
        Ok(value) => value,
        Err(reason) => {
            axon_logger::warning(&format!("client_location_rejected: {reason}"));
            return None;
        }
    };
    let captured_at_ms = payload
        .get("capturedAtMs")
        .and_then(Value::as_u64)
        .unwrap_or_else(now_unix_ms);
    let cached_address = payload
        .get("cachedAddress")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let cached_provider = payload
        .get("cachedProvider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let client_kind = payload
        .get("clientKind")
        .and_then(Value::as_str)
        .map(str::trim);
    let local_loopback = payload
        .get("localLoopback")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_local_desktop = local_loopback && client_kind == Some("desktop");
    Some(ClientTransportSample {
        coords: GeoCoordinates {
            latitude,
            longitude,
            accuracy_meters,
            source,
            captured_at_ms,
        },
        cached_address,
        cached_provider,
        is_local_desktop,
    })
}

fn resolve_client_for_turn(
    runtime_root: &Path,
    provider: GeocodeProvider,
    credentials: &GeocodeCredentials,
    sample: &ClientTransportSample,
    allow_remote_http: bool,
) -> Option<String> {
    if let (Some(cached_addr), Some(cached_prov)) = (
        sample.cached_address.as_ref(),
        sample.cached_provider.as_ref(),
    ) && cached_prov.eq_ignore_ascii_case(provider.as_str())
    {
        return Some(cached_addr.clone());
    }
    let filtered = match filter_coordinates(sample.coords) {
        Ok(coords) => coords,
        Err(rejection) => {
            let message = rejection.message();
            if rejection == LocationFilterRejection::IpSourceBlocked {
                // 反 IP 漂移拦截属设计内预期，不按 WARN 刷屏。
                axon_logger::debug(&format!("client_location_rejected: {message}"));
            } else {
                axon_logger::warning(&format!("client_location_rejected: {message}"));
            }
            return None;
        }
    };
    match resolve_coords_with_l2(
        runtime_root,
        provider,
        credentials,
        filtered.latitude,
        filtered.longitude,
        allow_remote_http,
    ) {
        Ok((address, _, _)) => Some(address),
        Err(error) => {
            if allow_remote_http {
                axon_logger::warning(&format!("client_location_geocode_failed: {error}"));
            }
            None
        }
    }
}

fn daemon_failure_backoff_ms(error: &NativeLocationError) -> u64 {
    match error {
        NativeLocationError::PermissionDenied
        | NativeLocationError::Unavailable(_)
        | NativeLocationError::Filtered(_) => DAEMON_HARD_FAILURE_BACKOFF_MS,
        NativeLocationError::Timeout => DAEMON_SOFT_FAILURE_BACKOFF_MS,
    }
}

/// 反 IP 漂移拦截在 Clash TUN 下是设计内预期，只记 DEBUG，不按 WARN 刷屏。
fn is_expected_ip_source_filter(error: &NativeLocationError) -> bool {
    matches!(
        error,
        NativeLocationError::Filtered(message)
            if message == &LocationFilterRejection::IpSourceBlocked.message()
    )
}

fn resolve_daemon_for_turn(
    runtime_root: &Path,
    provider: GeocodeProvider,
    credentials: &GeocodeCredentials,
    allow_live_capture: bool,
) -> Option<String> {
    let now = now_unix_ms();
    if let Some(hit) = read_daemon_l1_if_fresh(runtime_root, provider, now) {
        return Some(hit);
    }
    // 切换服务商时，若 24h 内已有有效硬件坐标，直接按新厂商走 L2/逆地理，免去重采硬件定位。
    if let Some(fresh_coords) = read_daemon_l1_coords_if_fresh(runtime_root, now)
        && let Ok((address, _, resolved_at_ms)) = resolve_coords_with_l2(
            runtime_root,
            provider,
            credentials,
            fresh_coords.latitude,
            fresh_coords.longitude,
            allow_live_capture,
        )
    {
        store_daemon_l1(
            runtime_root,
            DaemonLocationCache {
                coords: fresh_coords,
                address: address.clone(),
                provider: provider.as_str().to_owned(),
                captured_at_ms: fresh_coords.captured_at_ms,
                resolved_at_ms,
            },
        );
        return Some(address);
    }
    if !allow_live_capture || is_daemon_in_failure_backoff(runtime_root, now) {
        return None;
    }
    let _capture_guard = try_acquire_daemon_capture()?;

    // 拿到单飞锁后再复查一次 L1 与退避窗，防止等待期间其他线程已完成刷新。
    if let Some(hit) = read_daemon_l1_if_fresh(runtime_root, provider, now) {
        return Some(hit);
    }
    if is_daemon_in_failure_backoff(runtime_root, now) {
        return None;
    }

    match capture_native_location(NATIVE_TIMEOUT_DESKTOP_MS) {
        Ok(coords) => {
            if let Some(addr) = reuse_daemon_l1_by_distance(runtime_root, provider, coords, now) {
                return Some(addr);
            }
            match resolve_coords_with_l2(
                runtime_root,
                provider,
                credentials,
                coords.latitude,
                coords.longitude,
                true,
            ) {
                Ok((address, _, resolved_at_ms)) => {
                    store_daemon_l1(
                        runtime_root,
                        DaemonLocationCache {
                            coords,
                            address: address.clone(),
                            provider: provider.as_str().to_owned(),
                            captured_at_ms: now,
                            resolved_at_ms,
                        },
                    );
                    Some(address)
                }
                Err(error) => {
                    axon_logger::warning(&format!("daemon_location_geocode_failed: {error}"));
                    record_daemon_failure(runtime_root, error, DAEMON_SOFT_FAILURE_BACKOFF_MS, now);
                    None
                }
            }
        }
        Err(error) => {
            let reason = error.to_string();
            if is_expected_ip_source_filter(&error) {
                // Clash TUN 下基于 IP 的定位回落属设计内预期，逐次记 DEBUG；
                // 权限/超时/能力不可用等真实故障仍按 WARN 上报。退避状态照常记录。
                axon_logger::debug(&format!("daemon_location_capture_failed: {reason}"));
            } else {
                axon_logger::warning(&format!("daemon_location_capture_failed: {reason}"));
            }
            record_daemon_failure(runtime_root, reason, daemon_failure_backoff_ms(&error), now);
            None
        }
    }
}

/// 在单轮模型发包前按需解析客户端与网关所在位置。
///
/// 只要 `config.location.enabled == false` 或未配置当前厂商 API 密钥，立即短路返回空，
/// 绝不触发操作系统硬件定位，也不发起任何外部地理请求；`allow_live_capture == false`（如
/// 子代理轮次）时仅复用内存与磁盘 L1/L2 缓存，避免后台多代理惊群。
pub(crate) fn resolve_turn_locations(
    runtime_root: &Path,
    config: &AxonConfig,
    config_path: &Path,
    transport_context: Option<&Value>,
    allow_live_capture: bool,
) -> ResolvedTurnLocations {
    if !config.location.enabled {
        return ResolvedTurnLocations::default();
    }
    let Ok((provider, _, Some(credentials))) =
        resolve_provider_and_key(config, config_path, None, false)
    else {
        return ResolvedTurnLocations::default();
    };

    let client_sample = parse_client_sample(transport_context);
    if let Some(sample) = client_sample.as_ref()
        && sample.is_local_desktop
        && let Ok(filtered_coords) = filter_coordinates(sample.coords)
    {
        let client_location = resolve_client_for_turn(
            runtime_root,
            provider,
            &credentials,
            sample,
            allow_live_capture,
        );
        let now = now_unix_ms();
        let daemon_location =
            if let Some(cached) = read_daemon_l1_if_fresh(runtime_root, provider, now) {
                Some(cached)
            } else if let Some(addr) = client_location.clone() {
                // 同机桌面回环优化：复用本轮刚过过滤的桌面硬件坐标与街道文本，避免同机连续两次 OS 定位。
                store_daemon_l1(
                    runtime_root,
                    DaemonLocationCache {
                        coords: filtered_coords,
                        address: addr.clone(),
                        provider: provider.as_str().to_owned(),
                        captured_at_ms: filtered_coords.captured_at_ms.min(now),
                        resolved_at_ms: now,
                    },
                );
                Some(addr)
            } else {
                None
            };
        return ResolvedTurnLocations {
            client_location,
            daemon_location,
        };
    }

    std::thread::scope(|scope| {
        let client_task = scope.spawn(|| {
            client_sample.as_ref().and_then(|sample| {
                resolve_client_for_turn(
                    runtime_root,
                    provider,
                    &credentials,
                    sample,
                    allow_live_capture,
                )
            })
        });
        let daemon_location =
            resolve_daemon_for_turn(runtime_root, provider, &credentials, allow_live_capture);
        let client_location = client_task.join().ok().flatten();
        ResolvedTurnLocations {
            client_location,
            daemon_location,
        }
    })
}

/// 读取地理位置状态与网关当前位置。
pub(crate) fn location_status(
    runtime_root: &Path,
    config_path: &Path,
) -> Result<DaemonLocationStatusView, String> {
    let loaded = ConfigLoader::load_from_path(config_path)
        .map_err(|error| format!("读取配置失败：{error:?}"))?;
    let (provider, env_name, key) =
        resolve_provider_and_key(&loaded.config, config_path, None, false)?;
    let api_key_configured = key.is_some();
    let (daemon_address, daemon_updated_at_ms, last_daemon_note, l2_cache_entries) =
        snapshot_daemon_status(runtime_root, provider);

    let daemon_status = if !loaded.config.location.enabled {
        "未开启".to_owned()
    } else if !api_key_configured {
        "未配置密钥".to_owned()
    } else if daemon_address.is_some() {
        "已就绪".to_owned()
    } else if let Some(note) = last_daemon_note {
        note
    } else {
        let capability = probe_native_capability_cached(runtime_root, now_unix_ms());
        if capability != NativeCapabilityStatus::Available {
            capability.description().to_owned()
        } else {
            "发消息或刷新时获取".to_owned()
        }
    };

    Ok(DaemonLocationStatusView {
        enabled: loaded.config.location.enabled,
        provider: provider.as_str().to_owned(),
        api_key_env: env_name,
        api_key_configured,
        secret_key_env: loaded
            .config
            .location
            .tencent_secret_key_env
            .trim()
            .to_owned(),
        secret_key_configured: secret_key_configured(&loaded.config, provider),
        daemon_address,
        daemon_updated_at_ms,
        daemon_status,
        l2_cache_entries,
    })
}

/// 立即强制采集并刷新网关所在位置。
pub(crate) fn refresh_daemon_location(
    runtime_root: &Path,
    config_path: &Path,
) -> Result<DaemonLocationStatusView, String> {
    invalidate_daemon_backoff_and_capability();
    let loaded = ConfigLoader::load_from_path(config_path)
        .map_err(|error| format!("读取配置失败：{error:?}"))?;
    let (provider, _, key) = resolve_provider_and_key(&loaded.config, config_path, None, true)?;
    let Some(credentials) = key else {
        return Err("请先配置密钥".to_owned());
    };
    let coords =
        capture_native_location(NATIVE_TIMEOUT_MANUAL_MS).map_err(|error| error.to_string())?;
    let (address, _, resolved_at_ms) = resolve_coords_with_l2(
        runtime_root,
        provider,
        &credentials,
        coords.latitude,
        coords.longitude,
        true,
    )?;
    let now = now_unix_ms();
    store_daemon_l1(
        runtime_root,
        DaemonLocationCache {
            coords,
            address,
            provider: provider.as_str().to_owned(),
            captured_at_ms: now,
            resolved_at_ms,
        },
    );
    location_status(runtime_root, config_path)
}

/// 执行一次固定基准坐标的逆地理编码测试（即使位置总开关关闭也允许用于验密）。
pub(crate) fn run_reverse_geocode_test(
    provider: GeocodeProvider,
    credentials: Option<&GeocodeCredentials>,
) -> LocationTestResponse {
    let Some(credentials) = credentials else {
        return LocationTestResponse {
            ok: false,
            provider: provider.as_str().to_owned(),
            address: None,
            message: "请先配置密钥".to_owned(),
            latency_ms: 0,
        };
    };
    let started = Instant::now();
    match reverse_geocode::reverse_geocode_with_timeout(
        provider,
        credentials,
        TEST_BENCHMARK_LAT,
        TEST_BENCHMARK_LNG,
        Duration::from_millis(REVERSE_GEOCODE_TIMEOUT_MS),
    ) {
        Ok(resolved) => {
            let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            LocationTestResponse {
                ok: true,
                provider: provider.as_str().to_owned(),
                address: Some(resolved.formatted_address),
                message: format!("{} 连接正常", provider.display_name()),
                latency_ms,
            }
        }
        Err(error) => {
            let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            LocationTestResponse {
                ok: false,
                provider: provider.as_str().to_owned(),
                address: None,
                message: error.to_string(),
                latency_ms,
            }
        }
    }
}

/// 验证指定地图服务商与 API 密钥连通性（即使总开关关闭也允许先测通）。
pub(crate) fn test_provider(
    config_path: &Path,
    provider_override: Option<&str>,
) -> Result<LocationTestResponse, String> {
    let loaded = ConfigLoader::load_from_path(config_path)
        .map_err(|error| format!("读取配置失败：{error:?}"))?;
    let (provider, _, key) =
        resolve_provider_and_key(&loaded.config, config_path, provider_override, true)?;
    Ok(run_reverse_geocode_test(provider, key.as_ref()))
}

/// 为客户端显式提交的硬件坐标执行反代理过滤、L2 查询与逆地理编码。
///
/// `background == true`（客户端发消息后的异步 L1 回填）在 `location.enabled == false`
/// 时直接短路，保证关闭开关后不发起任何外部请求；手动刷新则允许在关闭态提前验证。
pub(crate) fn resolve_client_coords(
    runtime_root: &Path,
    config_path: &Path,
    latitude: f64,
    longitude: f64,
    accuracy_meters: Option<f64>,
    source: &str,
    background: bool,
) -> Result<LocationResolveResponse, String> {
    let loaded = ConfigLoader::load_from_path(config_path)
        .map_err(|error| format!("读取配置失败：{error:?}"))?;
    if background && !loaded.config.location.enabled {
        return Err("位置服务未开启".to_owned());
    }
    let (provider, _, key) = resolve_provider_and_key(&loaded.config, config_path, None, true)?;
    let Some(credentials) = key else {
        return Err("请先配置密钥".to_owned());
    };
    let parsed_source = GeoPositionSource::parse(source);
    let accuracy_meters = effective_accuracy_meters(accuracy_meters, parsed_source)?;
    let coords = GeoCoordinates {
        latitude,
        longitude,
        accuracy_meters,
        source: parsed_source,
        captured_at_ms: now_unix_ms(),
    };
    let filtered = filter_coordinates(coords).map_err(|rejection| rejection.message())?;
    let (address, cached, resolved_at_ms) = resolve_coords_with_l2(
        runtime_root,
        provider,
        &credentials,
        filtered.latitude,
        filtered.longitude,
        true,
    )?;
    Ok(LocationResolveResponse {
        address,
        provider: provider.as_str().to_owned(),
        cached,
        resolved_at_ms,
    })
}

#[cfg(test)]
#[path = "location_service_tests.rs"]
mod tests;
