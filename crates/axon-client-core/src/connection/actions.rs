//! 连接分区的跨端纯业务逻辑：状态快照、试连接、档案增删改与引导控制。
//!
//! 不含平台进程重启（桌面切档重启留在 `axon-desktop/src/connection/commands.rs`），
//! 只提供纯状态编排与闸门校验，供桌面与移动端共同调用。

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::endpoint;
use super::pairing::PairDeviceInfo;
use super::probe;
use super::profile::CredentialSource;
use super::runtime;
use super::secret_store::{self, PendingCredential, SecretStoreStatus};
use super::store;
use super::views::{self, ConnectionSnapshot, ConnectionTestResult};

/// 试连接期的一次性凭据：只在这里存活，界面侧不留副本。
fn pending_credential() -> &'static Mutex<Option<PendingCredential>> {
    static PENDING: OnceLock<Mutex<Option<PendingCredential>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(None))
}

/// 拿一次临时凭据的锁；中毒时取回内部值继续。
fn pending_guard() -> std::sync::MutexGuard<'static, Option<PendingCredential>> {
    pending_credential()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 试连接与保存档案的总预算：HTTP 面与事件流面共享这一份。
const INTERACTIVE_BUDGET: Duration = Duration::from_millis(4_000);

/// HTTP 面闸门：必须拿到 `/meta` 的 Ready 结论。
///
/// # Errors
///
/// 探活失败时返回可展示给用户的中文原因。
pub fn http_gate(outcome: &probe::ProbeOutcome) -> Result<(), String> {
    match outcome {
        probe::ProbeOutcome::Ready(_) => Ok(()),
        probe::ProbeOutcome::Failed(failure) => Err(failure.message()),
    }
}

/// 事件流面闸门：端口必须确认可用。
///
/// # Errors
///
/// 事件流未就绪时返回中文原因。
pub fn ws_gate(outcome: &probe::WsProbeOutcome) -> Result<(), String> {
    if matches!(outcome, probe::WsProbeOutcome::Ready) {
        Ok(())
    } else {
        Err(views::ws_probe_view(outcome).message)
    }
}

/// 保存档案的完整闸门：两个协议面都过才允许落盘。
///
/// # Errors
///
/// HTTP 或事件流任一闸门未通过时返回中文原因。
pub fn save_gate(
    outcome: &probe::ProbeOutcome,
    ws_outcome: &probe::WsProbeOutcome,
) -> Result<(), String> {
    http_gate(outcome)?;
    ws_gate(ws_outcome)
}

/// 试连接的输入。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTestInput {
    /// 后端地址（HTTP）。
    pub address: String,
    /// API Key；留空表示沿用既有凭据。
    pub api_key: Option<String>,
}

/// 保存档案的输入。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionSaveInput {
    /// 档案名。
    pub label: String,
    /// 后端地址（HTTP）。
    pub address: String,
}

/// 切档结果。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SwitchOutcome {
    /// 是否已进入重启流程。
    pub started: bool,
    /// 过渡态文案。
    pub message: String,
}

/// 读取连接快照。
#[must_use]
pub fn connection_state() -> ConnectionSnapshot {
    views::snapshot()
}

/// 重新探测当前生效档案并返回最新快照。
#[must_use]
pub fn connection_retry_probe() -> ConnectionSnapshot {
    runtime().mark_probing();
    let outcome = probe::probe();
    runtime().record_probe(&outcome);
    views::snapshot()
}

/// 试连接：不落档案、不落凭据库，失败即丢弃临时凭据。
#[must_use]
pub fn connection_test(input: ConnectionTestInput) -> ConnectionTestResult {
    let token = input
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let normalized = match endpoint::normalize_cloud_address(&input.address) {
        Ok(address) => address,
        Err(message) => {
            return ConnectionTestResult {
                conclusion: "address".to_owned(),
                message,
                endpoint: None,
                ws_endpoint: None,
                ws_conclusion: "notTested".to_owned(),
                ws_message: "地址不合法，本次没有探测事件流端口".to_owned(),
                backend_version: None,
                latency_ms: None,
                capabilities: Vec::new(),
                certificate: "unknown".to_owned(),
                plaintext_private: false,
            };
        }
    };
    let derived_ws = normalized.ws_base.clone();
    let deadline = probe::Deadline::after(INTERACTIVE_BUDGET);
    let outcome = probe::probe_within(&normalized.http_base, token, deadline);
    let (resolved_ws, ws_outcome) = match &outcome {
        probe::ProbeOutcome::Failed(_) => (derived_ws, None),
        _ => {
            let (resolved, ws_outcome) =
                probe::resolve_ws_base_within(&normalized.http_base, token, &derived_ws, deadline);
            (resolved, Some(ws_outcome))
        }
    };
    let accepted = ws_outcome
        .as_ref()
        .is_some_and(|ws| save_gate(&outcome, ws).is_ok());
    *pending_guard() = if accepted {
        token.map(PendingCredential::new)
    } else {
        None
    };
    let ws_view = match ws_outcome {
        Some(outcome) => views::ws_probe_view(&outcome),
        None => views::ws_probe_not_tested(),
    };
    views::build_test_result(
        &normalized.http_base,
        &resolved_ws,
        normalized.plaintext_private,
        &outcome,
        &ws_view,
    )
}

/// 保存云档案：必须先有一份成功的试连接结论。
///
/// # Errors
///
/// 地址不合法、尚未测试成功、凭据库写入失败或状态文件只读。
pub fn connection_save_profile(input: ConnectionSaveInput) -> Result<ConnectionSnapshot, String> {
    let pending = pending_guard().take();
    let normalized = endpoint::normalize_cloud_address(&input.address)?;
    let pending_token = pending
        .as_ref()
        .filter(|credential| !credential.is_empty())
        .map(|credential| credential.expose().to_owned());

    let deadline = probe::Deadline::after(INTERACTIVE_BUDGET);
    let outcome = probe::probe_within(&normalized.http_base, pending_token.as_deref(), deadline);
    http_gate(&outcome)?;

    let (ws_base, ws_outcome) = probe::resolve_ws_base_within(
        &normalized.http_base,
        pending_token.as_deref(),
        &normalized.ws_base,
        deadline,
    );
    ws_gate(&ws_outcome)?;

    let label = input.label.trim();
    let label = if label.is_empty() {
        "云端后端"
    } else {
        label
    };

    let (credential, session_secret) = match pending {
        Some(pending) if !pending.is_empty() => {
            if secret_store::status().is_available() {
                let key_id = uuid::Uuid::new_v4().to_string();
                pending.persist(&key_id)?;
                (CredentialSource::Keychain { key_id }, None)
            } else {
                // 系统凭据库不可用时与扫码配对同口径：显式降级为 SessionOnly 并保留内存凭据。
                let secret = pending.expose().to_owned();
                (CredentialSource::SessionOnly, Some(secret))
            }
        }
        _ => match secret_store::status() {
            SecretStoreStatus::Available => {
                return Err("请先测试连接并填写 API Key".to_owned());
            }
            SecretStoreStatus::Unavailable { .. } => (CredentialSource::SessionOnly, None),
        },
    };

    let activate_first = crate::identity::client_identity().session_channel == "app";
    runtime().update_document(|document| {
        let was_empty = document.profiles.is_empty();
        let profile_id = document.upsert_cloud_profile(
            label,
            &normalized.http_base,
            &ws_base,
            credential.clone(),
        );
        if document.client.last_profile_id.is_none() || (activate_first && was_empty) {
            document.client.last_profile_id = Some(profile_id);
        }
        Ok(())
    })?;
    if matches!(credential, CredentialSource::SessionOnly) {
        runtime().set_session_secret(session_secret);
    }
    Ok(views::snapshot())
}

/// 删除档案；生效中的档案不可删。
///
/// # Errors
///
/// 档案不存在、是生效档案，或状态文件只读。
pub fn connection_delete_profile(id: String) -> Result<ConnectionSnapshot, String> {
    if runtime().active_profile_id().as_deref() == Some(id.as_str()) {
        return Err("生效中的档案不可删除，请先切换到别的档案".to_owned());
    }
    let removed = runtime().update_document(|document| {
        document
            .profiles
            .remove(&id)
            .ok_or_else(|| format!("档案不存在：{id}"))
    })?;
    if let Some(key_id) = removed.meta.credential.keychain_key()
        && let Err(error) = secret_store::delete(key_id)
    {
        eprintln!("WARNING: 删除凭据库条目失败：{error}");
    }
    Ok(views::snapshot())
}

/// 重命名档案。
///
/// # Errors
///
/// 档案不存在、名称为空或状态文件只读。
pub fn connection_rename_profile(id: String, label: String) -> Result<ConnectionSnapshot, String> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err("档案名称不能为空".to_owned());
    }
    runtime().update_document(|document| {
        let section = document
            .profiles
            .get_mut(&id)
            .ok_or_else(|| format!("档案不存在：{id}"))?;
        section.meta.label = trimmed.to_owned();
        Ok(())
    })?;
    Ok(views::snapshot())
}

/// 记录本次会话内输入的凭据（仅本次会话有效的档案用，不落盘）。
#[must_use]
pub fn connection_set_session_secret(secret: String) -> ConnectionSnapshot {
    let pending = PendingCredential::new(secret);
    if pending.is_empty() {
        runtime().set_session_secret(None);
        runtime().mark_credential_missing();
    } else {
        runtime().set_session_secret(Some(pending.expose().to_owned()));
        runtime().mark_idle();
    }
    views::snapshot()
}

/// 记录引导完成。
///
/// # Errors
///
/// 状态文件只读或写盘失败。
pub fn connection_complete_onboarding() -> Result<ConnectionSnapshot, String> {
    runtime().complete_onboarding()?;
    Ok(views::snapshot())
}

/// 跳过引导：进入未连接态，但不白屏、不崩。
///
/// # Errors
///
/// 状态文件只读或写盘失败。
pub fn connection_skip_onboarding() -> Result<ConnectionSnapshot, String> {
    runtime().complete_onboarding()?;
    Ok(views::snapshot())
}

/// 移动端进程内切换生效档案：关闭既有事件流、清理隧道缓存并重新探测。
///
/// 移动操作系统不允许进程自行退出并拉起第二实例，因此在同一进程内重建会话订阅与探测状态。
///
/// # Errors
///
/// 目标档案不存在、状态文件只读或写盘失败时返回中文原因。
pub fn connection_activate_profile_in_process(id: String) -> Result<ConnectionSnapshot, String> {
    runtime().activate_profile(&id)?;
    crate::conversation::stream::shared().close();
    crate::transport::clear_cached_tunnel_client();
    runtime().mark_probing();
    let outcome = probe::probe();
    runtime().record_probe(&outcome);
    Ok(views::snapshot())
}

/// 移动端/跨端二维码解析、一次性兑换并完成自动建档。
///
/// 只上报设备名；需要同时上报设备标签与型号时改用
/// [`connection_pair_from_qr_with_device`]。
///
/// # Errors
///
/// 二维码解析失败、兑换失败或状态/凭据写入失败时返回中文原因。
pub fn connection_pair_from_qr(
    qr_raw: String,
    device_name: Option<String>,
    profile_label: Option<String>,
) -> Result<ConnectionSnapshot, String> {
    connection_pair_from_qr_with_device(
        qr_raw,
        PairDeviceInfo {
            name: device_name.as_deref(),
            ..PairDeviceInfo::default()
        },
        profile_label,
    )
}

/// 移动端/跨端二维码解析、一次性兑换并完成自动建档，兑换时上报设备三字段。
///
/// 设备标签与型号只进兑换请求体，不参与本地建档与凭据存储。
///
/// # Errors
///
/// 与 [`connection_pair_from_qr`] 一致。
pub fn connection_pair_from_qr_with_device(
    qr_raw: String,
    device: PairDeviceInfo<'_>,
    profile_label: Option<String>,
) -> Result<ConnectionSnapshot, String> {
    super::pairing::connection_pair_from_qr_with_device(&qr_raw, device, profile_label.as_deref())
}

/// 状态文件路径，供排查使用。
#[must_use]
pub fn state_file_display() -> String {
    store::state_file_path().display().to_string()
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod commands_tests;
