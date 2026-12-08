//! GitHub Release 平台资产筛选、SHA256SUMS 解析与受管安装树判定。

use std::io::Read as _;
use std::path::Path;

/// 小型校验文件体积上限（256 KiB）。
const CHECKSUM_MAX_BYTES: u64 = 256 * 1024;
/// 更新说明展示字符上限。
const RELEASE_NOTES_LIMIT: usize = 4000;

/// 单个待下载的发布资产。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAssetPlan {
    /// 资产文件名。
    pub name: String,
    /// GitHub 公开浏览器下载地址。
    pub browser_download_url: String,
    /// GitHub API 资产下载地址（私有仓库带令牌时优先使用）。
    pub api_url: String,
    /// 资产声明字节大小。
    pub size: u64,
    /// 期望 SHA-256（64 位小写十六进制；缺失时为空）。
    pub sha256: String,
}

/// 一次 Release 解析出的当前平台更新方案。
#[derive(Debug, Clone)]
pub struct ReleasePlan {
    /// 当前运行版本。
    pub current: String,
    /// 远端 tag（如 `v0.0.9`）。
    pub latest: String,
    /// 去掉 `v` 前缀的规范版本号。
    pub version: String,
    /// 是否存在更高版本。
    pub update_available: bool,
    /// 发布页地址。
    pub release_url: String,
    /// 浏览器兜底下载地址。
    pub browser_download_url: String,
    /// 发布时间。
    pub published_at: String,
    /// 更新说明。
    pub release_notes: String,
    /// 本平台后端（`axon` + `axon-launcher` + skills）压缩包。
    pub backend_asset: Option<ReleaseAssetPlan>,
    /// 本平台桌面端（`axon-desktop`）压缩包。
    pub desktop_asset: Option<ReleaseAssetPlan>,
    /// 当前进程是否运行在受管安装版本树内。
    pub managed_install: bool,
}

/// 返回当前进程的 Rust target triple。
#[must_use]
pub fn current_target_triple() -> String {
    let arch = std::env::consts::ARCH;
    if cfg!(windows) {
        format!("{arch}-pc-windows-msvc")
    } else if cfg!(target_os = "macos") {
        format!("{arch}-apple-darwin")
    } else if cfg!(target_os = "linux") {
        format!("{arch}-unknown-linux-gnu")
    } else {
        format!("{arch}-unknown-{}", std::env::consts::OS)
    }
}

/// 当前桌面进程是否运行在受管 `$HOME/.axon/bin/versions/<ver>/` 安装树中，
/// 且稳定 launcher 可用。
#[must_use]
pub fn is_managed_install() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let install_root = crate::connection::relaunch::install_root();
    is_managed_install_exe(&exe, &install_root)
        && crate::connection::relaunch::resolve_launcher().is_ok()
}

/// 在指定路径下判断可执行文件是否归属受管版本树。
#[must_use]
pub(crate) fn is_managed_install_exe(exe: &Path, install_root: &Path) -> bool {
    let resolved_exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let resolved_root =
        std::fs::canonicalize(install_root).unwrap_or_else(|_| install_root.to_path_buf());
    let expected_versions = resolved_root.join("versions");
    let Some(version_dir) = resolved_exe.parent() else {
        return false;
    };
    let Some(versions_dir) = version_dir.parent() else {
        return false;
    };
    versions_dir == expected_versions && install_root.join("current.json").is_file()
}

/// 从 GitHub Release JSON 中解析当前平台的更新方案。
pub(crate) fn parse_release_plan(
    payload: &serde_json::Value,
    current: &str,
    releases_fallback_url: &str,
    token: Option<&str>,
    target: &str,
) -> ReleasePlan {
    let latest = payload
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let version = latest.trim().trim_start_matches('v').to_owned();
    let release_url = payload
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(releases_fallback_url)
        .to_owned();
    let published_at = payload
        .get("published_at")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let release_notes = truncate_notes(
        payload
            .get("body")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
    );
    let assets = payload
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut backend_asset = select_archive_asset(assets, "axon-", Some("axon-desktop-"), target);
    let mut desktop_asset = select_archive_asset(assets, "axon-desktop-", None, target);

    let update_available = !latest.is_empty() && crate::release_channel::is_newer(&latest, current);
    if update_available && (backend_asset.is_some() || desktop_asset.is_some()) {
        let sums = fetch_checksums_text(assets, token);
        if let Some(asset) = backend_asset.as_mut() {
            asset.sha256 = resolve_sha256(&asset.name, sums.as_deref(), assets, token);
        }
        if let Some(asset) = desktop_asset.as_mut() {
            asset.sha256 = resolve_sha256(&asset.name, sums.as_deref(), assets, token);
        }
    }

    let browser_download_url = select_browser_fallback_url(
        assets,
        target,
        desktop_asset.as_ref(),
        backend_asset.as_ref(),
    );

    ReleasePlan {
        current: current.to_owned(),
        latest,
        version,
        update_available,
        release_url,
        browser_download_url,
        published_at,
        release_notes,
        backend_asset,
        desktop_asset,
        managed_install: is_managed_install(),
    }
}

fn select_archive_asset(
    assets: &[serde_json::Value],
    required_prefix: &str,
    excluded_prefix: Option<&str>,
    target: &str,
) -> Option<ReleaseAssetPlan> {
    let ext = if target.contains("windows") {
        ".zip"
    } else {
        ".tar.gz"
    };
    assets.iter().find_map(|asset| {
        let name = asset.get("name").and_then(serde_json::Value::as_str)?;
        let lowered = name.to_ascii_lowercase();
        if !lowered.starts_with(required_prefix)
            || excluded_prefix.is_some_and(|prefix| lowered.starts_with(prefix))
            || !lowered.contains(&target.to_ascii_lowercase())
            || !lowered.ends_with(ext)
        {
            return None;
        }
        Some(ReleaseAssetPlan {
            name: name.to_owned(),
            browser_download_url: asset
                .get("browser_download_url")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            api_url: asset
                .get("url")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            size: asset
                .get("size")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
            sha256: String::new(),
        })
    })
}

fn select_browser_fallback_url(
    assets: &[serde_json::Value],
    target: &str,
    desktop: Option<&ReleaseAssetPlan>,
    backend: Option<&ReleaseAssetPlan>,
) -> String {
    if target.contains("windows")
        && let Some(msi) = assets.iter().find_map(|asset| {
            let name = asset.get("name").and_then(serde_json::Value::as_str)?;
            let url = asset
                .get("browser_download_url")
                .and_then(serde_json::Value::as_str)?;
            (name.to_ascii_lowercase().ends_with(".msi")
                && name
                    .to_ascii_lowercase()
                    .contains(&target.to_ascii_lowercase()))
            .then(|| url.to_owned())
        })
    {
        return msi;
    }
    if let Some(url) = desktop
        .map(|item| item.browser_download_url.as_str())
        .filter(|url| !url.is_empty())
    {
        return url.to_owned();
    }
    if let Some(url) = backend
        .map(|item| item.browser_download_url.as_str())
        .filter(|url| !url.is_empty())
    {
        return url.to_owned();
    }
    String::new()
}

fn fetch_checksums_text(assets: &[serde_json::Value], token: Option<&str>) -> Option<String> {
    let asset = assets
        .iter()
        .find(|item| item.get("name").and_then(serde_json::Value::as_str) == Some("SHA256SUMS"))?;
    fetch_small_asset_text(asset, token)
}

fn resolve_sha256(
    asset_name: &str,
    sums_text: Option<&str>,
    assets: &[serde_json::Value],
    token: Option<&str>,
) -> String {
    if let Some(text) = sums_text
        && let Some(hash) = parse_sha256_for_name(text, asset_name)
    {
        return hash;
    }
    let single_name = format!("{asset_name}.sha256");
    if let Some(asset) = assets.iter().find(|item| {
        item.get("name").and_then(serde_json::Value::as_str) == Some(single_name.as_str())
    }) && let Some(text) = fetch_small_asset_text(asset, token)
        && let Some(hash) = parse_single_sha256(&text)
    {
        return hash;
    }
    String::new()
}

fn fetch_small_asset_text(asset: &serde_json::Value, token: Option<&str>) -> Option<String> {
    let url = if token.is_some() {
        asset
            .get("url")
            .and_then(serde_json::Value::as_str)
            .or_else(|| {
                asset
                    .get("browser_download_url")
                    .and_then(serde_json::Value::as_str)
            })
    } else {
        asset
            .get("browser_download_url")
            .and_then(serde_json::Value::as_str)
    }?;
    if !crate::release_channel::is_trusted_github_url(url) {
        return None;
    }
    let mut request = crate::release_channel::github_api_agent()
        .get(url)
        .header("user-agent", "axon-desktop");
    if let Some(secret) = token
        && crate::release_channel::is_github_auth_host(url)
    {
        request = request
            .header("accept", "application/octet-stream")
            .header("authorization", format!("Bearer {secret}"));
    }
    let mut response = request.call().ok()?;
    if !(200..300).contains(&response.status().as_u16()) {
        return None;
    }
    let mut buf = Vec::new();
    let mut limited = response.body_mut().as_reader().take(CHECKSUM_MAX_BYTES);
    limited.read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

/// 从 `SHA256SUMS` 文本提取指定文件名的 64 位小写十六进制哈希。
#[must_use]
pub(crate) fn parse_sha256_for_name(text: &str, target_name: &str) -> Option<String> {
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
        if base == target_name && is_sha256_hex(hash) {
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

fn truncate_notes(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= RELEASE_NOTES_LIMIT {
        return trimmed.to_owned();
    }
    let kept: String = trimmed.chars().take(RELEASE_NOTES_LIMIT).collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::{
        is_managed_install_exe, parse_release_plan, parse_sha256_for_name, select_archive_asset,
    };

    #[test]
    fn matches_backend_and_desktop_assets_by_target_triple() {
        let assets = vec![
            serde_json::json!({
                "name": "axon-0.0.9-x86_64-pc-windows-msvc.zip",
                "browser_download_url": "https://example.invalid/axon-win.zip",
                "size": 1000
            }),
            serde_json::json!({
                "name": "axon-desktop-0.0.9-x86_64-pc-windows-msvc.zip",
                "browser_download_url": "https://example.invalid/axon-desktop-win.zip",
                "size": 2000
            }),
            serde_json::json!({
                "name": "axon-0.0.9-aarch64-apple-darwin.tar.gz",
                "browser_download_url": "https://example.invalid/axon-mac.tar.gz",
                "size": 1100
            }),
            serde_json::json!({
                "name": "axon-desktop-0.0.9-aarch64-apple-darwin.tar.gz",
                "browser_download_url": "https://example.invalid/axon-desktop-mac.tar.gz",
                "size": 2100
            }),
        ];

        let win_backend = select_archive_asset(
            &assets,
            "axon-",
            Some("axon-desktop-"),
            "x86_64-pc-windows-msvc",
        )
        .expect("Windows 后端包应匹配");
        assert_eq!(win_backend.name, "axon-0.0.9-x86_64-pc-windows-msvc.zip");

        let win_desktop =
            select_archive_asset(&assets, "axon-desktop-", None, "x86_64-pc-windows-msvc")
                .expect("Windows 桌面包应匹配");
        assert_eq!(
            win_desktop.name,
            "axon-desktop-0.0.9-x86_64-pc-windows-msvc.zip"
        );

        let mac_desktop =
            select_archive_asset(&assets, "axon-desktop-", None, "aarch64-apple-darwin")
                .expect("macOS 桌面包应匹配");
        assert_eq!(
            mac_desktop.name,
            "axon-desktop-0.0.9-aarch64-apple-darwin.tar.gz"
        );
    }

    #[test]
    fn parse_release_plan_prefers_platform_installer_for_browser_fallback() {
        let payload = serde_json::json!({
            "tag_name": "v0.0.9",
            "html_url": "https://github.com/axoncraft/axon/releases/tag/v0.0.9",
            "published_at": "2026-12-08T00:00:00Z",
            "body": "修复多项问题",
            "assets": [
                {
                    "name": "axon-0.0.9-aarch64.apk",
                    "browser_download_url": "https://example.invalid/axon.apk",
                    "size": 500
                },
                {
                    "name": "axon-0.0.9-x86_64-pc-windows-msvc.msi",
                    "browser_download_url": "https://example.invalid/axon.msi",
                    "size": 3000
                },
                {
                    "name": "axon-0.0.9-x86_64-pc-windows-msvc.zip",
                    "browser_download_url": "https://example.invalid/axon.zip",
                    "size": 1000
                },
                {
                    "name": "axon-desktop-0.0.9-x86_64-pc-windows-msvc.zip",
                    "browser_download_url": "https://example.invalid/axon-desktop.zip",
                    "size": 2000
                }
            ]
        });

        let plan = parse_release_plan(
            &payload,
            "0.0.8",
            "https://github.com/axoncraft/axon/releases",
            None,
            "x86_64-pc-windows-msvc",
        );
        assert!(plan.update_available);
        assert_eq!(plan.version, "0.0.9");
        assert_eq!(
            plan.browser_download_url,
            "https://example.invalid/axon.msi"
        );
        assert_eq!(plan.release_notes, "修复多项问题");
        assert!(plan.backend_asset.is_some());
        assert!(plan.desktop_asset.is_some());
    }

    #[test]
    fn detects_managed_install_tree_layout() {
        let root = axon_test_support::test_temp_dir();
        let install_root = root.path().join("bin");
        let version_dir = install_root.join("versions").join("0.0.8");
        std::fs::create_dir_all(&version_dir).expect("创建版本目录");
        std::fs::write(
            install_root.join("current.json"),
            r#"{"versionId":"0.0.8"}"#,
        )
        .expect("写入 current.json");
        let exe = version_dir.join("axon-desktop.exe");
        std::fs::write(&exe, b"bin").expect("创建可执行占位");

        assert!(is_managed_install_exe(&exe, &install_root));
        let unmanaged = root
            .path()
            .join("target")
            .join("release")
            .join("axon-desktop.exe");
        std::fs::create_dir_all(unmanaged.parent().expect("父目录")).expect("创建目录");
        std::fs::write(&unmanaged, b"bin").expect("创建非受管文件");
        assert!(!is_managed_install_exe(&unmanaged, &install_root));
    }

    #[test]
    fn parses_sha256sums_entries() {
        let content =
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  ./axon-0.0.9.zip\n";
        assert_eq!(
            parse_sha256_for_name(content, "axon-0.0.9.zip").as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
    }
}
