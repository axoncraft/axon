//! 代理更新资产的进程内元数据缓存、异步单飞拉取与落盘校验。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::sync::{Semaphore, watch};

use super::update_check::{
    Channel, ResolvedChannelAsset, access_token, github_download_agent, is_github_auth_host,
    is_trusted_github_url, resolve_channel_asset,
};

/// 代理下载资产体积上限（512 MiB）。
const MAX_PROXY_ASSET_BYTES: u64 = 512 * 1024 * 1024;
/// 服务端流式下载与哈希块大小（64 KiB）。
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;
/// 同时允许的后台 GitHub 拉取任务上限，避免并发下载打满带宽与阻塞池。
const MAX_CONCURRENT_FETCHES: usize = 2;
/// 缓存保留的最近版本目录数。
const MAX_CACHED_VERSIONS: usize = 2;

static PART_NONCE: AtomicU64 = AtomicU64::new(1);

/// 本地已校验的缓存资产。
#[derive(Debug, Clone)]
pub(super) struct CachedAsset {
    pub version: String,
    pub filename: String,
    pub path: PathBuf,
    pub total_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiskCacheMeta {
    channel: String,
    version: String,
    filename: String,
    stored_name: String,
    total_bytes: u64,
    sha256: String,
}

#[derive(Debug, Clone)]
struct MemoryCacheEntry {
    channel: Channel,
    asset: CachedAsset,
    modified: Option<SystemTime>,
}

#[derive(Clone)]
enum FetchState {
    Running,
    Ready(CachedAsset),
    Failed(u16, String),
}

struct PartFileGuard {
    path: PathBuf,
    active: bool,
}

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn cache_index() -> &'static Mutex<HashMap<(String, String), MemoryCacheEntry>> {
    static INDEX: OnceLock<Mutex<HashMap<(String, String), MemoryCacheEntry>>> = OnceLock::new();
    INDEX.get_or_init(|| Mutex::new(HashMap::new()))
}

type InflightFetchMap = Mutex<HashMap<(String, String), watch::Receiver<FetchState>>>;

fn in_flight_fetches() -> &'static InflightFetchMap {
    static MAP: OnceLock<InflightFetchMap> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn download_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_FETCHES)))
}

fn channel_label(channel: Channel) -> &'static str {
    match channel {
        Channel::Desktop => "desktop",
        Channel::Mobile => "mobile",
        Channel::Cli => "cli",
    }
}

/// 异步准备已校验的本地缓存资产；按 `(version, filename)` 走单飞去重，绝不占住 `BlockingClass::Read` 池。
pub(super) async fn prepare_cached_asset_async(
    channel: Channel,
    requested_version: Option<&str>,
) -> Result<CachedAsset, (u16, String)> {
    let pinned_version = match requested_version {
        Some(raw) if !raw.trim().is_empty() => {
            let trimmed = raw.trim().trim_start_matches(['v', 'V']);
            let safe = safe_segment(trimmed)
                .ok_or_else(|| (400, "请求的版本号包含非法字符".to_owned()))?;
            Some(safe.to_owned())
        }
        _ => None,
    };

    if let Some(version) = pinned_version.as_deref()
        && let Some(hit) = lookup_by_pinned_version(channel, version)
    {
        return Ok(hit);
    }

    let resolved = tokio::task::spawn_blocking(move || resolve_channel_asset(channel))
        .await
        .map_err(|error| (500, format!("解析发布信息任务异常：{error}")))??;

    let version = safe_segment(&resolved.version)
        .ok_or_else(|| (502, "远端版本号包含非法字符".to_owned()))?
        .to_owned();
    let filename = safe_segment(&resolved.asset_name)
        .ok_or_else(|| (502, "远端资产文件名包含非法字符".to_owned()))?
        .to_owned();

    if let Some(expected_ver) = pinned_version.as_deref()
        && expected_ver != version
    {
        return Err((
            409,
            format!("请求版本 {expected_ver} 与最新发布 {version} 不一致，请重新检测更新"),
        ));
    }

    if let Some(hit) = lookup_ready_cache(
        channel,
        &version,
        &filename,
        resolved.asset_size,
        &resolved.sha256,
    ) {
        return Ok(hit);
    }

    let key = (version.clone(), filename.clone());
    let mut rx = {
        let mut map = in_flight_fetches()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = map.get(&key) {
            existing.clone()
        } else {
            let (tx, rx) = watch::channel(FetchState::Running);
            map.insert(key.clone(), rx.clone());
            let task_key = key.clone();
            let task_resolved = resolved.clone();
            tokio::spawn(async move {
                let permit = download_semaphore().clone().acquire_owned().await;
                let outcome = match permit {
                    Ok(_permit) => tokio::task::spawn_blocking(move || {
                        fetch_and_commit_asset(channel, &task_resolved, &version, &filename)
                    })
                    .await
                    .unwrap_or_else(|error| Err((500, format!("下载任务崩溃：{error}")))),
                    Err(_) => Err((503, "下载调度器已关闭".to_owned())),
                };
                let state = match outcome {
                    Ok(asset) => FetchState::Ready(asset),
                    Err((status, msg)) => FetchState::Failed(status, msg),
                };
                let _ = tx.send(state);
                let mut guard = in_flight_fetches()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.remove(&task_key);
            });
            rx
        }
    };

    loop {
        let current = rx.borrow_and_update().clone();
        match current {
            FetchState::Ready(asset) => return Ok(asset),
            FetchState::Failed(status, msg) => return Err((status, msg)),
            FetchState::Running => {
                if rx.changed().await.is_err() {
                    return Err((500, "下载任务意外中止".to_owned()));
                }
            }
        }
    }
}

fn lookup_by_pinned_version(channel: Channel, version: &str) -> Option<CachedAsset> {
    {
        let guard = cache_index()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for ((ver, _), entry) in guard.iter() {
            if ver == version
                && entry.channel == channel
                && is_file_unchanged(&entry.asset.path, entry.asset.total_bytes, entry.modified)
            {
                return Some(entry.asset.clone());
            }
        }
    }
    let dir = cache_root_dir().join(version);
    let entries = fs::read_dir(&dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.ends_with(".meta.json") {
            continue;
        }
        let Ok(bytes) = fs::read(entry.path()) else {
            continue;
        };
        let Ok(meta) = serde_json::from_slice::<DiskCacheMeta>(&bytes) else {
            continue;
        };
        if meta.channel != channel_label(channel) || meta.version != version {
            continue;
        }
        let Some(stored) = safe_segment(&meta.stored_name) else {
            continue;
        };
        let path = dir.join(stored);
        if is_file_unchanged(&path, meta.total_bytes, None) {
            let asset = CachedAsset {
                version: meta.version.clone(),
                filename: meta.filename.clone(),
                path: path.clone(),
                total_bytes: meta.total_bytes,
                sha256: meta.sha256.clone(),
            };
            remember_cache_entry(channel, &asset);
            return Some(asset);
        }
    }
    None
}

fn lookup_ready_cache(
    channel: Channel,
    version: &str,
    filename: &str,
    expected_size: u64,
    expected_sha: &str,
) -> Option<CachedAsset> {
    let key = (version.to_owned(), filename.to_owned());
    {
        let guard = cache_index()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.get(&key)
            && entry.channel == channel
            && (expected_size == 0 || entry.asset.total_bytes == expected_size)
            && (expected_sha.is_empty() || entry.asset.sha256 == expected_sha)
            && is_file_unchanged(&entry.asset.path, entry.asset.total_bytes, entry.modified)
        {
            return Some(entry.asset.clone());
        }
    }

    let cache_dir = cache_root_dir().join(version);
    let meta_path = cache_dir.join(format!("{filename}.meta.json"));
    if let Ok(bytes) = fs::read(&meta_path)
        && let Ok(meta) = serde_json::from_slice::<DiskCacheMeta>(&bytes)
        && meta.version == version
        && meta.filename == filename
        && (expected_size == 0 || meta.total_bytes == expected_size)
        && (expected_sha.is_empty() || meta.sha256 == expected_sha)
        && let Some(stored) = safe_segment(&meta.stored_name)
    {
        let path = cache_dir.join(stored);
        if is_file_unchanged(&path, meta.total_bytes, None) {
            let asset = CachedAsset {
                version: meta.version,
                filename: meta.filename,
                path,
                total_bytes: meta.total_bytes,
                sha256: meta.sha256,
            };
            remember_cache_entry(channel, &asset);
            return Some(asset);
        }
    }
    None
}

fn verify_legacy_cached_file(
    channel: Channel,
    version: &str,
    filename: &str,
    expected_size: u64,
    expected_sha: &str,
) -> Option<CachedAsset> {
    let cache_dir = cache_root_dir().join(version);
    let legacy_target = cache_dir.join(filename);
    if !legacy_target.is_file() {
        return None;
    }
    let len = fs::metadata(&legacy_target).map(|m| m.len()).unwrap_or(0);
    if len == 0 || (expected_size > 0 && len != expected_size) {
        return None;
    }
    let actual_sha = file_sha256_hex(&legacy_target).ok()?;
    if !expected_sha.is_empty() && actual_sha != expected_sha {
        return None;
    }
    let sha = if expected_sha.is_empty() {
        actual_sha
    } else {
        expected_sha.to_owned()
    };
    let asset = CachedAsset {
        version: version.to_owned(),
        filename: filename.to_owned(),
        path: legacy_target,
        total_bytes: len,
        sha256: sha,
    };
    let _ = write_disk_meta(&cache_dir, channel, &asset, filename);
    remember_cache_entry(channel, &asset);
    Some(asset)
}

fn fetch_and_commit_asset(
    channel: Channel,
    resolved: &ResolvedChannelAsset,
    version: &str,
    filename: &str,
) -> Result<CachedAsset, (u16, String)> {
    if let Some(hit) = lookup_ready_cache(
        channel,
        version,
        filename,
        resolved.asset_size,
        &resolved.sha256,
    )
    .or_else(|| {
        verify_legacy_cached_file(
            channel,
            version,
            filename,
            resolved.asset_size,
            &resolved.sha256,
        )
    }) {
        return Ok(hit);
    }

    let cache_dir = cache_root_dir().join(version);
    fs::create_dir_all(&cache_dir)
        .map_err(|error| (500, format!("创建更新缓存目录失败：{error}")))?;
    let nonce = PART_NONCE.fetch_add(1, Ordering::Relaxed);
    let part_path = cache_dir.join(format!("{filename}.part.{}.{nonce}", std::process::id()));
    let mut part_guard = PartFileGuard::new(part_path.clone());

    let token = access_token();
    let url = if token.is_some() && !resolved.api_url.is_empty() {
        resolved.api_url.as_str()
    } else {
        resolved.download_url.as_str()
    };
    if !is_trusted_github_url(url) {
        return Err((502, "远端安装包地址不在受信任的 GitHub 域内".to_owned()));
    }

    let mut request = github_download_agent()
        .get(url)
        .header("user-agent", "axon-daemon");
    if let Some(secret) = token.as_deref()
        && is_github_auth_host(url)
    {
        request = request
            .header("accept", "application/octet-stream")
            .header("authorization", format!("Bearer {secret}"));
    }
    let mut response = request
        .call()
        .map_err(|error| (502, format!("服务端拉取安装包失败：{error}")))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err((502, format!("GitHub 返回异常状态：{status}")));
    }

    let mut file = File::create(&part_path)
        .map_err(|error| (500, format!("创建更新缓存临时文件失败：{error}")))?;
    let mut reader = response.body_mut().as_reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
    let mut written: u64 = 0;

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|error| (502, format!("读取远端安装包失败：{error}")))?;
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > MAX_PROXY_ASSET_BYTES {
            return Err((502, "远端安装包超出体积上限".to_owned()));
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .map_err(|error| (500, format!("写入更新缓存失败：{error}")))?;
    }
    file.flush()
        .map_err(|error| (500, format!("刷新更新缓存失败：{error}")))?;
    file.sync_all()
        .map_err(|error| (500, format!("同步更新缓存到磁盘失败：{error}")))?;
    drop(file);

    if written == 0 {
        return Err((502, "远端安装包为空".to_owned()));
    }
    if resolved.asset_size > 0 && written != resolved.asset_size {
        return Err((
            502,
            format!(
                "远端安装包下载不完整（预期 {} 字节，实收 {} 字节）",
                resolved.asset_size, written
            ),
        ));
    }
    let actual_sha = hex::encode(hasher.finalize());
    if !resolved.sha256.is_empty() && actual_sha != resolved.sha256 {
        return Err((502, "安装包 SHA-256 校验失败，已拒绝缓存".to_owned()));
    }
    let final_sha = if resolved.sha256.is_empty() {
        actual_sha
    } else {
        resolved.sha256.clone()
    };

    let primary_target = cache_dir.join(filename);
    let (final_path, stored_name) = match commit_part_file(&part_path, &primary_target, &final_sha)
    {
        Ok(result) => result,
        Err(error) => return Err((500, format!("提交更新缓存文件失败：{error}"))),
    };
    part_guard.disarm();

    let asset = CachedAsset {
        version: version.to_owned(),
        filename: filename.to_owned(),
        path: final_path,
        total_bytes: written,
        sha256: final_sha,
    };
    let _ = write_disk_meta(&cache_dir, channel, &asset, &stored_name);
    remember_cache_entry(channel, &asset);
    evict_old_version_dirs(&cache_root_dir(), version);
    Ok(asset)
}

fn commit_part_file(
    part_path: &Path,
    primary_target: &Path,
    sha256: &str,
) -> std::io::Result<(PathBuf, String)> {
    let file_name = primary_target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("asset.bin");
    if primary_target.exists() {
        let _ = fs::remove_file(primary_target);
    }
    match fs::rename(part_path, primary_target) {
        Ok(()) => Ok((primary_target.to_path_buf(), file_name.to_owned())),
        Err(err) => {
            // Windows 上若旧目标文件正被流式读取占用，回退到带哈希前缀的不可变文件名。
            let prefix: String = sha256.chars().take(12).collect();
            let alt_name = format!("{prefix}-{file_name}");
            let alt_path = primary_target
                .parent()
                .map(|dir| dir.join(&alt_name))
                .ok_or(err)?;
            fs::rename(part_path, &alt_path)?;
            Ok((alt_path, alt_name))
        }
    }
}

fn write_disk_meta(
    cache_dir: &Path,
    channel: Channel,
    asset: &CachedAsset,
    stored_name: &str,
) -> std::io::Result<()> {
    let meta = DiskCacheMeta {
        channel: channel_label(channel).to_owned(),
        version: asset.version.clone(),
        filename: asset.filename.clone(),
        stored_name: stored_name.to_owned(),
        total_bytes: asset.total_bytes,
        sha256: asset.sha256.clone(),
    };
    let bytes = serde_json::to_vec(&meta).map_err(std::io::Error::other)?;
    let nonce = PART_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp = cache_dir.join(format!(
        "{}.meta.json.tmp.{}.{nonce}",
        asset.filename,
        std::process::id()
    ));
    let target = cache_dir.join(format!("{}.meta.json", asset.filename));
    fs::write(&tmp, bytes)?;
    if let Err(error) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}

fn remember_cache_entry(channel: Channel, asset: &CachedAsset) {
    let modified = fs::metadata(&asset.path)
        .ok()
        .and_then(|m| m.modified().ok());
    let mut guard = cache_index()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.insert(
        (asset.version.clone(), asset.filename.clone()),
        MemoryCacheEntry {
            channel,
            asset: asset.clone(),
            modified,
        },
    );
}

fn is_file_unchanged(path: &Path, expected_len: u64, expected_mtime: Option<SystemTime>) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() != expected_len {
        return false;
    }
    if let Some(prev_mtime) = expected_mtime
        && meta.modified().ok() != Some(prev_mtime)
    {
        return false;
    }
    true
}

fn evict_old_version_dirs(root: &Path, active_version: &str) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut others: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            if entry.file_name().to_string_lossy() == active_version {
                return None;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    others.sort_by_key(|a| std::cmp::Reverse(a.0));
    let keep_other = MAX_CACHED_VERSIONS.saturating_sub(1);
    for (_, old_dir) in others.into_iter().skip(keep_other) {
        let _ = fs::remove_dir_all(old_dir);
    }
}

fn cache_root_dir() -> PathBuf {
    let base = std::env::var_os(axon_config::AXON_RUNTIME_ROOT_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            axon_config::user_home_dir()
                .ok()
                .map(|home| home.join(".axon"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("axon-update-cache"));
    base.join("cache").join("update-assets")
}

fn file_sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// 校验路径段：只允许 ASCII 字母数字与 `.` / `_` / `-`，拒绝 `.`、`..` 与首尾 `.`。
pub(super) fn safe_segment(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || !trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return None;
    }
    Some(trimmed)
}
