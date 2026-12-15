//! 桌面端更新 Tauri IPC 命令、调试桥分派、后台巡检与就绪提醒。

use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt as _;

use crate::release_assets::is_managed_install;

use super::{
    CHECK_INTERVAL, DesktopUpdateSnapshot, INITIAL_CHECK_DELAY, MAX_CHECK_BACKOFF,
    RestartReadinessDto, shared,
};

/// 挂载应用句柄并启动后台定时巡检调度器。
pub fn init(app: AppHandle) {
    let updater = shared();
    updater.bind_app(app);
    if updater.scheduler_started.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(INITIAL_CHECK_DELAY);
        let mut delay = CHECK_INTERVAL;
        loop {
            let (_result, check_failed) = shared().check_internal(false);
            delay = if check_failed {
                (delay * 2).min(MAX_CHECK_BACKOFF)
            } else {
                CHECK_INTERVAL
            };
            std::thread::sleep(jittered_duration(delay));
        }
    });
}

fn jittered_duration(base: Duration) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    // -15% .. +15% 抖动，避免客户端同秒集中请求 GitHub。
    let ratio = 0.85 + ((nanos % 300) as f64 / 1000.0);
    Duration::from_secs_f64((base.as_secs_f64() * ratio).max(60.0))
}

/// 当主窗口未聚焦且开启了桌面通知时发送一次新版本就绪桌面通知。
pub(super) fn notify_ready_if_unfocused(app: &AppHandle, target_version: &str) {
    if !crate::desktop_shell::notifications_enabled() {
        return;
    }
    let focused = app
        .get_webview_window("main")
        .and_then(|win| win.is_focused().ok())
        .unwrap_or(true);
    if focused {
        return;
    }
    let title = "Axon 新版本已就绪".to_owned();
    let body = format!("版本 {target_version} 已下载完成，点击前往重启更新");
    // 开启桌面灵动岛时由灵动岛接管新版本提醒，点击卡片直达「设置 › 关于」。
    if crate::companion_island::deliver_notification(
        app,
        crate::companion_island::IslandNotificationInput {
            kind: "update".to_owned(),
            tone: "info".to_owned(),
            title: title.clone(),
            body: body.clone(),
            session_id: None,
            action: Some("open_settings".to_owned()),
            settings_section: Some("about".to_owned()),
            silent: false,
        },
    ) {
        return;
    }
    let _ = app
        .notification()
        .builder()
        .title(title)
        .body(format!(
            "版本 {target_version} 已下载完成，点击托盘或侧栏即可重启更新"
        ))
        .show();
}

/// 探测重启前本机 Daemon 与活跃任务状态。
#[must_use]
pub fn inspect_restart_readiness() -> RestartReadinessDto {
    let managed_install = is_managed_install();
    match crate::system_info::system_info() {
        Ok(info) => {
            let processing = info
                .daemon_health
                .as_ref()
                .map(|h| h.interactions_processing)
                .unwrap_or(0);
            let pending = info
                .daemon_health
                .as_ref()
                .map(|h| h.interactions_pending)
                .unwrap_or(0);
            RestartReadinessDto {
                active_tasks: processing > 0 || pending > 0,
                interactions_processing: processing,
                interactions_pending: pending,
                daemon_running: info.daemon_running,
                managed_install,
            }
        }
        Err(_) => RestartReadinessDto {
            active_tasks: false,
            interactions_processing: 0,
            interactions_pending: 0,
            daemon_running: false,
            managed_install,
        },
    }
}

/// Tauri IPC：读取当前桌面端更新状态快照。
#[tauri::command]
pub fn desktop_update_state() -> DesktopUpdateSnapshot {
    shared().snapshot()
}

/// Tauri IPC：触发一次更新检查（卸载至阻塞池）。
#[tauri::command]
pub async fn desktop_update_check(manual: Option<bool>) -> Result<DesktopUpdateSnapshot, String> {
    let manual = manual.unwrap_or(true);
    tauri::async_runtime::spawn_blocking(move || shared().check(manual))
        .await
        .map_err(|error| format!("检测更新任务异常：{error}"))
}

/// Tauri IPC：后台下载并预装已检出的版本。
#[tauri::command]
pub fn desktop_update_download(version: String) -> Result<DesktopUpdateSnapshot, String> {
    shared().start_download(&version)
}

/// Tauri IPC：取消正在进行的下载（保留断点）。
#[tauri::command]
pub fn desktop_update_cancel() -> DesktopUpdateSnapshot {
    shared().cancel_download()
}

/// Tauri IPC：重启前探测活跃任务状态（卸载至阻塞池）。
#[tauri::command]
pub async fn desktop_update_inspect_restart() -> Result<RestartReadinessDto, String> {
    tauri::async_runtime::spawn_blocking(inspect_restart_readiness)
        .await
        .map_err(|error| format!("探查活跃任务状态异常：{error}"))
}

/// Tauri IPC：切换版本树、重启 Daemon 并拉起新版桌面端（卸载至阻塞池）。
#[tauri::command]
pub async fn desktop_update_install(
    app: AppHandle,
    version: String,
    force_stop_active: bool,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        shared().install(Some(app), &version, force_stop_active)
    })
    .await
    .map_err(|error| format!("安装更新任务异常：{error}"))?
}

/// 浏览器调试桥命令分派。
pub(crate) fn dispatch_dev_command(
    command: &str,
    args: &serde_json::Value,
) -> Option<Result<serde_json::Value, String>> {
    match command {
        "desktop_update_state" => {
            Some(serde_json::to_value(desktop_update_state()).map_err(|e| e.to_string()))
        }
        "desktop_update_check" => {
            let manual = args.get("manual").and_then(serde_json::Value::as_bool);
            Some(
                serde_json::to_value(shared().check(manual.unwrap_or(true)))
                    .map_err(|e| e.to_string()),
            )
        }
        "desktop_update_download" => {
            let version = args
                .get("version")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Some(
                desktop_update_download(version)
                    .and_then(|snap| serde_json::to_value(snap).map_err(|e| e.to_string())),
            )
        }
        "desktop_update_cancel" => {
            Some(serde_json::to_value(desktop_update_cancel()).map_err(|e| e.to_string()))
        }
        "desktop_update_inspect_restart" => {
            Some(serde_json::to_value(inspect_restart_readiness()).map_err(|e| e.to_string()))
        }
        "desktop_update_install" => {
            let version = args
                .get("version")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let force = args
                .get("forceStopActive")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            Some(
                shared()
                    .install(None, &version, force)
                    .map(|()| serde_json::Value::Null),
            )
        }
        _ => None,
    }
}
