//! 移动端连接管理、二维码配对、纯远程健康探测与宿主信息 IPC 命令。

use std::time::Duration;

use axon_client_core::connection::actions::{
    ConnectionSaveInput, ConnectionTestInput, SwitchOutcome,
};
use axon_client_core::connection::keys::TunnelStatusView;
use axon_client_core::connection::pairing::PairDeviceInfo;
use axon_client_core::connection::views::{ConnectionSnapshot, ConnectionTestResult};
use axon_client_core::connection::{actions, endpoint, keys, runtime, secret_store, store};
use axon_client_core::gateway;
use serde::{Deserialize, Serialize};
use tauri_plugin_opener::OpenerExt;

use crate::android_tls;

/// 远程健康探测超时上限。
const REMOTE_HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
/// 允许通过系统浏览器打开的外部协议白名单。
const EXTERNAL_URL_SCHEMES: [&str; 2] = ["http", "https"];

/// 移动端网关可用性回执（与 `@axon/ui-core` 的 `GatewayHealth` 字段一致）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileGatewayHealthDto {
    /// 网关鉴权接口是否可用。
    pub connected: bool,
    /// 前端是否应保持已连接形态。
    pub available: bool,
    /// 连续失败轮次计数。
    pub consecutive_failures: u32,
    /// 目标地址是否可建立网络访问。
    pub listening: bool,
    /// 网关是否返回了 HTTP 响应。
    pub responding: bool,
    /// 当前探测的网关地址。
    pub target: String,
    /// 一句话中文结论。
    pub reason: String,
    /// 可执行建议。
    pub actions: Vec<String>,
}

/// 移动端宿主诊断信息，供设置与自动化验收核对平台身份与安全存储状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileHostInfo {
    /// 移动端应用版本号。
    pub app_version: String,
    /// 当前操作系统平台标识（`android` / `ios` / 桌面预览平台）。
    pub platform: String,
    /// 注入到 `axon-client-core` 的客户端渠道标识（固定为 `"app"`）。
    pub client_channel: String,
    /// 客户端状态与缓存目录。
    pub client_root: String,
    /// 系统凭据库是否已接入可用。
    pub secret_store_available: bool,
}

/// 读取当前连接快照。
#[tauri::command(async)]
#[must_use]
pub fn connection_state() -> ConnectionSnapshot {
    actions::connection_state()
}

/// 重新探测当前生效档案并返回最新快照。
#[tauri::command(async)]
#[must_use]
pub fn connection_retry_probe() -> ConnectionSnapshot {
    android_tls::wait_ready();
    actions::connection_retry_probe()
}

/// 试连接远程网关（直连局域网 IP 或公网 HTTPS 域名，不落盘）。
#[tauri::command(async)]
#[must_use]
pub fn connection_test(input: ConnectionTestInput) -> ConnectionTestResult {
    android_tls::wait_ready();
    actions::connection_test(input)
}

/// 保存通过试连接的远程档案；凭据库未接入时显式降级为 `SessionOnly`。
///
/// # Errors
///
/// 地址非法、尚未试连接通过、状态只读或写盘失败时返回中文原因。
#[tauri::command(async)]
pub fn connection_save_profile(input: ConnectionSaveInput) -> Result<ConnectionSnapshot, String> {
    android_tls::wait_ready();
    let snapshot = actions::connection_save_profile(input)?;
    crate::background_push::sync_android_policy("profile_saved");
    Ok(snapshot)
}

/// 删除非生效档案。
///
/// # Errors
///
/// 档案不存在、为当前生效档案或状态只读时返回中文原因。
#[tauri::command(async)]
pub fn connection_delete_profile(id: String) -> Result<ConnectionSnapshot, String> {
    let snapshot = actions::connection_delete_profile(id.clone())?;
    axon_client_core::mobile_push_state::MobilePushCursorStore::shared().clear_profile(&id);
    crate::background_push::sync_android_policy("profile_deleted");
    Ok(snapshot)
}

/// 重命名档案。
///
/// # Errors
///
/// 档案不存在、名称为空或状态只读时返回中文原因。
#[tauri::command(async)]
pub fn connection_rename_profile(id: String, label: String) -> Result<ConnectionSnapshot, String> {
    actions::connection_rename_profile(id, label)
}

/// 移动端进程内切换生效档案：关闭旧事件流、重置穿透缓存并重新探测。
///
/// # Errors
///
/// 目标档案不存在、状态只读或写盘失败时返回中文原因。
#[tauri::command(async)]
pub fn connection_switch_profile(id: String) -> Result<SwitchOutcome, String> {
    android_tls::wait_ready();
    let snapshot = actions::connection_activate_profile_in_process(id)?;
    crate::commands::location::invalidate_status_cache();
    crate::background_push::sync_android_policy("profile_switched");
    let label = snapshot
        .active_id
        .as_deref()
        .and_then(|active_id| snapshot.profiles.iter().find(|item| item.id == active_id))
        .map(|item| item.label.as_str())
        .unwrap_or("目标后端");
    Ok(SwitchOutcome {
        started: true,
        message: format!("已切换至「{label}」（{}）", snapshot.health.label),
    })
}

/// 记录本次会话有效凭据（不落盘）。
#[tauri::command(async)]
#[must_use]
pub fn connection_set_session_secret(secret: String) -> ConnectionSnapshot {
    actions::connection_set_session_secret(secret)
}

/// 标记首次引导已完成。
///
/// # Errors
///
/// 状态只读或写盘失败时返回中文原因。
#[tauri::command(async)]
pub fn connection_complete_onboarding() -> Result<ConnectionSnapshot, String> {
    actions::connection_complete_onboarding()
}

/// 跳过首次引导，进入未连接态。
///
/// # Errors
///
/// 状态只读或写盘失败时返回中文原因。
#[tauri::command(async)]
pub fn connection_skip_onboarding() -> Result<ConnectionSnapshot, String> {
    actions::connection_skip_onboarding()
}

/// 解析并兑换一次性配对二维码（支持直连候选与零配置内网穿透）。
///
/// 除档案名 `profile_label` 外，本命令接收可覆盖的设备名、设备标签与设备型号三项设备事实：
/// 传 `null` 时回落到本机已采集值（设备名优先系统设备名、型号取硬件机型），
/// 因此界面通常只需透传用户显式填写的那一项。三者互不回填，设备标签不会取设备名的值。
///
/// # Errors
///
/// 配对载荷非法、设备事实含控制字符或超长、兑换被拒或所有通道不可达时返回中文原因。
#[tauri::command(async)]
pub fn connection_pair_from_qr(
    qr_raw: String,
    device_name: Option<String>,
    profile_label: Option<String>,
    device_tag: Option<String>,
    device_model: Option<String>,
) -> Result<ConnectionSnapshot, String> {
    android_tls::wait_ready();
    let facts = crate::device_facts::pairing_facts(
        device_name.as_deref(),
        device_tag.as_deref(),
        device_model.as_deref(),
    )?;
    let snapshot = actions::connection_pair_from_qr_with_device(
        qr_raw,
        PairDeviceInfo {
            name: facts.name.as_deref(),
            tag: facts.tag.as_deref(),
            model: facts.model.as_deref(),
        },
        profile_label,
    )?;
    crate::commands::location::invalidate_status_cache();
    crate::background_push::sync_android_policy("profile_paired");
    Ok(snapshot)
}

/// 读取当前后端的零配置内网穿透运行状态。
///
/// # Errors
///
/// 网关不可达、鉴权失败或响应格式不合法时返回中文原因。
#[tauri::command(async)]
pub fn connection_tunnel_status() -> Result<TunnelStatusView, String> {
    android_tls::wait_ready();
    keys::connection_tunnel_status()
}

/// 探测当前已配置远端网关的健康状态（纯 HTTP/隧道探测，绝不拉起本机进程）。
#[tauri::command(async)]
#[must_use]
pub fn gateway_health() -> MobileGatewayHealthDto {
    android_tls::wait_ready();
    if runtime().active().is_none() {
        return MobileGatewayHealthDto {
            connected: false,
            available: false,
            consecutive_failures: 0,
            listening: false,
            responding: false,
            target: String::new(),
            reason: "尚未配置远端主机，请扫码配对或填写网关地址".to_owned(),
            actions: vec!["配置远端主机".to_owned()],
        };
    }
    let target = endpoint::http_base();
    match gateway::probe_raw_with_timeout("/workspaces", REMOTE_HEALTH_TIMEOUT) {
        Ok((status, _)) if (200..300).contains(&status) => {
            crate::commands::location::prewarm_status_async();
            MobileGatewayHealthDto {
                connected: true,
                available: true,
                consecutive_failures: 0,
                listening: true,
                responding: true,
                target,
                reason: "远程网关已连接，运行态数据可用".to_owned(),
                actions: Vec::new(),
            }
        }
        Ok((401 | 403, _)) => MobileGatewayHealthDto {
            connected: false,
            available: false,
            consecutive_failures: 1,
            listening: true,
            responding: true,
            target,
            reason: "远程网关已响应，但访问凭据缺失或不匹配".to_owned(),
            actions: vec!["重新配对或更新密钥".to_owned(), "重试".to_owned()],
        },
        Ok((status, _)) => MobileGatewayHealthDto {
            connected: false,
            available: false,
            consecutive_failures: 1,
            listening: true,
            responding: true,
            target,
            reason: format!("远程网关返回异常状态码 {status}"),
            actions: vec!["重试".to_owned()],
        },
        Err(failure) => {
            let reason = match failure {
                gateway::ProbeFailure::Timeout => "连接远程网关超时，请检查网络或穿透状态",
                gateway::ProbeFailure::Unreachable => "无法连接远程网关，请检查主机是否在线",
                gateway::ProbeFailure::BodyRead => "远程网关响应不完整，请稍后重试",
            };
            MobileGatewayHealthDto {
                connected: false,
                available: false,
                consecutive_failures: 1,
                listening: false,
                responding: false,
                target,
                reason: reason.to_owned(),
                actions: vec!["重试".to_owned(), "切换主机".to_owned()],
            }
        }
    }
}

/// 读取移动端宿主版本、渠道身份与安全存储可用状态。
#[tauri::command(async)]
#[must_use]
pub fn mobile_host_info() -> MobileHostInfo {
    MobileHostInfo {
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        platform: std::env::consts::OS.to_owned(),
        client_channel: axon_client_core::identity::client_identity().session_channel,
        client_root: store::client_root().display().to_string(),
        secret_store_available: secret_store::status().is_available(),
    }
}

/// 校验外部链接白名单，仅允许 `http` 与 `https`。
///
/// # Errors
///
/// 地址无法解析或协议不在白名单内时返回中文原因。
pub fn parse_external_url(raw: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw.trim()).map_err(|error| format!("地址无法解析：{error}"))?;
    if !EXTERNAL_URL_SCHEMES.contains(&parsed.scheme()) {
        return Err(format!(
            "只允许打开 http 与 https 地址，收到的是 {}",
            parsed.scheme()
        ));
    }
    Ok(parsed)
}

/// 使用系统浏览器打开白名单外部链接。
///
/// # Errors
///
/// 地址不在协议白名单内或系统无法唤起浏览器时返回中文原因。
#[tauri::command(async)]
pub fn open_external_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    let parsed = parse_external_url(&url)?;
    app.opener()
        .open_url(parsed.to_string(), None::<&str>)
        .map_err(|error| format!("无法打开外部地址：{error}"))
}

#[cfg(test)]
mod tests {
    use super::parse_external_url;

    #[test]
    fn external_url_allows_only_http_and_https() {
        assert!(parse_external_url("https://axon.example.com").is_ok());
        assert!(parse_external_url("http://192.168.10.99:3143").is_ok());
        assert!(parse_external_url("file:///etc/passwd").is_err());
        assert!(parse_external_url("javascript:alert(1)").is_err());
        assert!(parse_external_url("   ").is_err());
    }
}
