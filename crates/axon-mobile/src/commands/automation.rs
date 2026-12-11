//! 移动端自动化任务（Cron）IPC 转发层（经网关读写远端定时任务）。

use serde_json::Value;

use crate::android_tls;

/// 列出可见 Cron 任务。
///
/// # Errors
///
/// 网关不可达或认证失败时返回中文错误。
#[tauri::command(async)]
pub fn cron_list(
    page: Option<usize>,
    page_size: Option<usize>,
    status: Option<String>,
    search: Option<String>,
) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::cron_list(page, page_size, status, search)
}

/// 列出自动化任务产生的关联会话。
///
/// # Errors
///
/// 网关不可达或认证失败时返回中文错误。
#[tauri::command(async)]
pub fn cron_sessions(
    page: Option<usize>,
    page_size: Option<usize>,
    search: Option<String>,
    job_id: Option<String>,
    filter: Option<String>,
    include_empty: Option<bool>,
) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::cron_sessions(
        page,
        page_size,
        search,
        job_id,
        filter,
        include_empty,
    )
}

/// 读取 Cron 运行配置。
///
/// # Errors
///
/// 网关不可达或认证失败时返回中文错误。
#[tauri::command(async)]
pub fn cron_config() -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::cron_config()
}

/// 读取单个 Cron 的执行历史。
///
/// # Errors
///
/// 网关不可达或认证失败时返回中文错误。
#[tauri::command(async)]
pub fn cron_history(
    job_id: String,
    page: Option<usize>,
    page_size: Option<usize>,
) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::cron_history(job_id, page, page_size)
}

/// 创建 Cron 任务。
///
/// # Errors
///
/// 参数不合法或网关写入失败时返回中文错误。
#[tauri::command(async)]
pub fn cron_create(input: Value) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::cron_create(input)
}

/// 更新 Cron 任务。
///
/// # Errors
///
/// 参数不合法或网关写入失败时返回中文错误。
#[tauri::command(async)]
pub fn cron_update(job_id: String, input: Value) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::cron_update(job_id, input)
}

/// 暂停 Cron 任务。
///
/// # Errors
///
/// 网关操作失败时返回中文错误。
#[tauri::command(async)]
pub fn cron_pause(job_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::cron_pause(job_id)
}

/// 恢复 Cron 任务。
///
/// # Errors
///
/// 网关操作失败时返回中文错误。
#[tauri::command(async)]
pub fn cron_resume(job_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::cron_resume(job_id)
}

/// 立即执行 Cron 任务。
///
/// # Errors
///
/// 网关操作失败时返回中文错误。
#[tauri::command(async)]
pub fn cron_run(job_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::cron_run(job_id)
}

/// 移除用户 Cron 任务；系统 Cron 会由网关拒绝。
///
/// # Errors
///
/// 网关操作失败时返回中文错误。
#[tauri::command(async)]
pub fn cron_remove(job_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::cron_remove(job_id)
}
