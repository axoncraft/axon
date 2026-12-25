use serde_json::{Value, json};

use crate::gateway;

fn path(job_id: &str, suffix: &str) -> String {
    format!("/crons/{job_id}{suffix}")
}

const DEFAULT_PAGE_SIZE: usize = 20;
const MAX_JOB_PAGE_SIZE: usize = 500;
const MAX_HISTORY_PAGE_SIZE: usize = 200;

/// 列出可见 Cron 任务。
pub fn cron_list(
    page: Option<usize>,
    page_size: Option<usize>,
    status: Option<String>,
    search: Option<String>,
) -> Result<Value, String> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("page", &page.unwrap_or(1).max(1).to_string())
        .append_pair(
            "pageSize",
            &page_size
                .unwrap_or(DEFAULT_PAGE_SIZE)
                .clamp(1, MAX_JOB_PAGE_SIZE)
                .to_string(),
        )
        .append_pair("status", status.as_deref().unwrap_or_default())
        .append_pair("search", search.as_deref().unwrap_or_default())
        .finish();
    gateway::get_json(&format!("/crons?{query}"))
}

/// 列出自动化任务产生的关联会话。
pub fn cron_sessions(
    page: Option<usize>,
    page_size: Option<usize>,
    search: Option<String>,
    job_id: Option<String>,
    filter: Option<String>,
    include_empty: Option<bool>,
) -> Result<Value, String> {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("page", &page.unwrap_or(1).max(1).to_string())
        .append_pair(
            "pageSize",
            &page_size
                .unwrap_or(DEFAULT_PAGE_SIZE)
                .clamp(1, MAX_HISTORY_PAGE_SIZE)
                .to_string(),
        );
    if let Some(value) = search.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        query.append_pair("search", value);
    }
    if let Some(value) = job_id.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        query.append_pair("jobId", value);
    }
    if let Some(value) = filter.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        query.append_pair("filter", value);
    }
    if include_empty == Some(true) {
        query.append_pair("includeEmpty", "true");
    }
    gateway::get_json(&format!("/crons/sessions?{}", query.finish()))
}

/// 读取 Cron 运行配置。
pub fn cron_config() -> Result<Value, String> {
    gateway::get_json("/crons/config")
}

/// 读取单个 Cron 任务。
pub fn cron_get(job_id: String) -> Result<Value, String> {
    gateway::get_json(&path(&job_id, ""))
}

/// 读取单个 Cron 的执行历史。
pub fn cron_history(
    job_id: String,
    page: Option<usize>,
    page_size: Option<usize>,
) -> Result<Value, String> {
    let page = page.unwrap_or(1).max(1);
    let page_size = page_size
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .clamp(1, MAX_HISTORY_PAGE_SIZE);
    gateway::get_json(&format!(
        "{}?page={page}&pageSize={page_size}",
        path(&job_id, "/runs")
    ))
}

/// 创建 Cron 任务。
pub fn cron_create(input: Value) -> Result<Value, String> {
    gateway::post_json("/crons", &input)
}

/// 更新 Cron 任务。
pub fn cron_update(job_id: String, input: Value) -> Result<Value, String> {
    gateway::post_json(&path(&job_id, ""), &input)
}

/// 暂停 Cron 任务。
pub fn cron_pause(job_id: String) -> Result<Value, String> {
    gateway::post_json(&path(&job_id, "/pause"), &json!({}))
}

/// 恢复 Cron 任务。
pub fn cron_resume(job_id: String) -> Result<Value, String> {
    gateway::post_json(&path(&job_id, "/resume"), &json!({}))
}

/// 立即执行 Cron 任务。
pub fn cron_run(job_id: String) -> Result<Value, String> {
    gateway::post_json(&path(&job_id, "/run"), &json!({}))
}

/// 移除用户 Cron 任务；系统 Cron 会由网关拒绝。
pub fn cron_remove(job_id: String) -> Result<Value, String> {
    gateway::delete_json(&path(&job_id, ""))
}

/// 读取记忆时间轴或按关键词检索，不指定类型时覆盖全部类型。
pub fn memory_list(
    memory_kind: Option<String>,
    scope: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
    cursor_updated_at_ms: Option<u64>,
    cursor_memory_id: Option<String>,
    query: Option<String>,
) -> Result<Value, String> {
    let mut params = url::form_urlencoded::Serializer::new(String::new());
    let kind = memory_kind.as_deref().unwrap_or_default().trim();
    params.append_pair("memoryKind", if kind.is_empty() { "all" } else { kind });
    if let Some(text) = query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.append_pair("q", text);
    }
    if let Some(scope) = scope
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        params.append_pair("scope", scope);
    }
    params.append_pair(
        "status",
        status
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("active"),
    );
    let page_size = limit.unwrap_or(50).clamp(1, 100).to_string();
    params.append_pair("limit", &page_size);
    if let Some(value) = cursor_updated_at_ms {
        params.append_pair("cursorUpdatedAtMs", &value.to_string());
    }
    if let Some(value) = cursor_memory_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        params.append_pair("cursorMemoryId", value);
    }
    gateway::get_json(&format!("/memory?{}", params.finish()))
}

/// 读取当前可见面的记忆统计；`status` 决定页签计数的口径。
pub fn memory_stats(scope: Option<String>, status: Option<String>) -> Result<Value, String> {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    if let Some(scope) = scope
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        query.append_pair("scope", scope);
    }
    query.append_pair(
        "status",
        status
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("active"),
    );
    gateway::get_json(&format!("/memory/stats?{}", query.finish()))
}

/// 列出当前可见面实际存在的记忆 scope。
pub fn memory_scopes() -> Result<Value, String> {
    gateway::get_json("/memory/scopes")
}

/// 读取单条记忆详情。
pub fn memory_get(memory_id: String) -> Result<Value, String> {
    gateway::get_json(&format!("/memory/{memory_id}"))
}

/// 创建或通过 supersedes 修改记忆；`input` 原样透传网关校验。
pub fn memory_write(input: Value) -> Result<Value, String> {
    gateway::post_json("/memory", &input)
}

/// 原地修订或以新卡替代目标记忆。
pub fn memory_update(memory_id: String, input: Value) -> Result<Value, String> {
    if memory_id.is_empty() || !memory_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("记忆编号必须是十进制数字".to_owned());
    }
    gateway::post_json(&format!("/memory/{memory_id}"), &input)
}

/// 将记忆移入回收站。
pub fn memory_forget(memory_id: String) -> Result<Value, String> {
    gateway::post_json(&format!("/memory/{memory_id}/forget"), &json!({}))
}

/// 归档记忆：移出召回与时间轴，正文保留，可取消归档。
pub fn memory_archive(memory_id: String) -> Result<Value, String> {
    gateway::post_json(&format!("/memory/{memory_id}/archive"), &json!({}))
}

/// 取消归档：把归档记忆恢复为活跃记录。
pub fn memory_unarchive(memory_id: String) -> Result<Value, String> {
    gateway::post_json(&format!("/memory/{memory_id}/unarchive"), &json!({}))
}

/// 立即整理记忆索引（清理超期回收站、自然归档、强压实侧车与回补待生成向量）。
pub fn memory_consolidate() -> Result<Value, String> {
    gateway::post_json("/memory/consolidate", &json!({}))
}

/// 物理删除记忆。
pub fn memory_remove(memory_id: String) -> Result<Value, String> {
    gateway::delete_json(&format!("/memory/{memory_id}"))
}
