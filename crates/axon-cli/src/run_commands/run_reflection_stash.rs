//! 反思报告正文的轮次暂存与清理。
//!
//! 反思结论一旦由子代理产出就已经付过 token，且候选去重靠「批次键 + 候选指纹」：
//! 治理队列重试同一条 payload 时若重新调模型，措辞一变指纹就变，会绕过 written 台账
//! 重复写记忆。这里把首次落盘的正文按「轮次 + 子任务」暂存，重试直接复用。

use super::{
    RunRequest,
    run_execution::now_ms,
    run_subagent_executor::{RunSubagentExecutionOutput, RunSubagentExecutionStatus},
};

/// 反思报告正文的暂存目录名（相对 `<axon-root>/data/runtime`）。
const REFLECTION_REPORT_STASH_DIR: &str = "reflection_reports";

/// 首份反思报告正文的暂存格式。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StashedReflectionReport {
    summary: String,
    stashed_at_ms: u64,
}

/// 暂存路径：按「轮次 + 子任务标签」定名，跨治理重试稳定。
///
/// 键不能用 `session_id`：同一会话有多轮；也不能用 run 窗口：它跨轮不变。轮次的稳定
/// 身份是持久化用的 assistant part id（由 invocation id 派生），同一轮重试时不变。
fn reflection_report_stash_path(
    request: &RunRequest,
    entry: &axon_agent_runtime::SubagentDelegationEntry,
) -> Option<std::path::PathBuf> {
    let root = super::run_session_store::resolved_axon_root(&request.config_path).ok()?;
    let part = super::run_session_store::run_persistence_assistant_part_id(request);
    Some(
        root.join("data")
            .join("runtime")
            .join(REFLECTION_REPORT_STASH_DIR)
            .join(format!(
                "{part}-{}.json",
                sanitize_stash_label(&entry.label)
            )),
    )
}

fn sanitize_stash_label(label: &str) -> String {
    label
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect()
}

pub(super) fn load_stashed_reflection_report(
    request: &RunRequest,
    entry: &axon_agent_runtime::SubagentDelegationEntry,
) -> Option<RunSubagentExecutionOutput> {
    let path = reflection_report_stash_path(request, entry)?;
    let body = std::fs::read_to_string(path).ok()?;
    let stash = serde_json::from_str::<StashedReflectionReport>(&body).ok()?;
    if stash.summary.trim().is_empty() {
        return None;
    }
    Some(RunSubagentExecutionOutput {
        status: RunSubagentExecutionStatus::Completed,
        summary: stash.summary,
        // 真正的写入由 `apply_reflection_report` 统一执行，子代理本身不落库。
        memory_write_count: 0,
        token_usage: None,
        model: None,
        budget_exhausted: false,
    })
}

pub(super) fn stash_reflection_report(
    request: &RunRequest,
    entry: &axon_agent_runtime::SubagentDelegationEntry,
    output: &RunSubagentExecutionOutput,
) {
    if output.status != RunSubagentExecutionStatus::Completed || output.summary.trim().is_empty() {
        return;
    }
    let Some(path) = reflection_report_stash_path(request, entry) else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(error) = std::fs::create_dir_all(parent) {
        axon_logger::warning(&format!("反思报告暂存目录创建失败: {error}"));
        return;
    }
    let stash = StashedReflectionReport {
        summary: output.summary.clone(),
        stashed_at_ms: now_ms(),
    };
    let Ok(body) = serde_json::to_string(&stash) else {
        return;
    };
    if let Err(error) = std::fs::write(&path, body) {
        axon_logger::warning(&format!("反思报告暂存失败: {error}"));
    }
}

/// 清掉本轮的全部报告暂存：反思阶段已经收口，重试不会再走到这里。
pub(super) fn clear_reflection_report_stash(request: &RunRequest) {
    let Ok(root) = super::run_session_store::resolved_axon_root(&request.config_path) else {
        return;
    };
    let directory = root
        .join("data")
        .join("runtime")
        .join(REFLECTION_REPORT_STASH_DIR);
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return;
    };
    let prefix = format!(
        "{}-",
        super::run_session_store::run_persistence_assistant_part_id(request)
    );
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
