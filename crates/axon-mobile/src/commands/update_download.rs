//! 移动端 APK 双通道断点下载、SHA-256 完整性校验与通知栏进度推送。
//!
//! 优先直连 GitHub 下载（支持 HTTP Range 断点续传与读空闲超时），若手机侧直连受限
//! 或用户开启「经主机代理下载」，自动切换至已配对 Daemon 网关代理拉取：
//! - 直连 HTTP 网关：`GET /api/v1/update/asset?channel=mobile`（流式 + Range）；
//! - 穿透隧道 `axon-tunnel://`：`GET /api/v1/update/asset/chunk?channel=mobile`（分块）。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axon_client_core::gateway;
use tauri::Manager as _;

use super::update_download_tunnel::{download_via_gateway_tunnel, file_sha256_hex};
use super::update_notify::{
    compute_percent, emit_progress, notify_android_cancel, notify_android_progress,
    notify_android_ready, progress_state_event,
};

/// 仓库地址，取自构建期元数据。
const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");
/// 连接超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// 响应头超时。
const RECV_HEADER_TIMEOUT: Duration = Duration::from_secs(30);
/// 单次读空闲超时：避免弱网大包被总超时误杀，同时在断流时快速切换代理或报错。
const RECV_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// 安装包体积上限（256 MiB）。
pub(super) const MAX_APK_BYTES: u64 = 256 * 1024 * 1024;
/// 读取缓冲大小（64 KiB）。
pub(super) const DOWNLOAD_CHUNK: usize = 64 * 1024;
/// 前端进度事件最小间隔。
pub(super) const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(160);
/// Android 通知栏进度最小间隔（避免触发系统通知限流导致丢包）。
pub(super) const ANDROID_NOTIFY_INTERVAL: Duration = Duration::from_millis(500);

static DOWNLOAD_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

fn active_cancel_slot() -> &'static Mutex<Option<Arc<AtomicBool>>> {
    static SLOT: OnceLock<Mutex<Option<Arc<AtomicBool>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn shared_http_agent() -> ureq::Agent {
    static AGENT: OnceLock<Mutex<Option<(String, ureq::Agent)>>> = OnceLock::new();
    axon_proxy::ureq_support::cached_agent(&AGENT, |proxy| {
        ureq::Agent::config_builder()
            .proxy(proxy)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(RECV_HEADER_TIMEOUT))
            .timeout_per_read(Some(RECV_IDLE_TIMEOUT))
            .https_only(!cfg!(test))
            .http_status_as_error(false)
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .new_agent()
    })
}

/// 取消当前正在进行的移动端下载（保留 `.part` 以便断点续传）。
pub fn cancel_active_download(app: &tauri::AppHandle) {
    if let Some(flag) = active_cancel_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
    {
        flag.store(true, Ordering::Release);
    }
    notify_android_cancel();
    emit_progress(app, progress_state_event("cancelled", "", "", 0, 0, 0));
}

struct DownloadSessionGuard {
    flag: Arc<AtomicBool>,
}

impl DownloadSessionGuard {
    fn acquire() -> Result<Self, String> {
        if DOWNLOAD_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("已有下载任务正在进行，请等待取消或完成".to_owned());
        }
        let flag = Arc::new(AtomicBool::new(false));
        let mut slot = active_cancel_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(Arc::clone(&flag));
        Ok(Self { flag })
    }
}

impl Drop for DownloadSessionGuard {
    fn drop(&mut self) {
        let mut slot = active_cancel_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &self.flag))
        {
            *slot = None;
        }
        DOWNLOAD_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// 优先直连、失败或偏好开启时切换网关代理下载 APK，并返回校验后的本地绝对路径。
pub fn download_apk_smart(
    app: &tauri::AppHandle,
    url: &str,
    version: &str,
    expected_sha256: &str,
    prefer_proxy: bool,
) -> Result<String, String> {
    let session_guard = DownloadSessionGuard::acquire()?;
    let cancel = &session_guard.flag;
    let directory = app
        .path()
        .app_cache_dir()
        .map_err(|error| format!("无法定位应用缓存目录：{error}"))?
        .join("updates");
    fs::create_dir_all(&directory).map_err(|error| format!("创建下载目录失败：{error}"))?;

    let filename = resolve_apk_filename(url, version);
    let target = directory.join(&filename);
    let part = directory.join(format!("{filename}.part"));
    let expected_sha = expected_sha256.trim().to_ascii_lowercase();

    // 若同版本文件已在缓存且校验一致，直接秒级命中返回。
    if target.is_file()
        && !expected_sha.is_empty()
        && file_sha256_hex(&target).is_ok_and(|actual| actual == expected_sha)
    {
        let size = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        let path_str = target.to_string_lossy().to_string();
        let mut ready = progress_state_event("ready", version, "cache", size, size, 0);
        ready.local_path = path_str.clone();
        emit_progress(app, ready);
        notify_android_ready(version);
        return Ok(path_str);
    }

    cleanup_stale_files(&directory, &filename);

    let mut resolved_sha = expected_sha;
    let mut active_source = if prefer_proxy { "proxy" } else { "direct" };
    let download_result = if prefer_proxy {
        download_via_gateway(app, version, &part, cancel, &mut resolved_sha)
    } else {
        match download_direct(app, url, version, &part, cancel) {
            Ok(()) => Ok(()),
            Err(direct_err) => {
                if cancel.load(Ordering::Acquire) {
                    Err(direct_err)
                } else {
                    // 直连切代理时版本或资产可能不同，先清除旧 .part 避免跨文件字节拼接。
                    if part.exists() {
                        let _ = fs::remove_file(&part);
                    }
                    active_source = "proxy";
                    download_via_gateway(app, version, &part, cancel, &mut resolved_sha).map_err(
                        |proxy_err| {
                            format!(
                                "直连下载失败（{direct_err}），经主机代理下载也失败（{proxy_err}）"
                            )
                        },
                    )
                }
            }
        }
    };

    if let Err(error) = download_result {
        notify_android_cancel();
        if cancel.load(Ordering::Acquire) {
            emit_progress(
                app,
                progress_state_event("cancelled", version, active_source, 0, 0, 0),
            );
            return Err("已取消下载".to_owned());
        }
        emit_error(app, version, active_source, &error);
        return Err(error);
    }

    if cancel.load(Ordering::Acquire) {
        notify_android_cancel();
        emit_progress(
            app,
            progress_state_event("cancelled", version, active_source, 0, 0, 0),
        );
        return Err("已取消下载".to_owned());
    }

    let size = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        let _ = fs::remove_file(&part);
        notify_android_cancel();
        let msg = "下载到的安装包为空".to_owned();
        emit_error(app, version, active_source, &msg);
        return Err(msg);
    }

    emit_progress(
        app,
        progress_state_event("verifying", version, active_source, size, size, 0),
    );
    notify_android_progress(version, size, size, true);

    if !resolved_sha.is_empty() {
        let actual = match file_sha256_hex(&part) {
            Ok(hash) => hash,
            Err(error) => {
                notify_android_cancel();
                let msg = format!("校验安装包失败：{error}");
                emit_error(app, version, active_source, &msg);
                return Err(msg);
            }
        };
        if actual != resolved_sha {
            let _ = fs::remove_file(&part);
            notify_android_cancel();
            let msg = "安装包 SHA-256 校验未通过，文件可能已损坏".to_owned();
            emit_error(app, version, active_source, &msg);
            return Err(msg);
        }
    }

    if let Err(error) = fs::rename(&part, &target) {
        notify_android_cancel();
        let msg = format!("提交安装包文件失败：{error}");
        emit_error(app, version, active_source, &msg);
        return Err(msg);
    }
    let path_str = target.to_string_lossy().to_string();
    let mut ready = progress_state_event("ready", version, active_source, size, size, 0);
    ready.local_path = path_str.clone();
    emit_progress(app, ready);
    notify_android_ready(version);
    Ok(path_str)
}

fn emit_error(app: &tauri::AppHandle, version: &str, source: &str, error: &str) {
    let mut event = progress_state_event("error", version, source, 0, 0, 0);
    event.error = error.to_owned();
    emit_progress(app, event);
}

pub(super) fn resolve_apk_filename(url: &str, version: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url)
        && let Some(name) = parsed
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|name| {
                let lower = name.to_ascii_lowercase();
                lower.ends_with(".apk")
                    && !name.starts_with('.')
                    && name
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
            })
    {
        return name.to_owned();
    }
    let clean_ver = version
        .trim()
        .trim_start_matches(['v', 'V'])
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        .collect::<String>();
    if clean_ver.is_empty() {
        "axon-update.apk".to_owned()
    } else {
        format!("axon-{clean_ver}.apk")
    }
}

pub(super) fn clean_version_query(version: &str) -> String {
    version
        .trim()
        .trim_start_matches(['v', 'V'])
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        .collect()
}

fn cleanup_stale_files(directory: &Path, active_name: &str) {
    let active_part = format!("{active_name}.part");
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name != active_name && name != active_part {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn official_repo_slug() -> Option<&'static str> {
    REPOSITORY_URL
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .split_once("github.com/")
        .map(|(_, tail)| tail)
        .filter(|tail| !tail.is_empty())
}

pub(super) fn is_allowed_direct_apk_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if host == "github.com" {
        return official_repo_slug().is_some_and(|slug| {
            parsed
                .path()
                .starts_with(&format!("/{slug}/releases/download/"))
        });
    }
    host.ends_with(".githubusercontent.com")
}

#[derive(Clone, Copy)]
struct HttpDownloadTarget<'a> {
    url: &'a str,
    bearer_token: Option<&'a str>,
    version: &'a str,
    source: &'a str,
    part_path: &'a Path,
}

fn download_direct(
    app: &tauri::AppHandle,
    url: &str,
    version: &str,
    part_path: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if !is_allowed_direct_apk_url(url) {
        return Err("下载地址不在官方 GitHub 资产域内".to_owned());
    }

    stream_http_range(
        app,
        HttpDownloadTarget {
            url,
            bearer_token: None,
            version,
            source: "direct",
            part_path,
        },
        cancel,
        &mut String::new(),
        true,
    )
}

fn download_via_gateway(
    app: &tauri::AppHandle,
    version: &str,
    part_path: &Path,
    cancel: &AtomicBool,
    sha_slot: &mut String,
) -> Result<(), String> {
    let base = gateway::base_url()?;
    if base.starts_with("axon-tunnel://") {
        download_via_gateway_tunnel(app, version, part_path, cancel, sha_slot)
    } else {
        let clean_ver = clean_version_query(version);
        let url = if clean_ver.is_empty() {
            format!("{base}/api/v1/update/asset?channel=mobile")
        } else {
            format!("{base}/api/v1/update/asset?channel=mobile&version={clean_ver}")
        };
        let token = gateway::api_token();
        stream_http_range(
            app,
            HttpDownloadTarget {
                url: &url,
                bearer_token: token.as_deref(),
                version,
                source: "proxy",
                part_path,
            },
            cancel,
            sha_slot,
            true,
        )
    }
}

fn content_range_matches_offset(headers: &ureq::http::HeaderMap, offset: u64) -> bool {
    let Some(raw) = headers.get("content-range").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    raw.trim()
        .to_ascii_lowercase()
        .starts_with(&format!("bytes {offset}-"))
}

fn stream_http_range(
    app: &tauri::AppHandle,
    target: HttpDownloadTarget<'_>,
    cancel: &AtomicBool,
    sha_slot: &mut String,
    allow_range: bool,
) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("已取消下载".to_owned());
    }
    let existing_len = if allow_range && target.part_path.is_file() {
        fs::metadata(target.part_path).map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };

    let mut request = shared_http_agent()
        .get(target.url)
        .header("user-agent", "axon-mobile");
    if let Some(token) = target.bearer_token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    if existing_len > 0 {
        request = request.header("range", format!("bytes={existing_len}-"));
    }

    let mut response = request
        .call()
        .map_err(|error| format!("下载请求失败：{error}"))?;
    if cancel.load(Ordering::Acquire) {
        return Err("已取消下载".to_owned());
    }
    let status = response.status().as_u16();
    if status == 416 && existing_len > 0 {
        let _ = fs::remove_file(target.part_path);
        return stream_http_range(app, target, cancel, sha_slot, false);
    }
    if !(200..300).contains(&status) {
        return Err(format!("下载安装包失败：HTTP {status}"));
    }
    if status == 206
        && existing_len > 0
        && !content_range_matches_offset(response.headers(), existing_len)
    {
        let _ = fs::remove_file(target.part_path);
        return stream_http_range(app, target, cancel, sha_slot, false);
    }

    if sha_slot.is_empty()
        && let Some(header_sha) = response
            .headers()
            .get("x-axon-sha256")
            .and_then(|value| value.to_str().ok())
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| value.len() == 64)
    {
        *sha_slot = header_sha;
    }

    let resume = status == 206 && existing_len > 0;
    let content_length = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let total_bytes = if resume {
        existing_len.saturating_add(content_length)
    } else {
        content_length
    };
    if total_bytes > MAX_APK_BYTES {
        return Err(format!(
            "安装包超过 {} MB 上限",
            MAX_APK_BYTES / 1024 / 1024
        ));
    }

    let mut file = if resume {
        OpenOptions::new()
            .append(true)
            .open(target.part_path)
            .map_err(|error| format!("打开断点文件失败：{error}"))?
    } else {
        File::create(target.part_path).map_err(|error| format!("创建安装包文件失败：{error}"))?
    };

    let mut downloaded = if resume { existing_len } else { 0 };
    let session_start = downloaded;
    let started_at = Instant::now();
    let mut last_emit = Instant::now();
    let mut last_notify_at = Instant::now();
    let mut last_notify_pct: u8 = 255;
    let mut buf = vec![0u8; DOWNLOAD_CHUNK];
    let mut reader = response.body_mut().as_reader();

    emit_progress(
        app,
        progress_state_event(
            "downloading",
            target.version,
            target.source,
            downloaded,
            total_bytes,
            0,
        ),
    );
    notify_android_progress(target.version, downloaded, total_bytes, total_bytes == 0);

    loop {
        if cancel.load(Ordering::Acquire) {
            let _ = file.flush();
            return Err("已取消下载".to_owned());
        }
        let read = reader
            .read(&mut buf)
            .map_err(|error| format!("读取安装包失败：{error}"))?;
        if cancel.load(Ordering::Acquire) {
            let _ = file.flush();
            return Err("已取消下载".to_owned());
        }
        if read == 0 {
            break;
        }
        downloaded = downloaded.saturating_add(read as u64);
        if downloaded > MAX_APK_BYTES {
            drop(file);
            let _ = fs::remove_file(target.part_path);
            return Err(format!(
                "安装包超过 {} MB 上限",
                MAX_APK_BYTES / 1024 / 1024
            ));
        }
        file.write_all(&buf[..read])
            .map_err(|error| format!("写入安装包失败：{error}"))?;

        if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
            let elapsed = started_at.elapsed().as_secs_f64().max(0.05);
            let speed = ((downloaded.saturating_sub(session_start)) as f64 / elapsed) as u64;
            emit_progress(
                app,
                progress_state_event(
                    "downloading",
                    target.version,
                    target.source,
                    downloaded,
                    total_bytes,
                    speed,
                ),
            );
            last_emit = Instant::now();
        }
        let pct = compute_percent(downloaded, total_bytes);
        if last_notify_at.elapsed() >= ANDROID_NOTIFY_INTERVAL
            && (pct != last_notify_pct || total_bytes == 0)
        {
            last_notify_pct = pct;
            last_notify_at = Instant::now();
            notify_android_progress(target.version, downloaded, total_bytes, total_bytes == 0);
        }
    }

    file.flush()
        .map_err(|error| format!("写入安装包失败：{error}"))?;

    let session_read = downloaded.saturating_sub(session_start);
    if content_length > 0 && session_read < content_length {
        return Err(format!(
            "下载连接提前断开（已收 {session_read}/{content_length} 字节）"
        ));
    }

    let elapsed = started_at.elapsed().as_secs_f64().max(0.05);
    let speed = (session_read as f64 / elapsed) as u64;
    emit_progress(
        app,
        progress_state_event(
            "downloading",
            target.version,
            target.source,
            downloaded,
            total_bytes.max(downloaded),
            speed,
        ),
    );
    Ok(())
}
