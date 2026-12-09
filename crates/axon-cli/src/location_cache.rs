//! 地理位置服务缓存层：L2 空间网格磁盘缓存、Daemon L1、失败退避、单飞锁与无锁落盘。

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use axon_config::atomic_write::replace_file_atomically;
use axon_geolocation::{
    DAEMON_L1_TTL_MS, DISTANCE_THRESHOLD_METERS, GRID_CACHE_MAX_ENTRIES, GRID_CACHE_TTL_MS,
    GeoCoordinates, GeocodeProvider,
    coords::{grid_key, haversine_distance_meters},
    native::{NativeCapabilityStatus, probe_native_capability},
    now_unix_ms,
};
use serde::{Deserialize, Serialize};

const LOCATION_CACHE_FILE: &str = "location-cache.json";

/// 硬失败（权限拒绝、系统定位不可用、反漂移拦截）退避窗口：30 分钟。
pub(crate) const DAEMON_HARD_FAILURE_BACKOFF_MS: u64 = 30 * 60 * 1_000;
/// 软失败（定位超时、逆地理编码网络错误）退避窗口：5 分钟。
pub(crate) const DAEMON_SOFT_FAILURE_BACKOFF_MS: u64 = 5 * 60 * 1_000;
/// 原生定位权限/服务可用性探测缓存有效期：5 分钟。
const CAPABILITY_PROBE_TTL_MS: u64 = 5 * 60 * 1_000;

static LOCATION_RUNTIME: OnceLock<Mutex<LocationRuntimeState>> = OnceLock::new();
static PERSIST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static ENV_FINGERPRINT: OnceLock<Mutex<EnvFingerprintCache>> = OnceLock::new();
static LAST_PERSISTED_REVISION: AtomicU64 = AtomicU64::new(0);
static DAEMON_CAPTURE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static L2_IN_FLIGHT: OnceLock<(Mutex<HashSet<String>>, Condvar)> = OnceLock::new();

type EnvStatFingerprint = Option<(Option<std::time::SystemTime>, u64)>;

#[derive(Default)]
struct EnvFingerprintCache {
    recorded: Option<(PathBuf, EnvStatFingerprint)>,
}

fn env_fingerprint_lock() -> &'static Mutex<EnvFingerprintCache> {
    ENV_FINGERPRINT.get_or_init(|| Mutex::new(EnvFingerprintCache::default()))
}

fn read_env_stat_fingerprint(env_path: &Path) -> EnvStatFingerprint {
    fs::metadata(env_path)
        .ok()
        .map(|meta| (meta.modified().ok(), meta.len()))
}

/// 按 `.env` 文件路径、修改时间与字节长度判断是否需要重新解析磁盘凭据文件。
pub(crate) fn should_reload_env_file(env_path: &Path, force: bool) -> bool {
    if force {
        return true;
    }
    let current = read_env_stat_fingerprint(env_path);
    let guard = env_fingerprint_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match guard.recorded.as_ref() {
        Some((recorded_path, recorded_fp)) => recorded_path != env_path || *recorded_fp != current,
        None => true,
    }
}

/// 记录本次已读取并同步到进程内凭据仓的 `.env` 文件指纹。
pub(crate) fn record_env_file_loaded(env_path: &Path) {
    let fp = read_env_stat_fingerprint(env_path);
    let mut guard = env_fingerprint_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.recorded = Some((env_path.to_path_buf(), fp));
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct L2CacheEntry {
    pub(crate) address: String,
    pub(crate) provider: String,
    pub(crate) resolved_at_ms: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct DaemonLocationCache {
    pub(crate) coords: GeoCoordinates,
    pub(crate) address: String,
    pub(crate) provider: String,
    pub(crate) captured_at_ms: u64,
    pub(crate) resolved_at_ms: u64,
}

#[derive(Default)]
struct LocationRuntimeState {
    loaded_root: Option<PathBuf>,
    l2_entries: HashMap<String, L2CacheEntry>,
    l2_revision: u64,
    daemon_l1: Option<DaemonLocationCache>,
    last_daemon_note: Option<String>,
    daemon_failure_until_ms: Option<u64>,
    capability_cache: Option<(NativeCapabilityStatus, u64)>,
}

/// 防止并发请求同时触发 Daemon 原生定位与逆地理编码的单飞守卫。
pub(crate) struct DaemonCaptureGuard;

impl Drop for DaemonCaptureGuard {
    fn drop(&mut self) {
        DAEMON_CAPTURE_IN_FLIGHT.store(false, Ordering::Release);
    }
}

pub(crate) fn try_acquire_daemon_capture() -> Option<DaemonCaptureGuard> {
    if DAEMON_CAPTURE_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        Some(DaemonCaptureGuard)
    } else {
        None
    }
}

/// 按 L2 网格键去重外部逆地理请求的持有者守卫，释放时立即唤醒所有等待者。
pub(crate) struct L2InFlightGuard {
    key: String,
}

impl Drop for L2InFlightGuard {
    fn drop(&mut self) {
        let (mutex, cvar) = l2_in_flight();
        let mut set = mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set.remove(&self.key);
        cvar.notify_all();
    }
}

/// 同网格并发去重结果：`Leader` 发起外部请求，`Waited` 等待 Leader 完成后直接复查缓存。
pub(crate) enum L2FlightAcquire {
    Leader(#[allow(dead_code)] L2InFlightGuard),
    Waited,
}

fn l2_in_flight() -> &'static (Mutex<HashSet<String>>, Condvar) {
    L2_IN_FLIGHT.get_or_init(|| (Mutex::new(HashSet::new()), Condvar::new()))
}

pub(crate) fn acquire_or_wait_l2_flight(key: &str, max_wait: Duration) -> L2FlightAcquire {
    let (mutex, cvar) = l2_in_flight();
    let mut set = mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !set.contains(key) {
        set.insert(key.to_owned());
        return L2FlightAcquire::Leader(L2InFlightGuard {
            key: key.to_owned(),
        });
    }
    let deadline = Instant::now() + max_wait;
    loop {
        if !set.contains(key) {
            return L2FlightAcquire::Waited;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return L2FlightAcquire::Waited;
        }
        let (next_set, wait_res) = cvar
            .wait_timeout(set, remaining)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set = next_set;
        if wait_res.timed_out() && set.contains(key) {
            return L2FlightAcquire::Waited;
        }
    }
}

fn runtime_state() -> &'static Mutex<LocationRuntimeState> {
    LOCATION_RUNTIME.get_or_init(|| Mutex::new(LocationRuntimeState::default()))
}

fn persist_mutex() -> &'static Mutex<()> {
    PERSIST_LOCK.get_or_init(|| Mutex::new(()))
}

fn lock_state(runtime_root: &Path) -> std::sync::MutexGuard<'_, LocationRuntimeState> {
    let mut guard = runtime_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.loaded_root.as_deref() != Some(runtime_root) {
        guard.loaded_root = Some(runtime_root.to_path_buf());
        guard.l2_entries = load_l2_cache(runtime_root);
        guard.l2_revision = 0;
        LAST_PERSISTED_REVISION.store(0, Ordering::Release);
        guard.daemon_l1 = None;
        guard.last_daemon_note = None;
        guard.daemon_failure_until_ms = None;
        guard.capability_cache = None;
    }
    guard
}

fn cache_file_path(runtime_root: &Path) -> PathBuf {
    runtime_root.join(LOCATION_CACHE_FILE)
}

fn load_l2_cache(runtime_root: &Path) -> HashMap<String, L2CacheEntry> {
    let path = cache_file_path(runtime_root);
    let Ok(raw) = fs::read_to_string(&path) else {
        return HashMap::new();
    };
    let Ok(mut entries) = serde_json::from_str::<HashMap<String, L2CacheEntry>>(&raw) else {
        return HashMap::new();
    };
    let now = now_unix_ms();
    entries.retain(|_, entry| now.saturating_sub(entry.resolved_at_ms) <= GRID_CACHE_TTL_MS);
    entries
}

fn write_l2_snapshot(runtime_root: &Path, entries: &HashMap<String, L2CacheEntry>) -> bool {
    let Ok(serialized) = serde_json::to_vec(entries) else {
        return false;
    };
    if let Err(error) = fs::create_dir_all(runtime_root) {
        axon_logger::warning(&format!("location_cache_dir_failed: {error}"));
        return false;
    }
    if let Err(error) = replace_file_atomically(&cache_file_path(runtime_root), &serialized) {
        axon_logger::warning(&format!("location_cache_write_failed: {error:?}"));
        return false;
    }
    true
}

/// 将 L2 空间网格快照按单调递增版本号原子落盘，防止并发线程旧快照覆盖新快照。
pub(crate) fn persist_l2_cache_with_revision(
    runtime_root: &Path,
    entries: &HashMap<String, L2CacheEntry>,
    revision: u64,
) -> bool {
    let _persist_guard = persist_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if revision <= LAST_PERSISTED_REVISION.load(Ordering::Acquire) {
        return false;
    }
    if write_l2_snapshot(runtime_root, entries) {
        LAST_PERSISTED_REVISION.store(revision, Ordering::Release);
        true
    } else {
        false
    }
}

/// 后台异步落盘 L2 空间网格快照，避免文件 fsync 阻塞当前回合关键路径。
pub(crate) fn persist_l2_cache_async(
    runtime_root: PathBuf,
    entries: HashMap<String, L2CacheEntry>,
    revision: u64,
) {
    std::thread::spawn(move || {
        let _ = persist_l2_cache_with_revision(&runtime_root, &entries, revision);
    });
}

/// 直接写入 L2 空间网格快照（供测试预置缓存调用）。
#[cfg(test)]
pub(crate) fn persist_l2_cache(runtime_root: &Path, entries: &HashMap<String, L2CacheEntry>) {
    let _persist_guard = persist_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = write_l2_snapshot(runtime_root, entries);
}

#[cfg(test)]
pub(crate) fn next_l2_revision(runtime_root: &Path) -> u64 {
    let mut guard = lock_state(runtime_root);
    guard.l2_revision = guard.l2_revision.saturating_add(1);
    guard.l2_revision
}

pub(crate) fn make_l2_key(provider: GeocodeProvider, lat: f64, lng: f64) -> String {
    let (lat_cell, lng_cell) = grid_key(lat, lng);
    format!("{}:{lat_cell}:{lng_cell}", provider.as_str())
}

pub(crate) fn lookup_l2(
    runtime_root: &Path,
    provider: GeocodeProvider,
    lat: f64,
    lng: f64,
) -> Option<L2CacheEntry> {
    let now = now_unix_ms();
    let key = make_l2_key(provider, lat, lng);
    let (evicted_snapshot, revision) = {
        let mut guard = lock_state(runtime_root);
        let entry = guard.l2_entries.get(&key).cloned()?;
        if now.saturating_sub(entry.resolved_at_ms) <= GRID_CACHE_TTL_MS {
            return Some(entry);
        }
        guard.l2_entries.remove(&key);
        guard.l2_revision = guard.l2_revision.saturating_add(1);
        (guard.l2_entries.clone(), guard.l2_revision)
    };
    // 锁释放后交由后台线程按递增版本号原子落盘，避免阻塞当前读取路径。
    persist_l2_cache_async(runtime_root.to_path_buf(), evicted_snapshot, revision);
    None
}

pub(crate) fn insert_l2(
    runtime_root: &Path,
    provider: GeocodeProvider,
    lat: f64,
    lng: f64,
    address: &str,
    resolved_at_ms: u64,
) {
    let key = make_l2_key(provider, lat, lng);
    let (snapshot, revision) = {
        let mut guard = lock_state(runtime_root);
        let now = now_unix_ms();
        guard
            .l2_entries
            .retain(|_, entry| now.saturating_sub(entry.resolved_at_ms) <= GRID_CACHE_TTL_MS);
        if !guard.l2_entries.contains_key(&key)
            && guard.l2_entries.len() >= GRID_CACHE_MAX_ENTRIES
            && let Some(oldest_key) = guard
                .l2_entries
                .iter()
                .min_by_key(|(_, entry)| entry.resolved_at_ms)
                .map(|(entry_key, _)| entry_key.clone())
        {
            guard.l2_entries.remove(&oldest_key);
        }
        guard.l2_entries.insert(
            key,
            L2CacheEntry {
                address: address.to_owned(),
                provider: provider.as_str().to_owned(),
                resolved_at_ms,
            },
        );
        guard.l2_revision = guard.l2_revision.saturating_add(1);
        (guard.l2_entries.clone(), guard.l2_revision)
    };
    persist_l2_cache_async(runtime_root.to_path_buf(), snapshot, revision);
}

pub(crate) fn read_daemon_l1_if_fresh(
    runtime_root: &Path,
    provider: GeocodeProvider,
    now_ms: u64,
) -> Option<String> {
    let guard = lock_state(runtime_root);
    let cached = guard.daemon_l1.as_ref()?;
    if cached.provider == provider.as_str()
        && now_ms.saturating_sub(cached.captured_at_ms) <= DAEMON_L1_TTL_MS
    {
        Some(cached.address.clone())
    } else {
        None
    }
}

/// 读取仍处于 24 小时 TTL 内的网关坐标，供切换地图服务商时直接复用、免去重采硬件定位。
pub(crate) fn read_daemon_l1_coords_if_fresh(
    runtime_root: &Path,
    now_ms: u64,
) -> Option<GeoCoordinates> {
    let guard = lock_state(runtime_root);
    let cached = guard.daemon_l1.as_ref()?;
    (now_ms.saturating_sub(cached.captured_at_ms) <= DAEMON_L1_TTL_MS).then_some(cached.coords)
}

pub(crate) fn is_daemon_in_failure_backoff(runtime_root: &Path, now_ms: u64) -> bool {
    let guard = lock_state(runtime_root);
    guard
        .daemon_failure_until_ms
        .is_some_and(|until_ms| now_ms < until_ms)
}

pub(crate) fn record_daemon_failure(
    runtime_root: &Path,
    note: String,
    backoff_ms: u64,
    now_ms: u64,
) {
    let mut guard = lock_state(runtime_root);
    guard.last_daemon_note = Some(note);
    guard.daemon_failure_until_ms = Some(now_ms.saturating_add(backoff_ms));
}

pub(crate) fn reuse_daemon_l1_by_distance(
    runtime_root: &Path,
    provider: GeocodeProvider,
    coords: GeoCoordinates,
    now_ms: u64,
) -> Option<String> {
    let mut guard = lock_state(runtime_root);
    let address = guard.daemon_l1.as_mut().and_then(|prev| {
        if prev.provider == provider.as_str()
            && haversine_distance_meters(
                prev.coords.latitude,
                prev.coords.longitude,
                coords.latitude,
                coords.longitude,
            ) <= DISTANCE_THRESHOLD_METERS
        {
            prev.captured_at_ms = now_ms;
            Some(prev.address.clone())
        } else {
            None
        }
    });
    if address.is_some() {
        guard.last_daemon_note = None;
        guard.daemon_failure_until_ms = None;
    }
    address
}

pub(crate) fn store_daemon_l1(runtime_root: &Path, cache: DaemonLocationCache) {
    let mut guard = lock_state(runtime_root);
    guard.daemon_l1 = Some(cache);
    guard.last_daemon_note = None;
    guard.daemon_failure_until_ms = None;
}

pub(crate) fn probe_native_capability_cached(
    runtime_root: &Path,
    now_ms: u64,
) -> NativeCapabilityStatus {
    {
        let guard = lock_state(runtime_root);
        if let Some((ref status, cached_at)) = guard.capability_cache
            && now_ms.saturating_sub(cached_at) <= CAPABILITY_PROBE_TTL_MS
        {
            return status.clone();
        }
    }
    let probed = probe_native_capability();
    let mut guard = lock_state(runtime_root);
    guard.capability_cache = Some((probed.clone(), now_unix_ms()));
    probed
}

pub(crate) fn snapshot_daemon_status(
    runtime_root: &Path,
    provider: GeocodeProvider,
) -> (Option<String>, Option<u64>, Option<String>, usize) {
    let guard = lock_state(runtime_root);
    let (daemon_address, daemon_updated_at_ms) = guard
        .daemon_l1
        .as_ref()
        .filter(|item| item.provider == provider.as_str())
        .map_or((None, None), |item| {
            (Some(item.address.clone()), Some(item.resolved_at_ms))
        });
    (
        daemon_address,
        daemon_updated_at_ms,
        guard.last_daemon_note.clone(),
        guard.l2_entries.len(),
    )
}

/// 清除网关失败退避与系统能力探测缓存（配置/密钥变更或手动刷新前调用）。
pub(crate) fn invalidate_daemon_backoff_and_capability() {
    let mut guard = runtime_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.daemon_failure_until_ms = None;
    guard.last_daemon_note = None;
    guard.capability_cache = None;
    drop(guard);
    let mut env_guard = env_fingerprint_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    env_guard.recorded = None;
}

#[cfg(test)]
pub(crate) fn has_cached_capability_probe(runtime_root: &Path) -> bool {
    let guard = lock_state(runtime_root);
    guard.capability_cache.is_some()
}
