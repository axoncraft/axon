//! 内置非文件类工具执行适配。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use super::orchestrator_memory::string_list_field;
use axon_agent_runtime::{
    AgentModelMessage, AgentRuntimeNoteKind, MEMORY_SEARCH_DEFAULT_LIMIT,
    MEMORY_SEARCH_MAX_TOKENS_FIELD, MEMORY_WRITE_TOOL_ANTI_PATTERN_FIELD,
    MEMORY_WRITE_TOOL_BODY_FIELD, MEMORY_WRITE_TOOL_EVIDENCE_FIELD, MEMORY_WRITE_TOOL_KIND_FIELD,
    MEMORY_WRITE_TOOL_KINDS, MEMORY_WRITE_TOOL_SUMMARY_FIELD,
    MEMORY_WRITE_TOOL_SUPERSEDES_IDS_FIELD, MEMORY_WRITE_TOOL_TAGS_FIELD,
    MEMORY_WRITE_TOOL_TITLE_FIELD, MEMORY_WRITE_TOOL_TRIGGER_CUE_FIELD, ProviderToolCall,
    SearchToolRuntime, SessionNotesRuntime, StepPace, UpdatePlanToolRuntime,
    agent_run_search_tool_input_from_provider_args, agent_run_search_tool_receipt,
};

use serde::Deserialize;

use crate::run_commands::{AgentMemorySearchInput, AgentMemoryWriteInput};

use super::orchestrator_memory_write_telemetry::{
    MemoryWriteObservation, classify_write_error, parse_similarity_bp, record_write_observation,
};

use super::{
    ToolOrchestratorContext, ToolReceipt, completed_tool_receipt, failed_tool_input_receipt,
    failed_tool_receipt, failed_tool_receipt_from_axon_error, mark_tool_cancelled_by_user, now_ms,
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

pub(super) fn execute_memory_search(
    tool_call: &ProviderToolCall,
    context: &ToolOrchestratorContext,
) -> ToolReceipt {
    let Some(config_path) = context.config_path.as_deref() else {
        return failed_tool_receipt(tool_call, "builtin.memory_search 缺少本地配置路径");
    };
    let value = match tool_call.input.as_json() {
        Some(value) => value,
        None => {
            return failed_tool_input_receipt(tool_call, "builtin.memory_search 参数必须是 JSON");
        }
    };
    let Some(query) = value
        .get("query")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|query| !query.is_empty())
    else {
        return failed_tool_input_receipt(
            tool_call,
            "builtin.memory_search query 必须是非空字符串",
        );
    };
    let limit = match value.get("limit") {
        None => MEMORY_SEARCH_DEFAULT_LIMIT,
        Some(value) => {
            let Some(limit) = value
                .as_u64()
                .and_then(|value| usize::try_from(value).ok())
                .filter(|limit| *limit > 0)
            else {
                return failed_tool_input_receipt(
                    tool_call,
                    "builtin.memory_search limit 必须是正整数",
                );
            };
            limit
        }
    };

    let time_range = match resolve_memory_search_time_range(value, query) {
        Ok(range) => range,
        Err(message) => return failed_tool_input_receipt(tool_call, message),
    };

    let max_tokens = match value.get(MEMORY_SEARCH_MAX_TOKENS_FIELD) {
        None | Some(serde_json::Value::Null) => None,
        Some(raw) => match raw
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .filter(|v| *v >= 64)
        {
            Some(v) => Some(v),
            None => {
                return failed_tool_input_receipt(
                    tool_call,
                    "builtin.memory_search max_tokens 必须是 >= 64 的整数",
                );
            }
        },
    };

    let search_timeout = std::time::Duration::from_millis(1_500).min(context.timeout);
    match context.memory_write_runtime.search_with_budget(
        AgentMemorySearchInput {
            config_path,
            cwd: &context.cwd,
            query,
            limit,
            now_ms: now_ms(),
            timeout: search_timeout,
            is_root_agent: context.current_agent_path.is_root(),
            time_range,
        },
        max_tokens,
    ) {
        Ok(summary) => completed_tool_receipt(tool_call, summary, None, false),
        Err(message) => failed_tool_receipt(tool_call, message),
    }
}

/// 解析 memory_search 的最终时间窗：显式字段优先，未给时按查询文本推断相对时间。
///
/// 相对时间推断的唯一实现在 `axon_agent_runtime::MemoryToolDispatcher`，
/// 这里只负责把两条来源按优先级串起来，禁止在本文件再写一份解析器。
fn resolve_memory_search_time_range(
    value: &serde_json::Value,
    query: &str,
) -> Result<Option<(i64, i64)>, &'static str> {
    match memory_search_time_range(value)? {
        Some(range) => Ok(Some(range)),
        None => Ok(axon_agent_runtime::MemoryToolDispatcher::infer_time_range_from_query(query)),
    }
}

/// 解析 memory_search 的**显式**可选时间窗；两端必须成对出现且起点不晚于终点。
fn memory_search_time_range(value: &serde_json::Value) -> Result<Option<(i64, i64)>, &'static str> {
    let read = |field: &str| match value.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(raw) => raw
            .as_i64()
            .map(Some)
            .ok_or("memory_search 时间窗必须是整数毫秒时间戳"),
    };
    let since = read(axon_agent_runtime::MEMORY_SEARCH_SINCE_FIELD)?;
    let until = read(axon_agent_runtime::MEMORY_SEARCH_UNTIL_FIELD)?;
    match (since, until) {
        (None, None) => Ok(None),
        (Some(start), Some(end)) if start <= end => Ok(Some((start, end))),
        (Some(_), Some(_)) => Err("memory_search 时间窗起点不得晚于终点"),
        _ => Err("memory_search 时间窗必须同时给出 since_ms 与 until_ms"),
    }
}

pub(super) fn execute_memory_write(
    tool_call: &ProviderToolCall,
    context: &ToolOrchestratorContext,
) -> ToolReceipt {
    let write_started = std::time::Instant::now();
    let Some(config_path) = context.config_path.as_deref() else {
        return failed_tool_receipt(tool_call, "builtin.memory_write 缺少本地配置路径");
    };
    let value = match tool_call.input.as_json() {
        Some(value) => value,
        None => {
            return failed_tool_input_receipt(tool_call, "builtin.memory_write 参数必须是 JSON");
        }
    };
    let Some(kind) = value
        .get(MEMORY_WRITE_TOOL_KIND_FIELD)
        .and_then(serde_json::Value::as_str)
        .filter(|kind| MEMORY_WRITE_TOOL_KINDS.contains(kind))
    else {
        return failed_tool_input_receipt(
            tool_call,
            "builtin.memory_write kind 必须是 profile、preference、experience、knowledge 或 procedure",
        );
    };
    let Some(summary) = value
        .get(MEMORY_WRITE_TOOL_SUMMARY_FIELD)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|summary| !summary.is_empty())
    else {
        return failed_tool_input_receipt(
            tool_call,
            "builtin.memory_write summary 必须是非空字符串",
        );
    };
    let Some(evidence) = value
        .get(MEMORY_WRITE_TOOL_EVIDENCE_FIELD)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|evidence| !evidence.is_empty())
    else {
        return failed_tool_input_receipt(
            tool_call,
            "builtin.memory_write evidence 必须是非空字符串",
        );
    };
    let supersedes_memory_ids =
        match memory_id_array_field(value, MEMORY_WRITE_TOOL_SUPERSEDES_IDS_FIELD) {
            Ok(memory_ids) => memory_ids,
            Err(message) => return failed_tool_input_receipt(tool_call, message),
        };

    let tags = string_list_field(value, MEMORY_WRITE_TOOL_TAGS_FIELD).unwrap_or_default();
    let title = value
        .get(MEMORY_WRITE_TOOL_TITLE_FIELD)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let trigger_cue = value
        .get(MEMORY_WRITE_TOOL_TRIGGER_CUE_FIELD)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let anti_pattern = value
        .get(MEMORY_WRITE_TOOL_ANTI_PATTERN_FIELD)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let body = value
        .get(MEMORY_WRITE_TOOL_BODY_FIELD)
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);
    let revise_in_place = value
        .get("revise_in_place")
        .or_else(|| value.get("reviseInPlace"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let palace_anchor = value
        .get(axon_agent_runtime::MEMORY_WRITE_TOOL_PALACE_ANCHOR_FIELD)
        .or_else(|| value.get("palaceAnchor"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let depends_on = string_list_field(
        value,
        axon_agent_runtime::MEMORY_WRITE_TOOL_DEPENDS_ON_FIELD,
    )
    .unwrap_or_default();
    let caused_by = string_list_field(value, axon_agent_runtime::MEMORY_WRITE_TOOL_CAUSED_BY_FIELD)
        .unwrap_or_default();
    let derived_from = string_list_field(
        value,
        axon_agent_runtime::MEMORY_WRITE_TOOL_DERIVED_FROM_FIELD,
    )
    .unwrap_or_default();
    let write_observation = MemoryWriteObservation::new(
        config_path,
        write_started,
        kind,
        summary,
        title.as_deref(),
        trigger_cue.as_deref(),
        anti_pattern.as_deref(),
        &tags,
    );
    if write_observation.summary_tokens > axon_memory::MEMORY_SUMMARY_MAX_TOKENS {
        record_write_observation(
            &write_observation,
            "rejected_validation",
            false,
            0,
            0,
            "unknown",
        );
        return failed_tool_input_receipt(
            tool_call,
            format!(
                "builtin.memory_write summary 约 {} tokens，超过 {}；请压进 {} 内，细节写 body",
                write_observation.summary_tokens,
                axon_memory::MEMORY_SUMMARY_MAX_TOKENS,
                axon_memory::MEMORY_SUMMARY_MAX_TOKENS
            ),
        );
    }

    match context.memory_write_runtime.trigger_with_options_ext(
        AgentMemoryWriteInput {
            config_path,
            cwd: &context.cwd,
            session_id: context.memory_session_key(),
            cell_id: context.cell_id,
            kind,
            summary,
            evidence,
            supersedes_memory_ids: &supersedes_memory_ids,
            now_ms: now_ms(),
            is_root_agent: context.current_agent_path.is_root(),
        },
        title,
        trigger_cue,
        anti_pattern,
        tags,
        body,
        revise_in_place,
        palace_anchor,
        &depends_on,
        &caused_by,
        &derived_from,
    ) {
        Ok(report) => {
            let memory_id = report.memory_id.map(|id| id.0.to_string());
            let status = if report.record.is_some() {
                if report.merged_existing {
                    "已合并既有 Memory"
                } else {
                    "已写入 Memory"
                }
            } else {
                "Memory 未通过准入"
            };
            let mut payload = serde_json::json!({
                "kind": "memory_write",
                "memoryId": memory_id,
                "uri": report.uri,
                "cardPath": report.card_path,
                "mergedExisting": report.merged_existing,
                "supersededMemoryIds": report
                    .superseded_memory_ids
                    .iter()
                    .map(|memory_id| memory_id.0.to_string())
                    .collect::<Vec<_>>(),
                "embeddingStatus": report.embedding_status,
                "admissionAccepted": report.admission_accepted,
                "admissionReason": report.admission_reason,
            });
            if let Some(similar) = &report.similar_existing
                && let Some(obj) = payload.as_object_mut()
            {
                obj.insert(
                    "similarExisting".to_owned(),
                    serde_json::json!({
                        "memoryId": similar.card_id.to_string(),
                        "uri": similar.uri,
                        "summary": similar.summary,
                        "similarityBasisPoints": similar.similarity_bp,
                    }),
                );
            }
            let write_status = if report.record.is_none() {
                "admission_rejected"
            } else if report.merged_existing {
                "merged"
            } else if revise_in_place {
                "revised"
            } else {
                "accepted"
            };
            let namespace = report
                .record
                .as_ref()
                .and_then(|record| record.namespace_ref.clone())
                .unwrap_or_else(|| "unknown".to_owned());
            let similarity_bp = report
                .similar_existing
                .as_ref()
                .map_or(0, |similar| similar.similarity_bp);
            record_write_observation(
                &write_observation,
                write_status,
                report.merged_existing,
                u32::try_from(report.superseded_memory_ids.len()).unwrap_or(u32::MAX),
                similarity_bp,
                &namespace,
            );
            completed_tool_receipt(
                tool_call,
                format!("{status}：{}", report.admission_reason),
                Some(payload),
                false,
            )
        }
        Err(message) => {
            record_write_observation(
                &write_observation,
                classify_write_error(&message),
                false,
                0,
                parse_similarity_bp(&message).unwrap_or(0),
                "unknown",
            );
            failed_tool_input_receipt(tool_call, message)
        }
    }
}

pub(super) fn memory_id_array_field(
    value: &serde_json::Value,
    field: &'static str,
) -> Result<Vec<u64>, String> {
    let Some(raw) = value.get(field) else {
        return Ok(Vec::new());
    };
    let values = raw
        .as_array()
        .map_or_else(|| std::slice::from_ref(raw), |values| values);
    let mut memory_ids = Vec::with_capacity(values.len());
    let mut seen = std::collections::BTreeSet::new();
    for value in values {
        let memory_id = parse_memory_id_value(value).ok_or_else(|| {
            format!("builtin.memory_write arguments 的 {field} 包含无效 Memory ID")
        })?;
        if !seen.insert(memory_id) {
            return Err(format!(
                "builtin.memory_write arguments 的 {field} 不能包含重复 Memory ID"
            ));
        }
        memory_ids.push(memory_id);
    }
    Ok(memory_ids)
}

fn parse_memory_id_value(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| {
            value.as_str().and_then(|text| {
                let text = text.trim();
                (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
                    .then(|| text.parse::<u64>().ok())
                    .flatten()
            })
        })
        .filter(|memory_id| *memory_id > 0)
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
