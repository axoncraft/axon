//! 内置非文件类工具执行适配。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

pub(super) use super::orchestrator_memory::{execute_memory_search, execute_memory_write};
#[cfg(test)]
pub(super) use super::orchestrator_memory::{
    memory_id_array_field, resolve_memory_search_time_range,
};
use axon_agent_runtime::{
    AgentModelMessage, AgentRuntimeNoteKind, ProviderToolCall, SearchToolRuntime,
    SessionNotesRuntime, StepPace, UpdatePlanToolRuntime,
    agent_run_search_tool_input_from_provider_args, agent_run_search_tool_receipt,
};

use serde::Deserialize;

use super::{
    ToolOrchestratorContext, ToolReceipt, completed_tool_receipt, failed_tool_input_receipt,
    failed_tool_receipt, failed_tool_receipt_from_axon_error, mark_tool_cancelled_by_user,
    tool_receipt_from_runtime,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TokenBudgetMeasurementSource {
    ProviderUsage,
    LocalEstimate,
}

#[derive(Debug, Clone)]
pub(super) struct TokenBudgetSnapshot {
    pub(super) owner_id: String,
    pub(super) rollover_limit_tokens: u64,
    pub(super) current_context_tokens: u64,
    pub(super) source: TokenBudgetMeasurementSource,
    /// 模型单步上下文消耗的滚动采样，供回执折算“大约还能跑几步”。
    pub(super) step_pace: StepPace,
}

static TOKEN_BUDGET_SNAPSHOTS: OnceLock<Mutex<HashMap<String, TokenBudgetSnapshot>>> =
    OnceLock::new();
const SESSION_STORAGE_DIRECTORY_NAME: &str = "sessions";
const GET_CONTEXT_REMAINING_INPUT_GUIDANCE: &str =
    "请使用空参数调用 builtin.get_context_remaining。";
const NEW_CONTEXT_INPUT_GUIDANCE: &str = "请仅提供可选的 reason 文本，说明当前为何适合开启新窗口。";
const NEW_CONTEXT_REQUIRES_SAVED_STATE: &str = "换窗未执行：当前窗口尚未成功写入任务便签。请先调用 builtin.notes_write_file 或 builtin.notes_append_to_file，写入 checkpoint.md（推荐 `# Task State` 10 节：当前目标、用户明确要求、已确认事实、关键决策、已完成工作、当前状态、未解决问题、关键细节、下一步、原始记录索引），严格区分已确认事实与未验证推测、原样保留路径/版本号/报错/参数/ID 等精确数据，并附带 `[id: <window_id>:<ordinal>]`、日志或文档定位以保留可追溯性；便签写入成功后，再调用 builtin.new_context。";

/// 更新当前会话的预算快照，并顺带维护步均采样。
///
/// 只在连续两次都是 Provider 实测时才产生采样：实测与本地估算混算会把中位数
/// 污染成既不代表真实步幅、也不代表估算误差的中间值。
pub(super) fn record_token_budget_snapshot(
    session_id: &str,
    owner_id: &str,
    rollover_limit_tokens: u64,
    current_context_tokens: u64,
    source: TokenBudgetMeasurementSource,
) {
    let mut snapshots = TOKEN_BUDGET_SNAPSHOTS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut step_pace = snapshots
        .get(session_id)
        .filter(|previous| previous.source == TokenBudgetMeasurementSource::ProviderUsage)
        .map_or_else(StepPace::default, |previous| previous.step_pace);
    if source == TokenBudgetMeasurementSource::ProviderUsage {
        step_pace.observe(current_context_tokens);
    }
    snapshots.insert(
        session_id.to_owned(),
        TokenBudgetSnapshot {
            owner_id: owner_id.to_owned(),
            rollover_limit_tokens,
            current_context_tokens,
            source,
            step_pace,
        },
    );
}

pub(super) fn clear_token_budget_snapshot(session_id: &str, owner_id: &str) {
    let Some(snapshots) = TOKEN_BUDGET_SNAPSHOTS.get() else {
        return;
    };
    let mut snapshots = snapshots
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if snapshots
        .get(session_id)
        .is_some_and(|snapshot| snapshot.owner_id == owner_id)
    {
        snapshots.remove(session_id);
    }
}
pub(super) fn execute_search(
    tool_call: &ProviderToolCall,
    context: &ToolOrchestratorContext,
) -> ToolReceipt {
    let canonical_input = tool_call.canonical_input();
    let mut input =
        match agent_run_search_tool_input_from_provider_args(&context.cwd, &canonical_input) {
            Ok(input) => input,
            Err(message) => return failed_tool_input_receipt(tool_call, message),
        };
    input.snapshot_session = Some(context.workspace_files.clone());
    input.cancel_token = context.search_cancel_token();
    match SearchToolRuntime.execute(input) {
        Ok(receipt) => {
            let mut tool_receipt =
                tool_receipt_from_runtime(agent_run_search_tool_receipt(tool_call, &receipt));
            if context.tool_cancelled_by_user() {
                mark_tool_cancelled_by_user(&mut tool_receipt, "本次检索");
            }
            tool_receipt
        }
        Err(error) => failed_tool_receipt_from_axon_error(tool_call, error),
    }
}

pub(super) fn execute_update_plan(tool_call: &ProviderToolCall) -> ToolReceipt {
    let Some(value) = tool_call.input.as_json() else {
        return failed_tool_input_receipt(tool_call, "update_plan 参数必须是 JSON");
    };
    match UpdatePlanToolRuntime.execute(value) {
        Ok(receipt) => {
            let summary = format!(
                "计划已更新：{}/{} 步完成",
                receipt.completed_steps, receipt.total_steps
            );
            match serde_json::to_value(receipt) {
                Ok(metadata) => completed_tool_receipt(tool_call, summary, Some(metadata), false),
                Err(error) => {
                    failed_tool_receipt(tool_call, format!("update_plan 回执序列化失败：{error}"))
                }
            }
        }
        Err(error) => failed_tool_receipt_from_axon_error(tool_call, error),
    }
}

pub(super) fn execute_get_context_remaining(
    tool_call: &ProviderToolCall,
    context: &ToolOrchestratorContext,
) -> ToolReceipt {
    if let Err(message) = parse_tool_input::<GetContextRemainingInput>(
        tool_call,
        GET_CONTEXT_REMAINING_INPUT_GUIDANCE,
    ) {
        return failed_tool_input_receipt(tool_call, message);
    }
    let Some(snapshot) = TOKEN_BUDGET_SNAPSHOTS.get().and_then(|snapshots| {
        snapshots
            .lock()
            .ok()
            .and_then(|snapshots| snapshots.get(&context.session_id).cloned())
    }) else {
        return failed_tool_receipt(
            tool_call,
            "当前记忆窗口预算尚未初始化，请在下一次模型响应后重试。",
        );
    };
    let tokens_left = snapshot
        .rollover_limit_tokens
        .saturating_sub(snapshot.current_context_tokens);
    let (source_label, source_code, estimated) = match snapshot.source {
        TokenBudgetMeasurementSource::ProviderUsage => ("Provider 实测", "provider_usage", false),
        TokenBudgetMeasurementSource::LocalEstimate => ("本地估算", "local_estimate", true),
    };
    let tokens_per_step = snapshot.step_pace.tokens_per_step();
    let steps_left = tokens_per_step
        .filter(|step| *step > 0)
        .map(|step| tokens_left / step);
    let pace_summary = match (tokens_per_step, steps_left) {
        (Some(step), Some(steps)) => format!(
            "，按最近 {} 步实测平均（约 {step} tokens/步）大约还能跑 {steps} 步",
            snapshot.step_pace.sample_count()
        ),
        _ => "（步均样本不足，暂不折算步数）".to_owned(),
    };
    completed_tool_receipt(
        tool_call,
        format!(
            "当前记忆窗口距离自动换窗还剩 {tokens_left} tokens{pace_summary}（{source_label}）。"
        ),
        Some(serde_json::json!({
            "tokensLeft": tokens_left,
            "tokensPerStep": tokens_per_step,
            "stepsLeft": steps_left,
            "stepSamples": snapshot.step_pace.sample_count(),
            "source": source_code,
            "estimated": estimated,
            "scope": "rollover_limit",
        })),
        false,
    )
}

pub(super) fn execute_new_context(
    tool_call: &ProviderToolCall,
    context: &ToolOrchestratorContext,
) -> ToolReceipt {
    let input = match parse_tool_input::<NewContextInput>(tool_call, NEW_CONTEXT_INPUT_GUIDANCE) {
        Ok(input) => input,
        Err(message) => return failed_tool_input_receipt(tool_call, message),
    };
    let session_dir = match current_session_directory(context) {
        Ok(session_dir) => session_dir,
        Err(message) => return failed_tool_receipt(tool_call, message),
    };
    if SessionNotesRuntime::ensure_current_window_state_saved(&session_dir).is_err() {
        return failed_tool_receipt(tool_call, NEW_CONTEXT_REQUIRES_SAVED_STATE);
    }
    let reason = input
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("当前阶段已具备换窗条件");
    let marker = AgentModelMessage::runtime_note(
        AgentRuntimeNoteKind::ContextRolloverRequest,
        format!("{reason}。请在当前工具边界完成后开启新的记忆窗口。"),
    );
    completed_tool_receipt(
        tool_call,
        "换窗请求已记录。当前工具边界完成后会保存旧窗口，并从已记录的目标、事实、未决事项和下一步动作继续。",
        Some(serde_json::json!({
            "contextRolloverRequested": true,
            "modelMessages": [marker],
        })),
        false,
    )
}

pub(super) fn current_session_directory(
    context: &ToolOrchestratorContext,
) -> Result<PathBuf, String> {
    session_directory_for_session_id(context, &context.session_id)
}

pub(super) fn session_directory_for_session_id(
    context: &ToolOrchestratorContext,
    session_id: &str,
) -> Result<PathBuf, String> {
    let config_path = context
        .config_path
        .as_deref()
        .ok_or_else(|| "当前会话记录尚未就绪，请稍后重试。".to_owned())?;
    crate::run_commands::resolved_axon_root(config_path)
        .map(|root| root.join(SESSION_STORAGE_DIRECTORY_NAME).join(session_id))
        .map_err(|error| format!("当前会话记录暂时不可用，请稍后重试：{error}"))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetContextRemainingInput {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewContextInput {
    #[serde(default)]
    reason: Option<String>,
}

fn parse_tool_input<T>(tool_call: &ProviderToolCall, retry_guidance: &str) -> Result<T, String>
where
    T: for<'de> Deserialize<'de>,
{
    let Some(value) = tool_call.input.as_json() else {
        return Err(format!(
            "本次调用内容无法读取，工具尚未执行。{retry_guidance}"
        ));
    };
    serde_json::from_value(value.clone()).map_err(|_| {
        format!("本次调用内容不完整或包含不支持的内容，工具尚未执行。{retry_guidance}")
    })
}

#[cfg(test)]
#[path = "orchestrator_builtin_tests.rs"]
mod tests;

/// 两个测试模块共用的上下文构造与拒绝文案判定。
#[cfg(test)]
#[path = "orchestrator_test_support.rs"]
mod test_support;

/// `intent` 展示契约的执行侧接受性单独成文件：它跨越所有带 intent 的工具，
/// 与 orchestrator_builtin_tests 的解析细节用例不属于同一职责。
#[cfg(test)]
#[path = "orchestrator_intent_tests.rs"]
mod intent_tests;

pub(super) use super::orchestrator_turn_trace::execute_turn_trace;
