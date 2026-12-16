//! 桌面端更新包流式下载器（支持 Range 断点续传、读空闲超时、取消与强 SHA-256 校验）。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};

use crate::release_assets::ReleaseAssetPlan;
use crate::release_channel::{is_github_auth_host, is_trusted_github_url};

/// 连接建立超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// 响应头超时。
const RECV_HEADER_TIMEOUT: Duration = Duration::from_secs(30);
/// 单次读空闲超时：避免弱网大包被总超时误杀，同时在断流时快速失败。
const RECV_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
/// 流式读取块大小（64 KiB）。
const CHUNK_BYTES: usize = 64 * 1024;
/// 单个发布包大小上限（1 GiB）。
const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;

/// 下载阶段错误。
#[derive(Debug)]
pub enum DownloadError {
    /// 用户主动取消（保留 `.part` 便于下次续传）。
    Cancelled,
    /// 网络、状态码、磁盘或校验失败。
    Failed {
        /// 面向用户的中文原因。
        reason: String,
        /// 面向用户的下一步动作提示。
        hint: String,
        /// 供排障折叠展示的技术详情。
        technical: String,
    },
}

fn github_download_agent() -> ureq::Agent {
    static AGENT: OnceLock<Mutex<Option<(String, ureq::Agent)>>> = OnceLock::new();
    axon_proxy::ureq_support::cached_agent(&AGENT, |proxy| {
        axon_rustls_provider::ensure_rustls_crypto_provider();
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

/// 校验字符串是否为合法 64 位十六进制 SHA-256 摘要。
pub(crate) fn is_valid_sha256_hex(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 验证并下载单个资产到 `target_dir/<asset.name>`。
///
/// 强制要求具备合法 64 位 SHA-256（Fail-Closed）；
/// 若目标文件已存在且通过 SHA-256 校验，则直接复用本地缓存，不重复联网。
pub fn download_asset_resumable(
    asset: &ReleaseAssetPlan,
    target_dir: &Path,
    token: Option<&str>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64, u64),
) -> Result<PathBuf, DownloadError> {
    if !is_valid_sha256_hex(&asset.sha256) {
        return Err(DownloadError::Failed {
            reason: "本次发布缺少有效的 SHA-256 完整性校验信息".to_owned(),
            hint: "为保障安全已拒绝自动更新，请前往官方发布页手动核对下载".to_owned(),
            technical: format!("missing or invalid sha256 for {}", asset.name),
        });
    }
    let expected_sha = asset.sha256.trim().to_ascii_lowercase();
    let safe_name = sanitize_filename(&asset.name).ok_or_else(|| DownloadError::Failed {
        reason: "安装包文件名不合法".to_owned(),
        hint: "请前往发布页手动下载".to_owned(),
        technical: format!("unsafe asset name: {}", asset.name),
    })?;
    fs::create_dir_all(target_dir).map_err(|error| DownloadError::Failed {
        reason: "无法创建更新下载目录".to_owned(),
        hint: "检查磁盘空间与目录写入权限后重试".to_owned(),
        technical: format!("create_dir_all {}: {error}", target_dir.display()),
    })?;

    let final_path = target_dir.join(safe_name);
    if final_path.is_file() {
        let len = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
        if len > 0
            && (asset.size == 0 || len == asset.size)
            && verify_existing(&final_path, &expected_sha)
        {
            on_progress(len, asset.size.max(len), 0);
            return Ok(final_path);
        }
        let _ = fs::remove_file(&final_path);
    }

    let url = select_download_url(asset, token)?;
    let part_path = target_dir.join(format!("{safe_name}.part"));
    match download_into_part(
        url,
        token,
        &part_path,
        asset.size,
        cancel,
        on_progress,
        true,
    ) {
        Ok(total_bytes) => {
            if total_bytes == 0 {
                let _ = fs::remove_file(&part_path);
                return Err(DownloadError::Failed {
                    reason: "下载到的安装包为空".to_owned(),
                    hint: "请稍后重试或前往发布页下载".to_owned(),
                    technical: format!("zero-byte download from {url}"),
                });
            }
            let actual = file_sha256_hex(&part_path).map_err(|error| DownloadError::Failed {
                reason: "无法读取安装包进行完整性校验".to_owned(),
                hint: "请重试下载".to_owned(),
                technical: format!("sha256 read {}: {error}", part_path.display()),
            })?;
            if actual != expected_sha {
                let _ = fs::remove_file(&part_path);
                return Err(DownloadError::Failed {
                    reason: "安装包完整性校验未通过".to_owned(),
                    hint: "文件可能在传输中损坏，请重新下载".to_owned(),
                    technical: format!(
                        "sha256 mismatch for {safe_name}: expected {expected_sha}, actual {actual}"
                    ),
                });
            }
            if final_path.exists() {
                let _ = fs::remove_file(&final_path);
            }
            fs::rename(&part_path, &final_path).map_err(|error| DownloadError::Failed {
                reason: "无法提交已下载的安装包".to_owned(),
                hint: "确认没有其他程序占用下载目录后重试".to_owned(),
                technical: format!(
                    "rename {} -> {}: {error}",
                    part_path.display(),
                    final_path.display()
                ),
            })?;
            Ok(final_path)
        }
        Err(error) => Err(error),
    }
}

/// 清理已安装完成后的全部临时下载目录。
pub fn cleanup_all_downloads(downloads_root: &Path) {
    if downloads_root.exists() {
        let _ = fs::remove_dir_all(downloads_root);
    }
}

fn select_download_url<'a>(
    asset: &'a ReleaseAssetPlan,
    token: Option<&str>,
) -> Result<&'a str, DownloadError> {
    let candidate = if token.is_some() && !asset.api_url.is_empty() {
        asset.api_url.as_str()
    } else {
        asset.browser_download_url.as_str()
    };
    validate_download_url(candidate)?;
    Ok(candidate)
}

fn validate_download_url(raw: &str) -> Result<(), DownloadError> {
    if !is_trusted_github_url(raw) {
        return Err(DownloadError::Failed {
            reason: "更新包下载地址不受信任或非 HTTPS".to_owned(),
            hint: "请前往官方发布页手动下载".to_owned(),
            technical: format!("disallowed download url: {raw}"),
        });
    }
    Ok(())
}

fn content_range_matches_offset(headers: &ureq::http::HeaderMap, expected_offset: u64) -> bool {
    let Some(raw) = headers.get("content-range").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let normalized = raw.trim().to_ascii_lowercase();
    normalized.starts_with(&format!("bytes {expected_offset}-"))
}

fn download_into_part(
    url: &str,
    token: Option<&str>,
    part_path: &Path,
    expected_size: u64,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64, u64),
    allow_range: bool,
) -> Result<u64, DownloadError> {
    if cancel.load(Ordering::Acquire) {
        return Err(DownloadError::Cancelled);
    }
    let existing_len = if allow_range && part_path.is_file() {
        fs::metadata(part_path).map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };
    if expected_size > 0 && existing_len == expected_size {
        on_progress(existing_len, expected_size, 0);
        return Ok(existing_len);
    }
    if expected_size > 0 && existing_len > expected_size {
        let _ = fs::remove_file(part_path);
        return download_into_part(
            url,
            token,
            part_path,
            expected_size,
            cancel,
            on_progress,
            false,
        );
    }

    let mut request = github_download_agent()
        .get(url)
        .header("user-agent", "axon-desktop");
    if let Some(secret) = token
        && is_github_auth_host(url)
    {
        request = request
            .header("accept", "application/octet-stream")
            .header("authorization", format!("Bearer {secret}"));
    }
    if existing_len > 0 {
        request = request.header("range", format!("bytes={existing_len}-"));
    }

    let mut response = request
        .call()
        .map_err(|error| map_ureq_error(url, &error))?;
    let status = response.status().as_u16();

    if status == 416 && existing_len > 0 {
        let _ = fs::remove_file(part_path);
        return download_into_part(
            url,
            token,
            part_path,
            expected_size,
            cancel,
            on_progress,
            false,
        );
    }
    if !(200..300).contains(&status) {
        return Err(DownloadError::Failed {
            reason: format!("下载服务返回异常状态（HTTP {status}）"),
            hint: "检查网络或 GitHub 访问令牌后重试".to_owned(),
            technical: format!("HTTP {status} from {url}"),
        });
    }

    if status == 206
        && existing_len > 0
        && !content_range_matches_offset(response.headers(), existing_len)
    {
        let _ = fs::remove_file(part_path);
        return download_into_part(
            url,
            token,
            part_path,
            expected_size,
            cancel,
            on_progress,
            false,
        );
    }

    let resume = status == 206 && existing_len > 0;
    let content_length = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let total_bytes = if resume {
        existing_len
            .saturating_add(content_length)
            .max(expected_size)
    } else {
        content_length.max(expected_size)
    };

    let mut file = if resume {
        OpenOptions::new()
            .append(true)
            .open(part_path)
            .map_err(|error| io_failed("追加写入临时文件失败", part_path, &error))?
    } else {
        File::create(part_path).map_err(|error| io_failed("创建临时文件失败", part_path, &error))?
    };

    let mut downloaded = if resume { existing_len } else { 0 };
    let started_at = Instant::now();
    let session_start_bytes = downloaded;
    let mut last_report = Instant::now();
    let mut buf = vec![0u8; CHUNK_BYTES];
    let mut reader = response.body_mut().as_reader();

    on_progress(downloaded, total_bytes, 0);

    loop {
        if cancel.load(Ordering::Acquire) {
            let _ = file.flush();
            return Err(DownloadError::Cancelled);
        }
        let read = reader
            .read(&mut buf)
            .map_err(|error| DownloadError::Failed {
                reason: "下载过程中网络连接中断".to_owned(),
                hint: "点击重试即可从断点继续下载".to_owned(),
                technical: format!("stream read from {url}: {error}"),
            })?;
        if read == 0 {
            break;
        }
        downloaded = downloaded.saturating_add(read as u64);
        if downloaded > MAX_ARCHIVE_BYTES {
            drop(file);
            let _ = fs::remove_file(part_path);
            return Err(DownloadError::Failed {
                reason: "安装包体积超出安全上限".to_owned(),
                hint: "请前往官方发布页核对".to_owned(),
                technical: format!("downloaded bytes {downloaded} exceeds {MAX_ARCHIVE_BYTES}"),
            });
        }
        file.write_all(&buf[..read])
            .map_err(|error| io_failed("写入下载数据失败", part_path, &error))?;

        if last_report.elapsed() >= Duration::from_millis(120) {
            let elapsed = started_at.elapsed().as_secs_f64().max(0.05);
            let speed = ((downloaded.saturating_sub(session_start_bytes)) as f64 / elapsed) as u64;
            on_progress(downloaded, total_bytes, speed);
            last_report = Instant::now();
        }
    }

    file.flush()
        .map_err(|error| io_failed("刷新下载文件到磁盘失败", part_path, &error))?;

    let session_read = downloaded.saturating_sub(session_start_bytes);
    if (content_length > 0 && session_read < content_length)
        || (expected_size > 0 && downloaded < expected_size)
    {
        return Err(DownloadError::Failed {
            reason: "下载过程中网络连接中断".to_owned(),
            hint: "点击重试即可从断点继续下载".to_owned(),
            technical: format!(
                "truncated stream from {url}: read {session_read}/{content_length}, total {downloaded}/{expected_size}"
            ),
        });
    }

    let elapsed = started_at.elapsed().as_secs_f64().max(0.05);
    let speed = (session_read as f64 / elapsed) as u64;
    on_progress(downloaded, total_bytes.max(downloaded), speed);
    Ok(downloaded)
}

fn verify_existing(path: &Path, expected_sha256: &str) -> bool {
    if !is_valid_sha256_hex(expected_sha256) {
        return false;
    }
    file_sha256_hex(path).is_ok_and(|actual| actual == expected_sha256.to_ascii_lowercase())
}

/// 计算文件的 SHA-256 小写十六进制摘要。
pub(crate) fn file_sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK_BYTES];
    loop {
        let count = file.read(&mut buf)?;
        if count == 0 {
            break;
        }
        hasher.update(&buf[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn sanitize_filename(name: &str) -> Option<&str> {
    let trimmed = name.trim();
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

fn io_failed(reason: &str, path: &Path, error: &std::io::Error) -> DownloadError {
    DownloadError::Failed {
        reason: reason.to_owned(),
        hint: "检查磁盘空间与目录写入权限后重试".to_owned(),
        technical: format!("{}: {error}", path.display()),
    }
}

fn map_ureq_error(url: &str, error: &ureq::Error) -> DownloadError {
    let reason = match error {
        ureq::Error::Timeout(_) | ureq::Error::BodyStalled => "下载连接超时",
        ureq::Error::HostNotFound => "无法解析下载服务器地址",
        _ => "无法连接下载服务器",
    };
    DownloadError::Failed {
        reason: reason.to_owned(),
        hint: "检查网络连接后重试；已下载分片会保留以支持断点续传".to_owned(),
        technical: format!("{url}: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{DownloadError, download_asset_resumable};
    use crate::release_assets::ReleaseAssetPlan;
    use sha2::{Digest as _, Sha256};
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;

    fn spawn_range_server(payload: &'static [u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定本地端口");
        let addr = listener.local_addr().expect("读取端口");
        std::thread::spawn(move || {
            for stream in listener.incoming().take(3) {
                let Ok(mut stream) = stream else { break };
                let mut req_buf = [0u8; 2048];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let start = req.lines().find_map(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower
                        .strip_prefix("range: bytes=")
                        .and_then(|rest| rest.split('-').next())
                        .and_then(|num| num.trim().parse::<usize>().ok())
                });
                if let Some(offset) = start {
                    if offset >= payload.len() {
                        let _ = stream.write_all(
                            b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\n\r\n",
                        );
                        continue;
                    }
                    let slice = &payload[offset..];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {offset}-{}/{}\r\nConnection: close\r\n\r\n",
                        slice.len(),
                        payload.len() - 1,
                        payload.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(slice);
                } else {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(payload);
                }
            }
        });
        format!("http://{addr}/axon-0.0.9.zip")
    }

    #[test]
    fn resumes_from_part_file_and_verifies_sha256() {
        let payload: &'static [u8] = b"0123456789abcdef-axon-release-payload";
        let url = spawn_range_server(payload);
        let sha = hex::encode(Sha256::digest(payload));
        let dir = axon_test_support::test_temp_dir();
        let part = dir.path().join("axon-0.0.9.zip.part");
        std::fs::write(&part, &payload[..10]).expect("写入半截分片");

        let asset = ReleaseAssetPlan {
            name: "axon-0.0.9.zip".to_owned(),
            browser_download_url: url,
            api_url: String::new(),
            size: payload.len() as u64,
            sha256: sha,
        };
        let cancel = AtomicBool::new(false);
        let mut last_downloaded = 0;
        let result =
            download_asset_resumable(&asset, dir.path(), None, &cancel, &mut |done, _, _| {
                last_downloaded = done;
            })
            .expect("断点续传应成功");

        assert_eq!(std::fs::read(&result).expect("读取结果"), payload);
        assert_eq!(last_downloaded, payload.len() as u64);
        assert!(!part.exists());
    }

    #[test]
    fn rejects_sha256_mismatch_and_cleans_part() {
        let payload: &'static [u8] = b"corrupted-bytes";
        let url = spawn_range_server(payload);
        let dir = axon_test_support::test_temp_dir();
        let asset = ReleaseAssetPlan {
            name: "axon-0.0.9.zip".to_owned(),
            browser_download_url: url,
            api_url: String::new(),
            size: payload.len() as u64,
            sha256: "f".repeat(64),
        };
        let cancel = AtomicBool::new(false);
        let err = download_asset_resumable(&asset, dir.path(), None, &cancel, &mut |_, _, _| {})
            .expect_err("哈希不一致应失败");
        assert!(matches!(err, DownloadError::Failed { .. }));
        assert!(!dir.path().join("axon-0.0.9.zip.part").exists());
    }

    #[test]
    fn rejects_empty_sha256_fail_closed() {
        let dir = axon_test_support::test_temp_dir();
        let asset = ReleaseAssetPlan {
            name: "axon-0.0.9.zip".to_owned(),
            browser_download_url:
                "https://github.com/axoncraft/axon/releases/download/v0.0.9/axon.zip".to_owned(),
            api_url: String::new(),
            size: 10,
            sha256: String::new(),
        };
        let cancel = AtomicBool::new(false);
        let err = download_asset_resumable(&asset, dir.path(), None, &cancel, &mut |_, _, _| {})
            .expect_err("空 sha256 应拒绝下载");
        assert!(matches!(err, DownloadError::Failed { .. }));
    }

    #[test]
    fn keeps_part_on_early_eof_truncation() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定端口");
        let addr = listener.local_addr().expect("端口");
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req = [0u8; 512];
                let _ = stream.read(&mut req);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\nConnection: close\r\n\r\n0123456789",
                );
            }
        });
        let dir = axon_test_support::test_temp_dir();
        let asset = ReleaseAssetPlan {
            name: "axon-0.0.9.zip".to_owned(),
            browser_download_url: format!("http://{addr}/axon-0.0.9.zip"),
            api_url: String::new(),
            size: 20,
            sha256: "a".repeat(64),
        };
        let cancel = AtomicBool::new(false);
        let err = download_asset_resumable(&asset, dir.path(), None, &cancel, &mut |_, _, _| {})
            .expect_err("提前 EOF 应报错");
        assert!(matches!(err, DownloadError::Failed { .. }));
        assert_eq!(
            std::fs::read(dir.path().join("axon-0.0.9.zip.part")).expect("保留断点分片"),
            b"0123456789"
        );
    }
}
