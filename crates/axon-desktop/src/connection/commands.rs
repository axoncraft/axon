//! 连接分区的桌面端 IPC 面：状态与增删改委派给 `axon-client-core`，切档重启保留在桌面宿主。

use std::time::Duration;

pub use axon_client_core::connection::actions::{
    ConnectionSaveInput, ConnectionTestInput, SwitchOutcome,
};
use axon_client_core::connection::{
    actions, probe, runtime, store,
    views::{ConnectionSnapshot, ConnectionTestResult},
};

use super::relaunch;

/// 切档后留给界面显示过渡态的时间。
const RELAUNCH_GRACE: Duration = Duration::from_millis(250);

/// 读取连接快照。
#[tauri::command]
#[must_use]
pub fn connection_state() -> ConnectionSnapshot {
    actions::connection_state()
}

/// 重新探测当前生效档案并返回最新快照。
#[tauri::command]
pub fn connection_retry_probe() -> ConnectionSnapshot {
    actions::connection_retry_probe()
}

/// 试连接：不落档案、不落凭据库，失败即丢弃临时凭据。
#[tauri::command]
#[must_use]
pub fn connection_test(input: ConnectionTestInput) -> ConnectionTestResult {
    actions::connection_test(input)
}

/// 保存云档案：必须先有一份成功的试连接结论。
///
/// # Errors
///
/// 地址不合法、尚未测试成功、凭据库写入失败或状态文件只读。
#[tauri::command]
pub fn connection_save_profile(input: ConnectionSaveInput) -> Result<ConnectionSnapshot, String> {
    actions::connection_save_profile(input)
}

/// 删除档案；生效中的档案不可删。
///
/// # Errors
///
/// 档案不存在、是生效档案，或状态文件只读。
#[tauri::command]
pub fn connection_delete_profile(id: String) -> Result<ConnectionSnapshot, String> {
    actions::connection_delete_profile(id)
}

/// 重命名档案。
///
/// # Errors
///
/// 档案不存在、名称为空或状态文件只读。
#[tauri::command]
pub fn connection_rename_profile(id: String, label: String) -> Result<ConnectionSnapshot, String> {
    actions::connection_rename_profile(id, label)
}

/// 记录本次会话内输入的凭据（仅本次会话有效的档案用，不落盘）。
#[tauri::command]
#[must_use]
pub fn connection_set_session_secret(secret: String) -> ConnectionSnapshot {
    actions::connection_set_session_secret(secret)
}

/// 切换档案：写 id、起中继、退出本进程。
///
/// # Errors
///
/// 档案不存在或写盘失败。前置检查与 spawn 失败不是错误，而是 `started=false` 的正常返回。
#[tauri::command]
pub fn connection_switch_profile(
    app: tauri::AppHandle,
    id: String,
) -> Result<SwitchOutcome, String> {
    if let Err(reason) = relaunch::resolve_launcher() {
        return Ok(SwitchOutcome {
            started: false,
            message: format!("无法自动重启，请手动重启应用（{reason}）"),
        });
    }
    let previous = runtime().active_profile_id();
    runtime().activate_profile(&id)?;
    crate::location::invalidate_status_cache();
    crate::conversation::stream::shared().close();
    if let Err(reason) = relaunch::spawn_relay(std::process::id()) {
        if let Some(previous) = previous {
            let _ = runtime().activate_profile(&previous);
        }
        runtime().mark_probing();
        let outcome = probe::probe();
        runtime().record_probe(&outcome);
        return Ok(SwitchOutcome {
            started: false,
            message: format!("无法自动重启，已取消切换（{reason}）"),
        });
    }
    let exit_handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(RELAUNCH_GRACE);
        exit_handle.exit(0);
    });
    Ok(SwitchOutcome {
        started: true,
        message: "正在重启以切换后端".to_owned(),
    })
}

/// 记录引导完成。
///
/// # Errors
///
/// 状态文件只读或写盘失败。
#[tauri::command]
pub fn connection_complete_onboarding(app: tauri::AppHandle) -> Result<ConnectionSnapshot, String> {
    let snapshot = actions::connection_complete_onboarding()?;
    crate::companion_island::refresh_visibility(&app);
    Ok(snapshot)
}

/// 跳过引导：进入未连接态，但不白屏、不崩。
///
/// # Errors
///
/// 状态文件只读或写盘失败。
#[tauri::command]
pub fn connection_skip_onboarding(app: tauri::AppHandle) -> Result<ConnectionSnapshot, String> {
    let snapshot = actions::connection_skip_onboarding()?;
    crate::companion_island::refresh_visibility(&app);
    Ok(snapshot)
}

/// 启动期消费失败记录并回滚档案。
#[must_use]
pub fn apply_pending_relaunch_failure() -> Option<String> {
    let record = relaunch::consume_pending_failure()?;
    match runtime().rollback_profile() {
        Ok(true) => Some(format!(
            "上次切换到「{}」时无法自动重启，已回到原档案",
            record.target_profile_id
        )),
        Ok(false) => Some("上次切换未完成，但原档案已不存在，已保持当前档案".to_owned()),
        Err(error) => Some(format!("上次切换未完成，回滚失败：{error}")),
    }
}

/// 状态文件路径，供排查使用。
#[must_use]
pub fn state_file_display() -> String {
    store::state_file_path().display().to_string()
}
