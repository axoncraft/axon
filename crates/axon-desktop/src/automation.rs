//! 自动化任务：Cron 与记忆管理的桌面端 IPC 转发层。

use serde_json::Value;

/// 列出可见 Cron 任务。
#[tauri::command(async)]
pub fn cron_list(
    page: Option<usize>,
    page_size: Option<usize>,
    status: Option<String>,
    search: Option<String>,
) -> Result<Value, String> {
    axon_client_core::automation::cron_list(page, page_size, status, search)
}

/// 列出自动化任务产生的关联会话。
#[tauri::command(async)]
pub fn cron_sessions(
    page: Option<usize>,
    page_size: Option<usize>,
    search: Option<String>,
    job_id: Option<String>,
    filter: Option<String>,
    include_empty: Option<bool>,
) -> Result<Value, String> {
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
#[tauri::command(async)]
pub fn cron_config() -> Result<Value, String> {
    axon_client_core::automation::cron_config()
}

/// 读取单个 Cron 任务。
#[tauri::command(async)]
pub fn cron_get(job_id: String) -> Result<Value, String> {
    axon_client_core::automation::cron_get(job_id)
}

/// 读取单个 Cron 的执行历史。
#[tauri::command(async)]
pub fn cron_history(
    job_id: String,
    page: Option<usize>,
    page_size: Option<usize>,
) -> Result<Value, String> {
    axon_client_core::automation::cron_history(job_id, page, page_size)
}

/// 创建 Cron 任务。
#[tauri::command(async)]
pub fn cron_create(input: Value) -> Result<Value, String> {
    axon_client_core::automation::cron_create(input)
}

/// 更新 Cron 任务。
#[tauri::command(async)]
pub fn cron_update(job_id: String, input: Value) -> Result<Value, String> {
    axon_client_core::automation::cron_update(job_id, input)
}

/// 暂停 Cron 任务。
#[tauri::command(async)]
pub fn cron_pause(job_id: String) -> Result<Value, String> {
    axon_client_core::automation::cron_pause(job_id)
}

/// 恢复 Cron 任务。
#[tauri::command(async)]
pub fn cron_resume(job_id: String) -> Result<Value, String> {
    axon_client_core::automation::cron_resume(job_id)
}

/// 立即执行 Cron 任务。
#[tauri::command(async)]
pub fn cron_run(job_id: String) -> Result<Value, String> {
    axon_client_core::automation::cron_run(job_id)
}

/// 移除用户 Cron 任务；系统 Cron 会由网关拒绝。
#[tauri::command(async)]
pub fn cron_remove(job_id: String) -> Result<Value, String> {
    axon_client_core::automation::cron_remove(job_id)
}

/// 列出当前可见面的记忆时间轴页面。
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

/// 读取当前可见面的记忆统计；`status` 决定页签计数的口径。
#[tauri::command(async)]
pub fn memory_stats(scope: Option<String>, status: Option<String>) -> Result<Value, String> {
    axon_client_core::automation::memory_stats(scope, status)
}

/// 列出当前可见面实际存在的记忆 scope。
#[tauri::command(async)]
pub fn memory_scopes() -> Result<Value, String> {
    axon_client_core::automation::memory_scopes()
}

/// 读取单条记忆详情。
#[tauri::command(async)]
pub fn memory_get(memory_id: String) -> Result<Value, String> {
    axon_client_core::automation::memory_get(memory_id)
}

/// 创建或通过 supersedes 修改记忆；`input` 原样透传网关校验。
#[tauri::command(async)]
pub fn memory_write(input: Value) -> Result<Value, String> {
    axon_client_core::automation::memory_write(input)
}

/// 原地修订或以新卡替代目标记忆。
#[tauri::command(async)]
pub fn memory_update(memory_id: String, input: Value) -> Result<Value, String> {
    axon_client_core::automation::memory_update(memory_id, input)
}

/// 将记忆移入回收站。
#[tauri::command(async)]
pub fn memory_forget(memory_id: String) -> Result<Value, String> {
    axon_client_core::automation::memory_forget(memory_id)
}

/// 归档记忆：移出召回与时间轴，正文保留，可取消归档。
#[tauri::command(async)]
pub fn memory_archive(memory_id: String) -> Result<Value, String> {
    axon_client_core::automation::memory_archive(memory_id)
}

/// 取消归档：把归档记忆恢复为活跃记录。
#[tauri::command(async)]
pub fn memory_unarchive(memory_id: String) -> Result<Value, String> {
    axon_client_core::automation::memory_unarchive(memory_id)
}

/// 立即整理记忆索引（清理超期回收站、自然归档、强压实侧车与回补待生成向量）。
#[tauri::command(async)]
pub fn memory_consolidate() -> Result<Value, String> {
    axon_client_core::automation::memory_consolidate()
}

/// 物理删除记忆。
#[tauri::command(async)]
pub fn memory_remove(memory_id: String) -> Result<Value, String> {
    axon_client_core::automation::memory_remove(memory_id)
}
