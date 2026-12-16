//! 发布渠道升级检测：`GET /api/v1/update/check`。
//!
//! 移动端不直连 GitHub：手机上打不开 `api.github.com` 是常态，改由 daemon 代查最新
//! 发布并按渠道挑资产。桌面端仍走本机 `release_channel`，这里服务的是经网关访问的
//! 客户端，因此资产筛选必须按 `channel` 分流：同一个 Release 里同时挂着 msi、zip、
//! apk 与 tar.gz，只按「第一个安装包」取会给手机返回一个装不上的桌面包。
//!
//! 失败与「有更新」同等对待：网络不可达、限流、缺令牌都翻成中文原因与一句下一步
//! 动作，调用方拿不到裸状态码；也不会因为一次请求失败就回「已是最新」的假结论。

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use axum::extract::{Request, State};
use axum::http::Method;
use axum::response::Response;
use serde::{Deserialize, Serialize};

use super::super::gateway_http_response::{
    close_if_unread_body, json_error, json_ok, request_head_bytes, request_may_have_body,
};
use super::super::{BlockingClass, GatewayHttpState, MAX_HEADER_BYTES};
use super::{identify_route_async, run_blocking};
use crate::infrastructure::gateway_kernel::GatewayKernelError;

/// 仓库地址，取自构建期元数据（与桌面端同源，漂移不了）。
const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");
/// GitHub 接口根地址。
const API_ROOT: &str = "https://api.github.com";
/// 单次查询的整体超时：比桌面端略宽，手机到家里的隧道本身就要多花几跳。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// GitHub 连接超时（大文件代理拉取复用）。
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// GitHub 响应头超时（大文件代理拉取复用）。
const DOWNLOAD_RECV_HEADER_TIMEOUT: Duration = Duration::from_secs(30);
/// GitHub 读数据空闲超时（大文件代理拉取复用）。
const DOWNLOAD_RECV_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
/// 发布元数据缓存有效期：避免分块/Range 请求每块都重查 GitHub。
const ASSET_CACHE_TTL: Duration = Duration::from_secs(60);
/// 更新说明展示长度上限（字符数）。
const RELEASE_NOTES_LIMIT: usize = 4000;
/// 校验文件体积上限，避免异常响应体撑爆内存。
const CHECKSUMS_MAX_BYTES: usize = 256 * 1024;
/// 访问令牌候选变量名，按顺序取第一个非空值。
const TOKEN_ENV_NAMES: [&str; 3] = ["AXON_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"];

/// 更新检查结果：字段与桌面端 `UpdateCheckDto` 一一对应。
///
/// 两端共用一份形状不是洁癖：移动端沿用桌面端已有的 `UpdateCheck` TypeScript 契约，
/// 少一套 DTO 就少一处字段名漂移。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct UpdateCheckDto {
    /// 当前版本。
    pub current: String,
    /// 远端最新版本；查询失败时为空。
    pub latest: String,
    /// 是否存在可用更新。
    pub update_available: bool,
    /// 发布页地址。
    pub release_url: String,
    /// 该渠道安装包下载地址；没有匹配资产时为空。
    pub download_url: String,
    /// 发布时间。
    pub published_at: String,
    /// 失败原因；成功时为空。
    pub error: String,
    /// 失败时的下一步动作；成功时为空。
    pub hint: String,
    /// 更新说明正文（截断后）。
    #[serde(default)]
    pub release_notes: String,
    /// 匹配到的安装包文件名。
    #[serde(default)]
    pub asset_name: String,
    /// 匹配到的安装包体积（字节）。
    #[serde(default)]
    pub asset_size: u64,
    /// 匹配到的安装包期望 SHA-256（小写十六进制，缺失时为空）。
    #[serde(default)]
    pub asset_sha256: String,
    /// 网关是否提供代理下载能力。
    #[serde(default)]
    pub proxy_available: bool,
}

/// 渠道安装包元数据（供网关代理下载复用）。
#[derive(Debug, Clone)]
pub(super) struct ResolvedChannelAsset {
    /// 远端版本号（tag_name 去掉可选 `v` 前缀）。
    pub version: String,
    /// 资产文件名。
    pub asset_name: String,
    /// 资产浏览器下载地址。
    pub download_url: String,
    /// GitHub API 资产地址（携带令牌时用于私有仓库下载）。
    pub api_url: String,
    /// 资产声明体积（字节）。
    pub asset_size: u64,
    /// 期望 SHA-256（64 位小写十六进制；缺失时为空）。
    pub sha256: String,
}

/// 查询参数。
#[derive(Debug, Default, Deserialize)]
pub(super) struct UpdateCheckQuery {
    /// 目标渠道：`mobile` / `desktop` / `cli`；缺省按桌面端处理。
    channel: Option<String>,
    /// 调用方当前版本；缺省用 daemon 自己的版本。
    current: Option<String>,
}

/// `Channel` 对应的 Hash / Eq 派生用于元数据缓存。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Channel {
    /// 桌面端：安装器与便携包。
    Desktop,
    /// 移动端：APK。
    Mobile,
    /// 命令行：压缩包。
    Cli,
}

impl Channel {
    /// 解析渠道名；未知值按桌面端处理，不把客户端的一个拼写错误变成 400。
    pub(super) fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("mobile") | Some("android") | Some("app") => Self::Mobile,
            Some("cli") | Some("command") => Self::Cli,
            _ => Self::Desktop,
        }
    }

    /// 该渠道认可的资产后缀（小写比较）。
    fn accepts(self, url: &str) -> bool {
        let lowered = url.to_ascii_lowercase();
        match self {
            Self::Mobile => lowered.ends_with(".apk"),
            Self::Desktop => lowered.ends_with(".msi") || lowered.ends_with(".zip"),
            Self::Cli => lowered.ends_with(".tar.gz") || lowered.ends_with(".zip"),
        }
    }
}

/// 共享 GitHub API `ureq::Agent`（复用连接池，强制 HTTPS 与平台根证书）。
pub(super) fn github_agent() -> ureq::Agent {
    static AGENT: OnceLock<Mutex<Option<(String, ureq::Agent)>>> = OnceLock::new();
    axon_proxy::ureq_support::cached_agent(&AGENT, |proxy| {
        axon_rustls_provider::ensure_rustls_crypto_provider();
        ureq::Agent::config_builder()
            .proxy(proxy)
            .timeout_global(Some(REQUEST_TIMEOUT))
            .https_only(true)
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

/// 共享 GitHub 大文件下载 `ureq::Agent`（空闲读超时 + 强制 HTTPS + 平台根证书）。
pub(super) fn github_download_agent() -> ureq::Agent {
    static AGENT: OnceLock<Mutex<Option<(String, ureq::Agent)>>> = OnceLock::new();
    axon_proxy::ureq_support::cached_agent(&AGENT, |proxy| {
        axon_rustls_provider::ensure_rustls_crypto_provider();
        ureq::Agent::config_builder()
            .proxy(proxy)
            .timeout_connect(Some(DOWNLOAD_CONNECT_TIMEOUT))
            .timeout_recv_response(Some(DOWNLOAD_RECV_HEADER_TIMEOUT))
            .timeout_per_read(Some(DOWNLOAD_RECV_IDLE_TIMEOUT))
            .https_only(true)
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

/// 校验出站 URL 仅允许 HTTPS 且落在受信任 GitHub 域名内。
pub(super) fn is_trusted_github_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    host == "api.github.com" || host == "github.com" || host.ends_with(".githubusercontent.com")
}

/// 仅对 GitHub 主站 / API 域附带 Bearer Token。
pub(super) fn is_github_auth_host(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    host == "api.github.com" || host == "github.com"
}

fn asset_cache() -> &'static Mutex<HashMap<Channel, (Instant, ResolvedChannelAsset)>> {
    static CACHE: OnceLock<Mutex<HashMap<Channel, (Instant, ResolvedChannelAsset)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_resolved_asset(channel: Channel, asset: &ResolvedChannelAsset) {
    let mut guard = asset_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.insert(channel, (Instant::now(), asset.clone()));
}

fn parse_update_check_query(raw_query: Option<&str>) -> UpdateCheckQuery {
    let mut query = UpdateCheckQuery::default();
    if let Some(raw) = raw_query {
        for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
            match key.as_ref() {
                "channel" => query.channel = Some(value.into_owned()),
                "current" => query.current = Some(value.into_owned()),
                _ => {}
            }
        }
    }
    query
}

/// `GET /api/v1/update/check?channel=mobile&current=0.0.5`。
pub(super) async fn update_check(
    State(state): State<Arc<GatewayHttpState>>,
    request: Request,
) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    let permit = match state.context.try_acquire_connection() {
        Ok(permit) => permit,
        Err(GatewayKernelError::ConnectionLimitReached(_)) => {
            return close_if_unread_body(json_error(429, "gateway_busy"), may_have_body);
        }
        Err(_) => {
            return close_if_unread_body(json_error(503, "gateway_unavailable"), may_have_body);
        }
    };
    let (parts, _body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return close_if_unread_body(json_error(431, "headers_too_large"), may_have_body);
    }
    if parts.method != Method::GET {
        return close_if_unread_body(json_error(405, "method_not_allowed"), may_have_body);
    }
    if let Err(response) = identify_route_async(&state, &parts.headers, &parts.uri).await {
        return close_if_unread_body(response, may_have_body);
    }

    let query = parse_update_check_query(parts.uri.query());
    let channel = Channel::parse(query.channel.as_deref());
    let current = query
        .current
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    // 查询是阻塞 HTTP：放进读数池，不占 tokio IO 线程，也不和会话提交抢名额。
    run_blocking(&state, BlockingClass::Read, move || {
        let _permit = permit;
        json_ok(&check_release(channel, &current))
    })
    .await
}

/// 查询一次最新发布；任何失败都落在 `error` / `hint` 上，不冒泡成 500。
fn check_release(channel: Channel, current: &str) -> UpdateCheckDto {
    let mut result = UpdateCheckDto {
        current: current.to_owned(),
        latest: String::new(),
        update_available: false,
        release_url: format!("{REPOSITORY_URL}/releases"),
        download_url: String::new(),
        published_at: String::new(),
        error: String::new(),
        hint: String::new(),
        release_notes: String::new(),
        asset_name: String::new(),
        asset_size: 0,
        asset_sha256: String::new(),
        proxy_available: false,
    };
    let payload = match fetch_latest_release_payload() {
        Ok(value) => value,
        Err((reason, hint)) => {
            result.error = reason;
            result.hint = hint;
            return result;
        }
    };
    result.latest = payload
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    result.release_url = payload
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&result.release_url)
        .to_owned();
    result.published_at = payload
        .get("published_at")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    result.release_notes = truncate_notes(
        payload
            .get("body")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
    );
    if !result.latest.is_empty() {
        result.update_available = is_newer(&result.latest, current);
    }
    if let Some(asset) = select_channel_asset(&payload, channel, result.update_available) {
        result.download_url = asset.download_url.clone();
        result.asset_name = asset.asset_name.clone();
        result.asset_size = asset.asset_size;
        result.asset_sha256 = asset.sha256.clone();
        result.proxy_available = true;
        if result.update_available {
            cache_resolved_asset(channel, &asset);
        }
    }
    result
}

/// 为网关代理下载解析最新发布的渠道资产（带进程内短期 TTL 缓存，避免逐块重查 GitHub）。
pub(super) fn resolve_channel_asset(
    channel: Channel,
) -> Result<ResolvedChannelAsset, (u16, String)> {
    {
        let guard = asset_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((cached_at, asset)) = guard.get(&channel)
            && cached_at.elapsed() < ASSET_CACHE_TTL
        {
            return Ok(asset.clone());
        }
    }
    let payload = fetch_latest_release_payload().map_err(|(reason, _)| (502, reason))?;
    let asset = select_channel_asset(&payload, channel, true)
        .ok_or_else(|| (404, "当前发布没有匹配渠道的安装包".to_owned()))?;
    cache_resolved_asset(channel, &asset);
    Ok(asset)
}

/// 发起 GitHub latest release 查询并返回解析后的 JSON。
fn fetch_latest_release_payload() -> Result<serde_json::Value, (String, String)> {
    let Some(repository) = repository_slug() else {
        return Err((
            "构建元数据里没有仓库地址".to_owned(),
            "请使用官方构建产物".to_owned(),
        ));
    };
    let token = access_token();
    let mut request = github_agent()
        .get(&format!("{API_ROOT}/repos/{repository}/releases/latest"))
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28")
        .header("user-agent", "axon-daemon");
    if let Some(secret) = token.as_deref() {
        request = request.header("authorization", format!("Bearer {secret}"));
    }
    let mut response = request.call().map_err(|error| transport_failure(&error))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let detail = response.body_mut().read_to_string().unwrap_or_default();
        return Err(status_failure(status, &detail, token.is_some()));
    }
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|error| (format!("读取发布信息失败：{error}"), "稍后重试".to_owned()))?;
    serde_json::from_str(&body).map_err(|_| {
        (
            "发布信息不是合法 JSON".to_owned(),
            "稍后重试；持续失败说明接口返回被中间层改写".to_owned(),
        )
    })
}

/// 从 release payload 中筛选目标渠道资产并按需补充 SHA256SUMS 摘要。
fn select_channel_asset(
    payload: &serde_json::Value,
    channel: Channel,
    resolve_checksum: bool,
) -> Option<ResolvedChannelAsset> {
    let tag = payload
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let version = tag.trim().trim_start_matches(['v', 'V']).to_owned();
    let assets = payload
        .get("assets")
        .and_then(serde_json::Value::as_array)?;
    let chosen = assets.iter().find_map(|asset| {
        let url = asset
            .get("browser_download_url")
            .and_then(serde_json::Value::as_str)?;
        if !channel.accepts(url) {
            return None;
        }
        let name = asset
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let api_url = asset
            .get("url")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let size = asset
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        Some((name, url.to_owned(), api_url, size))
    })?;
    let sha256 = if resolve_checksum {
        resolve_asset_sha256(assets, &chosen.0)
    } else {
        String::new()
    };
    Some(ResolvedChannelAsset {
        version,
        asset_name: chosen.0,
        download_url: chosen.1,
        api_url: chosen.2,
        asset_size: chosen.3,
        sha256,
    })
}

/// 尝试从同次发布的 `SHA256SUMS` 或 `<name>.sha256` 读取期望摘要；失败不阻断检测。
fn resolve_asset_sha256(assets: &[serde_json::Value], asset_name: &str) -> String {
    if asset_name.is_empty() {
        return String::new();
    }
    let token = access_token();
    if let Some(sums_asset) = assets
        .iter()
        .find(|asset| asset.get("name").and_then(serde_json::Value::as_str) == Some("SHA256SUMS"))
        && let Some(text) = fetch_small_asset_text(sums_asset, token.as_deref())
        && let Some(hash) = parse_sha256_for_name(&text, asset_name)
    {
        return hash;
    }
    let single_name = format!("{asset_name}.sha256");
    if let Some(single_asset) = assets.iter().find(|asset| {
        asset.get("name").and_then(serde_json::Value::as_str) == Some(single_name.as_str())
    }) && let Some(text) = fetch_small_asset_text(single_asset, token.as_deref())
        && let Some(hash) = parse_single_sha256(&text)
    {
        return hash;
    }
    String::new()
}

/// 拉取小型文本资产（如 `SHA256SUMS`）。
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
    if !is_trusted_github_url(url) {
        return None;
    }
    let mut request = github_agent().get(url).header("user-agent", "axon-daemon");
    if let Some(secret) = token
        && is_github_auth_host(url)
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
    let mut limited =
        std::io::Read::take(response.body_mut().as_reader(), CHECKSUMS_MAX_BYTES as u64);
    std::io::Read::read_to_end(&mut limited, &mut buf).ok()?;
    String::from_utf8(buf).ok()
}

/// 解析 `SHA256SUMS` 中指定文件名的 64 位小写十六进制哈希。
pub(super) fn parse_sha256_for_name(text: &str, target_name: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(hash) = parts.next().map(str::trim) else {
            continue;
        };
        let Some(raw_name) = parts.next().map(str::trim) else {
            continue;
        };
        let cleaned = raw_name.trim_start_matches('*').trim_start_matches("./");
        let base = cleaned.rsplit(['/', '\\']).next().unwrap_or(cleaned);
        if base == target_name && is_sha256_hex(hash) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// 解析单文件 `.sha256` 内容。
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
    let prefix: String = trimmed.chars().take(RELEASE_NOTES_LIMIT).collect();
    format!("{prefix}…")
}

/// `owner/name` 形态的仓库标识；构建元数据异常时返回 None。
fn repository_slug() -> Option<String> {
    let trimmed = REPOSITORY_URL
        .trim_end_matches('/')
        .trim_end_matches(".git");
    trimmed
        .split_once("github.com/")
        .map(|(_, tail)| tail.to_owned())
        .filter(|tail| !tail.is_empty())
}

/// 可选的 GitHub 访问令牌。
///
/// 仓库是私有的，匿名请求读不到发布信息；凭据沿用配置相邻 `.env` 这条既有通道
/// （与供应商密钥同源），调用方 shell 显式设置的同名变量优先。
pub(super) fn access_token() -> Option<String> {
    #[derive(Default)]
    struct EnvFingerprint {
        last: Option<(PathBuf, Option<SystemTime>, u64)>,
    }
    static ENV_FINGERPRINT: OnceLock<Mutex<EnvFingerprint>> = OnceLock::new();
    if let Some(path) = config_env_path() {
        let meta = fs::metadata(&path).ok();
        let modified = meta.as_ref().and_then(|m| m.modified().ok());
        let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let mut guard = ENV_FINGERPRINT
            .get_or_init(|| Mutex::new(EnvFingerprint::default()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = guard
            .last
            .as_ref()
            .is_none_or(|(p, m, l)| p != &path || m != &modified || *l != len);
        if changed {
            let _ = axon_config::load_provider_credentials_from_env_file(&path);
            guard.last = Some((path, modified, len));
        }
    }
    TOKEN_ENV_NAMES
        .iter()
        .find_map(|name| axon_config::provider_credential(name))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// 配置相邻 `.env` 的路径。
fn config_env_path() -> Option<PathBuf> {
    let config_path = axon_config::ConfigLoader::default_user_config_path().ok()?;
    config_path.parent().map(|dir| dir.join(".env"))
}

/// 传输失败的归因与下一步动作。
fn transport_failure(error: &ureq::Error) -> (String, String) {
    let message = error.to_string();
    let lowered = message.to_ascii_lowercase();
    if lowered.contains("timed out") || lowered.contains("timeout") {
        return (
            "查询 GitHub 超时".to_owned(),
            "确认这台机器的外网连通后重试".to_owned(),
        );
    }
    if lowered.contains("certificate") || lowered.contains("tls") {
        return (
            format!("与 GitHub 建立加密连接失败：{message}"),
            "检查系统根证书或代理设置后重试".to_owned(),
        );
    }
    (
        format!("查询 GitHub 失败：{message}"),
        "确认这台机器的外网连通后重试".to_owned(),
    )
}

/// 非 2xx 的归因与下一步动作。
fn status_failure(status: u16, detail: &str, authenticated: bool) -> (String, String) {
    match status {
        401 | 403 => {
            if authenticated {
                (
                    "GitHub 拒绝了访问令牌".to_owned(),
                    "令牌过期或权限不足，换一个具备仓库读取权限的令牌后重试".to_owned(),
                )
            } else {
                (
                    "读取发布信息需要访问令牌".to_owned(),
                    "在 ~/.axon/.env 里配置 AXON_GITHUB_TOKEN".to_owned(),
                )
            }
        }
        404 => (
            "仓库或发布不存在".to_owned(),
            "确认仓库地址与 Release 是否已发布".to_owned(),
        ),
        429 => (
            "GitHub 接口额度已用尽".to_owned(),
            "配置访问令牌可把额度从 60 次/小时提到 5000 次/小时".to_owned(),
        ),
        other => (
            format!("GitHub 接口返回 {other}：{}", message_peek(detail)),
            "稍后重试".to_owned(),
        ),
    }
}

/// 截一段远端说明，避免把整页 HTML 塞进界面。
fn message_peek(detail: &str) -> String {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        return "无附加说明".to_owned();
    }
    trimmed.chars().take(80).collect()
}

/// 版本号拆成数字段与预发布标记；`v`/`V` 前缀不参与比较。
fn split_version(tag: &str) -> (Vec<u64>, bool) {
    let trimmed = tag.trim().trim_start_matches(['v', 'V']);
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

/// 远端是否比当前更新。
fn is_newer(latest: &str, current: &str) -> bool {
    let (left, left_prerelease) = split_version(latest);
    let (right, right_prerelease) = split_version(current);
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    right_prerelease && !left_prerelease
}

#[cfg(test)]
#[path = "gateway_http_routes_update_tests.rs"]
mod tests;
