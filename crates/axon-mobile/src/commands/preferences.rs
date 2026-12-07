//! 移动端外观、通知与视图记忆偏好 IPC 命令。
//!
//! 沿用 `@axon/ui-core` 约定的 `desktop_*` 偏好命令名，底层读写共享的
//! `axon_client_core::connection::runtime()` 与 `axon_client_core::state`，
//! 使双端主题同步（纸白 / 黑曜石）与「上次看到哪」零重复实现。

use axon_client_core::connection::Runtime;
use axon_client_core::state::{DesktopState, load_state, save_state};
use serde::{Deserialize, Serialize};

/// 默认浅色主题：纸白。
pub const THEME_PAPER: &str = "paper";
/// 暗色主题：黑曜石。
pub const THEME_OBSIDIAN: &str = "obsidian";

/// 归一化主题标识；非法或未知取值一律回落至纸白。
#[must_use]
pub fn normalize_theme(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        THEME_OBSIDIAN => THEME_OBSIDIAN.to_owned(),
        _ => THEME_PAPER.to_owned(),
    }
}

fn theme_of(state: &DesktopState) -> String {
    state
        .theme
        .as_deref()
        .map_or_else(|| THEME_PAPER.to_owned(), normalize_theme)
}

/// 客户端外观与视图偏好快照（与 `@axon/ui-core` 的 `DesktopPreferences` 同构）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientPreferencesDto {
    /// 是否允许系统通知。
    pub notifications_enabled: bool,
    /// 界面主题标识（`paper` 或 `obsidian`）。
    pub theme: String,
    /// 导航侧栏折叠偏好（平板宽屏使用）。
    pub sidebar_collapsed: Option<bool>,
    /// 最近选择的对话模型名称。
    pub composer_model: Option<String>,
    /// 最近选择的推理强度。
    pub composer_reasoning_effort: Option<String>,
    /// 上次打开的工作区路径。
    pub last_workspace_dir: Option<String>,
    /// 上次打开的会话标识。
    pub last_session_id: Option<String>,
    /// 已展开的工作区标识清单。
    pub expanded_workspace_ids: Vec<String>,
}

fn snapshot(state: &DesktopState, runtime: &Runtime) -> ClientPreferencesDto {
    let client = runtime.document().client;
    ClientPreferencesDto {
        notifications_enabled: state.notifications_enabled,
        theme: theme_of(state),
        sidebar_collapsed: runtime.sidebar_collapsed(),
        composer_model: runtime.composer_model(),
        composer_reasoning_effort: runtime.composer_reasoning_effort(),
        last_workspace_dir: client.last_workspace_dir,
        last_session_id: client.last_session_id,
        expanded_workspace_ids: client.expanded_workspace_ids,
    }
}

/// 读取移动端偏好快照。
///
/// # Errors
///
/// 当前实现不会失败；保留 `Result` 与 `@axon/ui-core` 统一契约对齐。
#[tauri::command(async)]
pub fn desktop_preferences() -> Result<ClientPreferencesDto, String> {
    let state = load_state();
    Ok(snapshot(&state, axon_client_core::connection::runtime()))
}

/// 切换界面主题（纸白 / 黑曜石）。
///
/// # Errors
///
/// 状态只读或写盘失败时返回中文原因。
#[tauri::command(async)]
pub fn desktop_set_theme(theme: String) -> Result<ClientPreferencesDto, String> {
    let normalized = normalize_theme(&theme);
    let runtime = axon_client_core::connection::runtime();
    let mut state = load_state();
    state.theme = if normalized == THEME_PAPER {
        None
    } else {
        Some(normalized)
    };
    save_state(&state)?;
    Ok(snapshot(&state, runtime))
}

/// 更新移动端通知总开关。
///
/// # Errors
///
/// 状态只读或写盘失败时返回中文原因。
#[tauri::command(async)]
pub fn desktop_set_notifications(enabled: bool) -> Result<ClientPreferencesDto, String> {
    let runtime = axon_client_core::connection::runtime();
    let mut state = load_state();
    state.notifications_enabled = enabled;
    save_state(&state)?;
    crate::background_push::sync_android_policy(if enabled {
        "notifications_enabled"
    } else {
        "notifications_disabled"
    });
    Ok(snapshot(&state, runtime))
}

/// 持久化导航栏折叠偏好（供平板宽屏模式使用）。
///
/// # Errors
///
/// 状态只读或写盘失败时返回中文原因。
#[tauri::command(async)]
pub fn desktop_set_sidebar_collapsed(collapsed: bool) -> Result<ClientPreferencesDto, String> {
    let runtime = axon_client_core::connection::runtime();
    runtime.set_sidebar_collapsed(collapsed)?;
    Ok(snapshot(&load_state(), runtime))
}

/// 持久化最近选择的模型名称。
///
/// # Errors
///
/// 状态只读或写盘失败时返回中文原因。
#[tauri::command(async)]
pub fn desktop_set_composer_model(model: String) -> Result<ClientPreferencesDto, String> {
    let runtime = axon_client_core::connection::runtime();
    runtime.set_composer_model(Some(&model))?;
    Ok(snapshot(&load_state(), runtime))
}

/// 持久化最近选择的推理强度。
///
/// # Errors
///
/// 状态只读或写盘失败时返回中文原因。
#[tauri::command(async)]
pub fn desktop_set_composer_reasoning_effort(
    effort: String,
) -> Result<ClientPreferencesDto, String> {
    let runtime = axon_client_core::connection::runtime();
    runtime.set_composer_reasoning_effort(Some(&effort))?;
    Ok(snapshot(&load_state(), runtime))
}

/// 记录「上次看到哪」（工作区、会话与展开清单）。
///
/// # Errors
///
/// 状态只读或写盘失败时返回中文原因。
#[tauri::command(async)]
pub fn desktop_remember_view(
    workspace_dir: Option<String>,
    session_id: Option<String>,
    expanded_workspace_ids: Option<Vec<String>>,
) -> Result<ClientPreferencesDto, String> {
    let runtime = axon_client_core::connection::runtime();
    runtime.update_document(|document| {
        if let Some(workspace_dir) = workspace_dir {
            let trimmed = workspace_dir.trim().to_owned();
            document.client.last_workspace_dir = (!trimmed.is_empty()).then_some(trimmed);
        }
        if let Some(session_id) = session_id {
            let trimmed = session_id.trim().to_owned();
            document.client.last_session_id = (!trimmed.is_empty()).then_some(trimmed);
        }
        if let Some(expanded) = expanded_workspace_ids {
            document.client.expanded_workspace_ids = expanded
                .into_iter()
                .map(|id| id.trim().to_owned())
                .filter(|id| !id.is_empty())
                .collect();
        }
        Ok(())
    })?;
    Ok(snapshot(&load_state(), runtime))
}

#[cfg(test)]
mod tests {
    use super::{THEME_OBSIDIAN, THEME_PAPER, normalize_theme};

    #[test]
    fn theme_normalization_accepts_only_paper_and_obsidian() {
        assert_eq!(normalize_theme("obsidian"), THEME_OBSIDIAN);
        assert_eq!(normalize_theme(" OBSIDIAN "), THEME_OBSIDIAN);
        assert_eq!(normalize_theme("paper"), THEME_PAPER);
        assert_eq!(normalize_theme("unknown"), THEME_PAPER);
        assert_eq!(normalize_theme(""), THEME_PAPER);
    }
}
