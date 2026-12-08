//! 移动端经加密穿透隧道分块代理下载与安装包 SHA-256 校验实现。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axon_client_core::gateway;
use base64::Engine as _;
use sha2::{Digest as _, Sha256};

use super::update_download::{
    ANDROID_NOTIFY_INTERVAL, DOWNLOAD_CHUNK, MAX_APK_BYTES, PROGRESS_EMIT_INTERVAL,
    clean_version_query,
};
use super::update_notify::{
    compute_percent, emit_progress, notify_android_progress, progress_state_event,
};

/// 穿透隧道单块请求超时。
const TUNNEL_CHUNK_TIMEOUT: Duration = Duration::from_secs(45);
/// 穿透隧道单块大小（512 KiB）。
const TUNNEL_CHUNK_LIMIT: usize = 512 * 1024;

pub(super) fn download_via_gateway_tunnel(
    app: &tauri::AppHandle,
    version: &str,
    part_path: &Path,
    cancel: &AtomicBool,
    sha_slot: &mut String,
) -> Result<(), String> {
    let mut offset = if part_path.is_file() {
        fs::metadata(part_path).map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };
    let mut file = if offset > 0 {
        OpenOptions::new()
            .append(true)
            .open(part_path)
            .map_err(|error| format!("打开断点文件失败：{error}"))?
    } else {
        File::create(part_path).map_err(|error| format!("创建安装包文件失败：{error}"))?
    };

    let clean_ver = clean_version_query(version);
    let mut session_start = offset;
    let mut started_at = Instant::now();
    let mut last_emit = Instant::now();
    let mut last_notify_at = Instant::now();
    let mut last_notify_pct: u8 = 255;

    loop {
        if cancel.load(Ordering::Acquire) {
            let _ = file.flush();
            return Err("已取消下载".to_owned());
        }
        let path = if clean_ver.is_empty() {
            format!("/update/asset/chunk?channel=mobile&offset={offset}&limit={TUNNEL_CHUNK_LIMIT}")
        } else {
            format!(
                "/update/asset/chunk?channel=mobile&version={clean_ver}&offset={offset}&limit={TUNNEL_CHUNK_LIMIT}"
            )
        };
        let (status, body) = gateway::get_raw_with_timeout(&path, TUNNEL_CHUNK_TIMEOUT)?;
        if cancel.load(Ordering::Acquire) {
            let _ = file.flush();
            return Err("已取消下载".to_owned());
        }
        if status == 416 && offset > 0 {
            drop(file);
            let _ = fs::remove_file(part_path);
            file =
                File::create(part_path).map_err(|error| format!("重建安装包文件失败：{error}"))?;
            offset = 0;
            session_start = 0;
            started_at = Instant::now();
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(format!("主机代理分块返回 {status}"));
        }
        let payload: serde_json::Value =
            serde_json::from_str(&body).map_err(|error| format!("代理分块格式无效：{error}"))?;
        let total_bytes = payload
            .get("totalBytes")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if total_bytes > MAX_APK_BYTES {
            drop(file);
            let _ = fs::remove_file(part_path);
            return Err("代理返回安装包超出体积上限".to_owned());
        }
        if sha_slot.is_empty()
            && let Some(chunk_sha) = payload
                .get("sha256")
                .and_then(serde_json::Value::as_str)
                .map(|v| v.trim().to_ascii_lowercase())
                .filter(|v| v.len() == 64)
        {
            *sha_slot = chunk_sha;
        }
        let encoded = payload
            .get("dataBase64")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "代理分块缺少数据字段".to_owned())?;
        let chunk = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|error| format!("代理分块解码失败：{error}"))?;
        if offset.saturating_add(chunk.len() as u64) > MAX_APK_BYTES {
            drop(file);
            let _ = fs::remove_file(part_path);
            return Err("代理返回安装包超出体积上限".to_owned());
        }
        if !chunk.is_empty() {
            file.write_all(&chunk)
                .map_err(|error| format!("写入安装包失败：{error}"))?;
            offset = offset.saturating_add(chunk.len() as u64);
        }

        let eof = payload
            .get("eof")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if !eof && chunk.is_empty() {
            return Err("主机代理分块提前返回空数据".to_owned());
        }
        if eof || last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
            let elapsed = started_at.elapsed().as_secs_f64().max(0.05);
            let speed = ((offset.saturating_sub(session_start)) as f64 / elapsed) as u64;
            emit_progress(
                app,
                progress_state_event("downloading", version, "proxy", offset, total_bytes, speed),
            );
            last_emit = Instant::now();
        }
        let pct = compute_percent(offset, total_bytes);
        if last_notify_at.elapsed() >= ANDROID_NOTIFY_INTERVAL
            && (pct != last_notify_pct || total_bytes == 0)
        {
            last_notify_pct = pct;
            last_notify_at = Instant::now();
            notify_android_progress(version, offset, total_bytes, total_bytes == 0);
        }
        if eof {
            if total_bytes > 0 && offset != total_bytes {
                return Err(format!(
                    "主机代理下载不完整（已收 {offset}/{total_bytes} 字节）"
                ));
            }
            break;
        }
    }

    file.flush()
        .map_err(|error| format!("写入安装包失败：{error}"))?;
    Ok(())
}

pub(super) fn file_sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; DOWNLOAD_CHUNK];
    loop {
        let count = file.read(&mut buf)?;
        if count == 0 {
            break;
        }
        hasher.update(&buf[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::super::update_download::{is_allowed_direct_apk_url, resolve_apk_filename};
    use super::super::update_notify::compute_percent;

    #[test]
    fn resolves_safe_apk_filename_or_falls_back_to_version() {
        assert_eq!(
            resolve_apk_filename(
                "https://github.com/axoncraft/axon/releases/download/v0.0.8/axon-0.0.8-aarch64.apk",
                "0.0.8"
            ),
            "axon-0.0.8-aarch64.apk"
        );
        assert_eq!(
            resolve_apk_filename("not-a-url", "v0.0.9"),
            "axon-0.0.9.apk"
        );
    }

    #[test]
    fn restricts_direct_download_to_official_repo_releases() {
        assert!(is_allowed_direct_apk_url(
            "https://github.com/axoncraft/axon/releases/download/v0.0.9/axon.apk"
        ));
        assert!(is_allowed_direct_apk_url(
            "https://objects.githubusercontent.com/github-production-release-asset/1"
        ));
        assert!(!is_allowed_direct_apk_url(
            "https://github.com/other/repo/releases/download/v1.0.0/evil.apk"
        ));
        assert!(!is_allowed_direct_apk_url(
            "http://github.com/axoncraft/axon/releases/download/v0.0.9/axon.apk"
        ));
    }

    #[test]
    fn bounds_progress_percentage() {
        assert_eq!(compute_percent(0, 0), 0);
        assert_eq!(compute_percent(50, 200), 25);
        assert_eq!(compute_percent(300, 200), 100);
    }
}
