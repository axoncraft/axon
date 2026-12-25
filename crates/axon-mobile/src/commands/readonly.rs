//! 目标看板、记忆与用量统计的移动端只读 IPC 转发层。

use serde_json::Value;

use crate::android_tls;

/// 列出远端可见目标。
///
/// # Errors
///
/// 网关不可达或响应非法时返回中文原因。
#[tauri::command(async)]
pub fn goal_list(limit: Option<u32>, workspace_id: Option<String>) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::goals::goal_list(limit, workspace_id)
}

/// 读取单个目标详情。
///
/// # Errors
///
/// 标识非法、目标不存在或网关不可达时返回中文原因。
#[tauri::command(async)]
pub fn goal_get(goal_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::goals::goal_get(goal_id)
}

/// 列出远端记忆条目。
///
/// # Errors
///
/// 网关不可达或响应非法时返回中文原因。
#[tauri::command(async)]
pub fn memory_list(
    memory_kind: Option<String>,
    scope: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
    cursor_updated_at_ms: Option<u64>,
    cursor_memory_id: Option<String>,
    query: Option<String>,
) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::memory_list(
        memory_kind,
        scope,
        status,
        limit,
        cursor_updated_at_ms,
        cursor_memory_id,
        query,
    )
}

/// 原地修订或以新卡替代目标记忆。
///
/// # Errors
///
/// 网关不可达或写入失败时返回中文原因。
#[tauri::command(async)]
pub fn memory_update(memory_id: String, input: Value) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::memory_update(memory_id, input)
}

/// 读取远端记忆统计。
///
/// # Errors
///
/// 网关不可达或响应非法时返回中文原因。
#[tauri::command(async)]
pub fn memory_stats(scope: Option<String>, status: Option<String>) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::memory_stats(scope, status)
}

/// 列出远端记忆作用域清单。
///
/// # Errors
///
/// 网关不可达或响应非法时返回中文原因。
#[tauri::command(async)]
pub fn memory_scopes() -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::memory_scopes()
}

/// 读取远端用量大盘概览。
///
/// # Errors
///
/// 网关不可达或响应非法时返回中文原因。
#[tauri::command(async)]
pub fn usage_overview(
    period: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    source: Option<String>,
) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::usage::usage_overview(period, provider, model, source)
}

/// 读取远端实时滑窗吞吐读数。
///
/// # Errors
///
/// 网关不可达或响应非法时返回中文原因。
#[tauri::command(async)]
pub fn usage_realtime(window: Option<String>) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::usage::usage_realtime(window)
}
