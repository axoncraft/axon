//! `axon upgrade` 更新治理入口。

mod runtime_release_lease;
mod startup_update;
mod upgrade_apply;
mod upgrade_archive;
mod upgrade_report;

use std::{
    fs::{self, File},
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

use axon_crypto::Sha256Hex;
use axon_rustls_provider::ensure_rustls_crypto_provider;
use serde::{Deserialize, Serialize};

use crate::{CliRunResult, OutputFormat, UpgradeCommand};

pub(crate) use runtime_release_lease::acquire_runtime_release_lease;
pub(crate) use startup_update::{StartupUpdateGate, run_startup_update_gate};
use upgrade_apply::apply_upgrade;
pub(crate) use upgrade_apply::cleanup_releases_after_startup;
use upgrade_report::{current_target_triple, perform_rollback, success_result};

const DEFAULT_RELEASE_MANIFEST_URL: &str =
    "https://api.github.com/repos/axoncraft/axon/releases/latest";
const HTTP_TIMEOUT_SECS: u64 = 30;
const DOWNLOAD_CONNECT_TIMEOUT_SECS: u64 = 20;
const DOWNLOAD_HEADER_TIMEOUT_SECS: u64 = 30;
const DOWNLOAD_IDLE_TIMEOUT_SECS: u64 = 45;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const MAX_CLI_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: u64 = 256 * 1024;
const USER_AGENT: &str = "axon-cli-upgrade";

/// 执行 `axon upgrade`。
#[must_use]
pub fn run_upgrade(command: &UpgradeCommand, format: OutputFormat) -> CliRunResult {
    // 处理 rollback
    if command.rollback {
        return match perform_rollback() {
            Ok(report) => success_result(&report, format),
            Err(message) => CliRunResult {
                exit_code: 2,
                stdout: String::new(),
                stderr: format!("{message}\n"),
            },
        };
    }

    match UpgradePlan::from_command(command).and_then(UpgradePlan::execute) {
        Ok(report) => success_result(&report, format),
        Err(message) => CliRunResult {
            exit_code: 2,
            stdout: String::new(),
            stderr: format!("{message}\n"),
        },
    }
}

pub(super) struct UpgradePlan {
    manifest_url: String,
    download: bool,
    apply: bool,
    output_dir: Option<PathBuf>,
    asset: Option<String>,
}

impl UpgradePlan {
    pub(super) fn from_command(command: &UpgradeCommand) -> Result<Self, String> {
        let manifest_url = command
            .manifest_url
            .clone()
            .unwrap_or_else(|| DEFAULT_RELEASE_MANIFEST_URL.to_owned());
        validate_upgrade_url(&manifest_url)?;

        // 检查互斥参数
        let mut flags_count = 0;
        if command.download {
            flags_count += 1;
        }
        if command.apply {
            flags_count += 1;
        }
        if command.rollback {
            flags_count += 1;
        }

        if flags_count > 1 {
            return Err("--download、--apply 和 --rollback 互斥，请只指定其中一个".to_owned());
        }

        Ok(Self {
            manifest_url,
            download: command.download,
            apply: command.apply,
            output_dir: command.output_dir.clone(),
            asset: command.asset.clone(),
        })
    }

    pub(super) fn execute(self) -> Result<UpgradeReport, String> {
        let manifest = fetch_release_manifest(&self.manifest_url)?;
        let latest_version = normalize_version(&manifest.tag_name);
        let current_version = env!("CARGO_PKG_VERSION").to_owned();
        let update_available = is_newer_version(&latest_version, &current_version);

        if self.apply {
            // --apply：下载 → SHA256 校验 → 原子替换 → 回滚保护
            if !update_available {
                return Ok(UpgradeReport {
                    status: "upgrade_already_latest",
                    current_version,
                    latest_version,
                    update_available: false,
                    release_url: manifest.html_url,
                    asset_count: manifest.assets.len(),
                    download: None,
                    apply_result: None,
                    auto_install_allowed: true,
                    self_replace_allowed: false,
                    remote_trigger_allowed: false,
                    raw_manifest_persisted: false,
                });
            }
            let target = current_target_triple();
            let asset_name = match self.asset.as_deref() {
                Some(explicit) => explicit.to_owned(),
                None => select_platform_asset_name(&manifest.assets, &target)?,
            };
            let expected_sha256 = resolve_expected_sha256(&manifest.assets, &asset_name)?;
            let (dl, _temp_dir) = download_to_temp(&manifest.assets, Some(asset_name.as_str()))?;
            let apply_result = apply_upgrade(
                &dl.downloaded_path,
                &expected_sha256,
                &latest_version,
                &target,
            )?;
            return Ok(UpgradeReport {
                status: "upgrade_applied",
                current_version,
                latest_version,
                update_available,
                release_url: manifest.html_url,
                asset_count: manifest.assets.len(),
                download: Some(dl),
                apply_result: Some(apply_result),
                auto_install_allowed: true,
                self_replace_allowed: true,
                remote_trigger_allowed: false,
                raw_manifest_persisted: false,
            });
        }

        let download = if self.download {
            Some(download_asset(
                &manifest.assets,
                self.asset.as_deref(),
                self.output_dir.as_deref(),
            )?)
        } else {
            None
        };

        Ok(UpgradeReport {
            status: if download.is_some() {
                "upgrade_downloaded"
            } else {
                "upgrade_checked"
            },
            current_version,
            latest_version,
            update_available,
            release_url: manifest.html_url,
            asset_count: manifest.assets.len(),
            download,
            apply_result: None,
            auto_install_allowed: false,
            self_replace_allowed: false,
            remote_trigger_allowed: false,
            raw_manifest_persisted: false,
        })
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ReleaseManifest {
    tag_name: String,
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ReleaseAsset {
    pub(super) name: String,
    pub(super) browser_download_url: String,
    pub(super) size: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpgradeReport {
    pub(super) status: &'static str,
    pub(super) current_version: String,
    pub(super) latest_version: String,
    pub(super) update_available: bool,
    pub(super) release_url: Option<String>,
    pub(super) asset_count: usize,
    pub(super) download: Option<UpgradeDownloadReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) apply_result: Option<UpgradeApplyReport>,
    pub(super) auto_install_allowed: bool,
    pub(super) self_replace_allowed: bool,
    pub(super) remote_trigger_allowed: bool,
    pub(super) raw_manifest_persisted: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpgradeDownloadReport {
    pub(super) asset_name: String,
    pub(super) asset_size: Option<u64>,
    pub(super) downloaded_path: String,
    pub(super) downloaded_sha256: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpgradeApplyReport {
    pub(super) backup_path: String,
    pub(super) install_path: String,
    pub(super) rolled_back: bool,
}

fn api_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ensure_rustls_crypto_provider();
        ureq::Agent::config_builder()
            .proxy(axon_proxy::ureq_support::proxy())
            .timeout_global(Some(Duration::from_secs(HTTP_TIMEOUT_SECS)))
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

fn download_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ensure_rustls_crypto_provider();
        ureq::Agent::config_builder()
            .proxy(axon_proxy::ureq_support::proxy())
            .timeout_connect(Some(Duration::from_secs(DOWNLOAD_CONNECT_TIMEOUT_SECS)))
            .timeout_recv_response(Some(Duration::from_secs(DOWNLOAD_HEADER_TIMEOUT_SECS)))
            .timeout_per_read(Some(Duration::from_secs(DOWNLOAD_IDLE_TIMEOUT_SECS)))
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

fn validate_upgrade_url(raw: &str) -> Result<(), String> {
    let parsed =
        url::Url::parse(raw.trim()).map_err(|error| format!("upgrade URL 格式无效: {error}"))?;
    if parsed.scheme() == "https" {
        return Ok(());
    }
    #[cfg(test)]
    if parsed.scheme() == "http" {
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        if matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            return Ok(());
        }
    }
    Err("upgrade URL 只允许 HTTPS 协议".to_owned())
}

pub(super) fn fetch_release_manifest(url: &str) -> Result<ReleaseManifest, String> {
    validate_upgrade_url(url)?;
    let mut response = api_agent()
        .get(url)
        .header("user-agent", USER_AGENT)
        .call()
        .map_err(|error| format!("获取 upgrade manifest 失败: {error}"))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("获取 upgrade manifest 返回异常状态: HTTP {status}"));
    }
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|error| format!("读取 upgrade manifest 失败: {error}"))?;
    serde_json::from_str(&body).map_err(|error| format!("解析 upgrade manifest 失败: {error}"))
}

/// 根据当前平台 target triple 在 release assets 中匹配最合适的 CLI 压缩包名称。
fn select_platform_asset_name(assets: &[ReleaseAsset], target: &str) -> Result<String, String> {
    let target_lower = target.to_ascii_lowercase();
    let expected_exts: &[&str] = if target_lower.contains("windows") {
        &[".zip"]
    } else {
        &[".tar.gz", ".tgz"]
    };
    let is_cli_archive = |name: &str| {
        let lower = name.to_ascii_lowercase();
        !lower.starts_with("axon-desktop-") && expected_exts.iter().any(|ext| lower.ends_with(ext))
    };

    if let Some(asset) = assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().contains(&target_lower) && is_cli_archive(&a.name))
    {
        return Ok(asset.name.clone());
    }
    let candidates: Vec<&ReleaseAsset> =
        assets.iter().filter(|a| is_cli_archive(&a.name)).collect();
    if let [single] = candidates.as_slice() {
        return Ok(single.name.clone());
    }
    if assets.is_empty() {
        Err("当前 release 没有可下载 asset".to_owned())
    } else {
        Err(format!(
            "未能自动匹配平台 {target} 的 CLI 压缩包，请通过 --asset 明确指定"
        ))
    }
}

/// 下载 asset 到受管隔离临时目录（用于 --apply 流程，随 TempDir 退出自动清理）。
fn download_to_temp(
    assets: &[ReleaseAsset],
    selected_name: Option<&str>,
) -> Result<(UpgradeDownloadReport, tempfile::TempDir), String> {
    let asset = select_asset(assets, selected_name)?;
    validate_upgrade_url(&asset.browser_download_url)?;
    let filename = safe_asset_filename(&asset.name)?;
    let temp_dir = tempfile::Builder::new()
        .prefix("axon-upgrade-")
        .tempdir()
        .map_err(|e| format!("创建临时目录失败: {e}"))?;
    let path = temp_dir.path().join(filename);
    let sha256 = stream_download_to_file(&asset.browser_download_url, &path)?;

    Ok((
        UpgradeDownloadReport {
            asset_name: asset.name.clone(),
            asset_size: asset.size,
            downloaded_path: path.to_string_lossy().to_string(),
            downloaded_sha256: sha256,
        },
        temp_dir,
    ))
}

fn download_asset(
    assets: &[ReleaseAsset],
    selected_name: Option<&str>,
    output_dir: Option<&Path>,
) -> Result<UpgradeDownloadReport, String> {
    let asset = select_asset(assets, selected_name)?;
    validate_upgrade_url(&asset.browser_download_url)?;
    let filename = safe_asset_filename(&asset.name)?;
    let dir = output_dir
        .map(Path::to_path_buf)
        .map_or_else(std::env::current_dir, Ok)
        .map_err(|error| format!("解析下载目录失败: {error}"))?;
    fs::create_dir_all(&dir).map_err(|error| format!("创建下载目录失败: {error}"))?;
    let path = dir.join(filename);
    if path.exists() {
        return Err(format!("下载目标已存在: {}", path.display()));
    }

    let part_path = dir.join(format!("{filename}.part.{}", std::process::id()));
    let sha256 = match stream_download_to_file(&asset.browser_download_url, &part_path) {
        Ok(sha) => sha,
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }
    };
    if let Err(err) = fs::rename(&part_path, &path) {
        let _ = fs::remove_file(&part_path);
        return Err(format!("写入下载文件失败: {err}"));
    }

    Ok(UpgradeDownloadReport {
        asset_name: asset.name.clone(),
        asset_size: asset.size,
        downloaded_path: path.to_string_lossy().to_string(),
        downloaded_sha256: sha256,
    })
}

fn resolve_expected_sha256(assets: &[ReleaseAsset], asset_name: &str) -> Result<String, String> {
    if let Some(sums) = assets.iter().find(|asset| asset.name == "SHA256SUMS") {
        let text = fetch_small_checksum_text(&sums.browser_download_url)?;
        if let Some(hash) = parse_sha256_for_name(&text, asset_name) {
            return Ok(hash);
        }
    }
    let single_name = format!("{asset_name}.sha256");
    if let Some(single) = assets.iter().find(|asset| asset.name == single_name) {
        let text = fetch_small_checksum_text(&single.browser_download_url)?;
        if let Some(hash) = parse_single_sha256(&text) {
            return Ok(hash);
        }
    }
    Err(format!(
        "release 缺少 {asset_name} 的有效 SHA-256 校验值，已拒绝自动安装"
    ))
}

/// 校验文件通常只有一两 KB，但 release CDN 会偶发 TLS 握手超时、首字节迟迟不到。
/// 单次请求会把一次网络抖动放大成「升级失败并回滚」，所以这里做有限次短重试；
/// HTTP 4xx 属于确定性错误（URL 失效、鉴权不足），直接返回，重试只会拖长时间。
fn fetch_small_checksum_text(url: &str) -> Result<String, String> {
    const MAX_ATTEMPTS: u32 = 3;
    let mut attempt = 0;
    loop {
        if attempt > 0 {
            // 300ms、600ms 退避：CDN 抖动通常是秒级，退避太久反而拖慢升级。
            std::thread::sleep(Duration::from_millis(300 * u64::from(attempt)));
        }
        match fetch_small_checksum_text_once(url) {
            Ok(text) => return Ok(text),
            Err(error) if error.contains("HTTP 4") => return Err(error),
            Err(error) => {
                attempt += 1;
                if attempt >= MAX_ATTEMPTS {
                    return Err(format!("{error}（已尝试 {MAX_ATTEMPTS} 次）"));
                }
            }
        }
    }
}

fn fetch_small_checksum_text_once(url: &str) -> Result<String, String> {
    validate_upgrade_url(url)?;
    let mut response = api_agent()
        .get(url)
        .header("user-agent", USER_AGENT)
        .call()
        .map_err(|error| format!("下载 SHA-256 校验文件失败: {error}"))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("下载 SHA-256 校验文件返回异常状态: HTTP {status}"));
    }
    let mut buf = Vec::new();
    let mut limited = response
        .body_mut()
        .as_reader()
        .take(MAX_CHECKSUM_BYTES.saturating_add(1));
    limited
        .read_to_end(&mut buf)
        .map_err(|error| format!("读取 SHA-256 校验文件失败: {error}"))?;
    if buf.len() as u64 > MAX_CHECKSUM_BYTES {
        return Err("SHA-256 校验文件超出大小上限".to_owned());
    }
    String::from_utf8(buf).map_err(|error| format!("SHA-256 校验文件不是合法 UTF-8: {error}"))
}

fn parse_sha256_for_name(text: &str, asset_name: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let Some((hash, raw_name)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let cleaned = raw_name
            .trim()
            .trim_start_matches('*')
            .trim_start_matches("./");
        let base = cleaned.rsplit(['/', '\\']).next().unwrap_or(cleaned);
        if base == asset_name && is_sha256_hex(hash) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn parse_single_sha256(text: &str) -> Option<String> {
    let token = text.split_whitespace().next()?.trim();
    is_sha256_hex(token).then(|| token.to_ascii_lowercase())
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn stream_download_to_file(url: &str, target_path: &Path) -> Result<String, String> {
    validate_upgrade_url(url)?;
    let mut response = download_agent()
        .get(url)
        .header("user-agent", USER_AGENT)
        .call()
        .map_err(|error| format!("下载 release asset 失败: {error}"))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("下载 release asset 返回异常状态: HTTP {status}"));
    }
    let content_length = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);
    if content_length > MAX_CLI_ARCHIVE_BYTES {
        return Err("release asset 超过 512 MiB 大小上限".to_owned());
    }

    let mut file =
        File::create(target_path).map_err(|error| format!("创建下载文件失败: {error}"))?;
    let mut reader = response.body_mut().as_reader();
    let mut hasher = Sha256Hex::new();
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut written: u64 = 0;

    loop {
        let count = reader
            .read(&mut buf)
            .map_err(|error| format!("读取 release asset 失败: {error}"))?;
        if count == 0 {
            break;
        }
        written = written.saturating_add(count as u64);
        if written > MAX_CLI_ARCHIVE_BYTES {
            drop(file);
            let _ = fs::remove_file(target_path);
            return Err("release asset 超过 512 MiB 大小上限".to_owned());
        }
        hasher.update(&buf[..count]);
        file.write_all(&buf[..count])
            .map_err(|error| format!("写入下载文件失败: {error}"))?;
    }
    file.flush()
        .map_err(|error| format!("刷新下载文件失败: {error}"))?;
    if written == 0 {
        return Err("下载到的 release asset 为空".to_owned());
    }
    if content_length > 0 && written != content_length {
        return Err(format!(
            "release asset 下载不完整（预期 {content_length} 字节，实收 {written} 字节）"
        ));
    }
    Ok(hasher.finalize_hex())
}

fn select_asset<'a>(
    assets: &'a [ReleaseAsset],
    selected_name: Option<&str>,
) -> Result<&'a ReleaseAsset, String> {
    if let Some(name) = selected_name {
        return assets
            .iter()
            .find(|asset| asset.name == name)
            .ok_or_else(|| format!("未找到指定 release asset: {name}"));
    }
    match assets {
        [asset] => Ok(asset),
        [] => Err("当前 release 没有可下载 asset".to_owned()),
        _ => Err("release 包含多个 asset，请通过 --asset 明确选择".to_owned()),
    }
}

fn safe_asset_filename(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    let is_safe = !trimmed.is_empty()
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.starts_with('.')
        && !trimmed.ends_with('.')
        && trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'));
    if is_safe {
        Ok(trimmed)
    } else {
        Err("release asset 文件名包含不安全字符".to_owned())
    }
}

pub(super) fn normalize_version(version: &str) -> String {
    version.trim().trim_start_matches(['v', 'V']).to_owned()
}

pub(super) fn is_newer_version(latest: &str, current: &str) -> bool {
    let (left, left_pre) = split_semver(latest);
    let (right, right_pre) = split_semver(current);
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    right_pre && !left_pre
}

fn split_semver(version: &str) -> (Vec<u64>, bool) {
    let trimmed = version.trim().trim_start_matches(['v', 'V']);
    let (core, prerelease) = match trimmed.split_once('-') {
        Some((core, _)) => (core, true),
        None => (trimmed, false),
    };
    let parts = core
        .split(['.', '+'])
        .map(|piece| piece.parse::<u64>().unwrap_or(0))
        .collect();
    (parts, prerelease)
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
