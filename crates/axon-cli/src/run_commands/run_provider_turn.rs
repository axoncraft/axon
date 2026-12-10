//! Daemon Provider turn 的准备、执行与结果投影。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axon_agent_runtime::RunCancelToken;
use axon_daemon::PRIMARY_TURN_ACTION_KIND;
use axon_domain::{InteractionId, SYSTEM_SOURCE_CHANNEL};
use axon_protocol::wire::WireEventEnvelope;
use axon_session_runtime::{
    ProviderTurnRequest, ProviderTurnResult, ProviderTurnRunner, TurnEventSink, TurnExecutionError,
};

use super::run_agent_identity::run_agent_identity;
use super::run_shell_job_wake::{ShellJobWakeBridge, WakeRouteInfo};
use super::run_steer::{ActivePrimaryTurnRegistry, RunSteerBridge, RunSteerInbox};
use super::run_stream_provider_progress;
use super::{CliRunResult, RunCommand, RunStartupSnapshot, StartupSnapshotCache};
use crate::OutputFormat;

/// Provider turn 失败明细的最大字符数，避免超长 stderr 污染日志与账本。
const PROVIDER_FAILURE_DETAIL_MAX_CHARS: usize = 600;
/// Provider turn 失败且无任何输出时的占位说明。
const PROVIDER_FAILURE_EMPTY_DETAIL: &str = "无输出";

/// CLI 组合根提供的 Provider runner；Session Runtime 不依赖该类型。
#[derive(Clone)]
pub(crate) struct CliProviderTurnRunner {
    pub(crate) config_path: PathBuf,
    pub(crate) active_primary_turns: ActivePrimaryTurnRegistry,
    /// 进程级启动快照缓存；Daemon 长驻场景据此跳过每轮的全量快照构建。
    pub(crate) startup_snapshots: StartupSnapshotCache,
    /// 主 turn 专属的用户提问端口；子代理与后台执行不装配（保持 `None`）。
    pub(crate) user_question_port: Option<Arc<dyn axon_agent_runtime::UserQuestionPort>>,
    /// Daemon 主 turn 专属的临时后台 Shell 作业跨 Turn 唤醒桥；非 Daemon 场景为 `None`。
    pub(crate) shell_job_wake: Option<Arc<ShellJobWakeBridge>>,
}

impl ProviderTurnRunner for CliProviderTurnRunner {
    fn run(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResult, TurnExecutionError> {
        self.run_inner(request, None)
    }

    fn run_streaming(
        &self,
        request: ProviderTurnRequest,
        sink: Option<&dyn TurnEventSink>,
    ) -> Result<ProviderTurnResult, TurnExecutionError> {
        self.run_inner(request, sink)
    }

    fn run_local_action(
        &self,
        _request: ProviderTurnRequest,
    ) -> Result<ProviderTurnResult, TurnExecutionError> {
        Err(TurnExecutionError::permanent("本地 Action 类型已废弃"))
    }
}

impl CliProviderTurnRunner {
    /// 单次 Provider turn 的共用实现；注入 `sink` 时在运行过程中逐条实时投影运行事件。
    fn run_inner(
        &self,
        request: ProviderTurnRequest,
        sink: Option<&dyn TurnEventSink>,
    ) -> Result<ProviderTurnResult, TurnExecutionError> {
        let started_at_ms = crate::run_commands::run_execution::now_ms();
        // 一切来源（用户输入、目标执行、定时任务）都是同一条主 turn：账本、逐字稿、
        // 治理与取消都由本轮自己承担，不存在「后台执行另走子会话」的分支。
        axon_logger::debug(&format!(
            "Daemon Provider runner 开始: session_id={}, run_session_id={}, prompt_bytes={}",
            request.session_id,
            request.run_session_id,
            request.prompt.len()
        ));

        // Provider 请求发出前的失败不会产生外部副作用，配置或输入错误直接结论为确定性失败。
        let command = provider_run_command(&self.config_path, &request)
            .map_err(TurnExecutionError::permanent)?;
        // 快照是纯加速能力：缓存不可用或命中失败时，主路径仍会现场构建，语义不变。
        //
        // 冻结命中时不再走 `acquire`：冻结期内 acquire 的重建结果一定被丢弃，白白付掉
        // 指令链与技能目录的指纹遍历；上一次构建还带失败 MCP server 时，TTL 到期会现场
        // 重探（秒级），那段延迟会直接压在首字之前。
        let cwd = Path::new(&request.cwd);
        let freeze_key =
            super::startup_snapshot_freeze_key(&self.config_path, cwd, &request.session_id);
        let startup_snapshot = match super::shared_startup_snapshot_freeze().pinned(&freeze_key) {
            Some(snapshot) => Some(snapshot),
            None => self.startup_snapshots.acquire(&self.config_path, cwd),
        };
        // 该边界内的失败只会发生在注册与准备阶段，尚未发出 Provider 请求，可安全重试。
        let run_result = execute_provider_command(ProviderCommandContext {
            config_path: &self.config_path,
            request: &request,
            command: &command,
            startup_snapshot,
            sink,
            active_primary_turns: &self.active_primary_turns,
            user_question_port: self.user_question_port.clone(),
            shell_job_wake: self.shell_job_wake.as_deref(),
        })
        .map_err(TurnExecutionError::retryable)?;
        // Provider turn 已经执行，之后的收尾失败无法证明外部结果，必须进入 uncertain。
        let run_result = finalize_provider_run(run_result, &command, started_at_ms)
            .map_err(TurnExecutionError::external_outcome_unknown)?;
        // 逐字稿按运行窗口读：会话身份只用于归属，读不到窗口就取不到这一轮的用量。
        build_provider_turn_result(&self.config_path, &request.run_session_id, &run_result)
            .map_err(TurnExecutionError::external_outcome_unknown)
    }
}

/// 本轮附带的本地附件路径。
///
/// 附件缓存可能已过期回收：此时只丢附件，绝不因单个附件缺失而拒绝整轮 turn。
fn transport_files(transport: Option<&serde_json::Value>) -> Vec<PathBuf> {
    transport
        .and_then(|value| value.get("files"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .collect()
}
fn provider_run_command(
    config_path: &Path,
    request: &ProviderTurnRequest,
) -> Result<RunCommand, String> {
    let fixed = request
        .transport_context
        .as_ref()
        .and_then(|context| context.get("destination"))
        .and_then(serde_json::Value::as_str)
        .map(|destination| crate::cron_commands::cron_agent_config(config_path, destination))
        .transpose()?
        .flatten();
    Ok(RunCommand {
        prompt: request.prompt.clone(),
        // 入口显式选择的本轮模型（TUI `/model`）最高优先；其次是目的地固定模型
        // （Cron / 远控）；都没有时留空，交给会话历史与 agent.default_model 决定。
        model: explicit_turn_model(request.transport_context.as_ref())
            .or_else(|| fixed.as_ref().map(|(model, _)| model.clone())),
        // 推理强度同模型：本轮 transportContext 优先，其次目的地固定值；都没有时留空，
        // 由 `agent.reasoning_effort` 决定。
        reasoning_effort: explicit_turn_reasoning_effort(request.transport_context.as_ref())
            .or_else(|| fixed.map(|(_, effort)| effort)),
        format: Some(OutputFormat::Json),
        continue_last: false,
        // 会话身份与运行窗口都由宿主从同一行会话取出：前者是 Thread 的归属，
        // 后者是这段 Thread 本身，两者不得互换。
        session: Some(request.session_id.clone()),
        run_session_id: Some(request.run_session_id.clone()),
        file: transport_files(request.transport_context.as_ref()),
        timeout: None,
        tool: Vec::new(),
    })
}

/// 本轮 transportContext 里显式指定的模型；空串按未指定处理。
fn explicit_turn_model(transport_context: Option<&serde_json::Value>) -> Option<String> {
    transport_context?
        .get("model")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(ToOwned::to_owned)
}

/// 本轮 transportContext 里显式指定的推理强度；空串按未指定处理。
fn explicit_turn_reasoning_effort(transport_context: Option<&serde_json::Value>) -> Option<String> {
    transport_context?
        .get("reasoningEffort")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
        .map(ToOwned::to_owned)
}

/// 单轮 Provider 命令执行所需的外部上下文。
///
/// 配置、请求、命令与启动快照由调用方持有，sink 与活跃回合注册表是借用，
/// 问题端口与唤醒桥各自可选；打包只为把「一次执行的全部输入」收成一个契约。
struct ProviderCommandContext<'a> {
    config_path: &'a Path,
    request: &'a ProviderTurnRequest,
    command: &'a RunCommand,
    startup_snapshot: Option<Arc<RunStartupSnapshot>>,
    sink: Option<&'a dyn TurnEventSink>,
    active_primary_turns: &'a ActivePrimaryTurnRegistry,
    user_question_port: Option<Arc<dyn axon_agent_runtime::UserQuestionPort>>,
    shell_job_wake: Option<&'a ShellJobWakeBridge>,
}

fn execute_provider_command(context: ProviderCommandContext<'_>) -> Result<CliRunResult, String> {
    let ProviderCommandContext {
        config_path,
        request,
        command,
        startup_snapshot,
        sink,
        active_primary_turns,
        user_question_port,
        shell_job_wake,
    } = context;
    let agent_identity = run_agent_identity(request);
    let steer_bridge = RunSteerBridge::default();
    // 本轮执行的取消令牌：注册进活跃主 turn，网关中断即置位它。
    let cancel_token = RunCancelToken::default();
    let has_persistent_completion_wake =
        register_shell_job_wake(shell_job_wake, request, command, cancel_token.clone());
    let steer_inbox =
        steer_bridge.open_with_persistent_completion_wake(has_persistent_completion_wake);
    let _active_registration = active_turn_registration(
        request,
        active_primary_turns,
        steer_inbox.clone(),
        cancel_token.clone(),
    )?;
    let result = run_stream_provider_progress::run_with_progress(
        config_path,
        request,
        command,
        startup_snapshot,
        sink,
        steer_inbox,
        agent_identity,
        cancel_token,
        user_question_port,
    );
    // 回合已收口：本 owner 名下若再无未终态后台作业，摘除跨 Turn 唤醒路由与通知订阅。
    // 仍在跑的作业会保留路由，终态照常唤醒下一轮。
    if let Some(bridge) = shell_job_wake {
        bridge.release_idle_turn(&request.session_id);
    }
    Ok(result)
}

/// 为 Daemon 非系统主 turn 登记跨 Turn Shell 作业唤醒路由。
///
/// 订阅键固定为 `request.session_id`（与作业 owner_id 同源），避免误用运行窗口 ID
/// 导致跨 Turn 完成通知匹配不到作业归属；返回是否成功建立持久订阅，用于避免
/// `run_failover` 再建第二份重复订阅。
fn register_shell_job_wake(
    shell_job_wake: Option<&ShellJobWakeBridge>,
    request: &ProviderTurnRequest,
    command: &RunCommand,
    turn_cancel_token: RunCancelToken,
) -> bool {
    let Some(wake_bridge) = shell_job_wake else {
        return false;
    };
    if request.action_kind != PRIMARY_TURN_ACTION_KIND {
        return false;
    }
    let Some(context) = request.transport_context.as_ref() else {
        return false;
    };
    let channel = context
        .get("channel")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if channel == Some(SYSTEM_SOURCE_CHANNEL) {
        return false;
    }
    let Some(session_id) = context
        .get("primarySessionId")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return false;
    };
    wake_bridge.register_turn(
        &request.session_id,
        WakeRouteInfo {
            session_id: session_id.to_owned(),
            model: command.model.clone(),
            reasoning_effort: command.reasoning_effort.clone(),
            turn_cancel_token,
        },
    );
    true
}

fn active_turn_registration(
    request: &ProviderTurnRequest,
    active_primary_turns: &ActivePrimaryTurnRegistry,
    steer_inbox: RunSteerInbox,
    cancel_token: RunCancelToken,
) -> Result<Option<super::run_steer::ActivePrimaryTurnRegistration>, String> {
    if request.action_kind != PRIMARY_TURN_ACTION_KIND {
        return Ok(None);
    }
    let Some(context) = request.transport_context.as_ref() else {
        return Ok(None);
    };
    let channel = context
        .get("channel")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let interaction_id = context
        .get("interactionId")
        .and_then(serde_json::Value::as_str)
        .map(InteractionId::new)
        .transpose()
        .map_err(|error| error.to_string())?;
    let primary_session_id = context
        .get("primarySessionId")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let (Some(primary_session_id), Some(interaction_id)) = (primary_session_id, interaction_id)
    else {
        return Ok(None);
    };
    if channel == Some(SYSTEM_SOURCE_CHANNEL) {
        return Ok(None);
    }
    let affinity_key = ActivePrimaryTurnRegistry::affinity_key(primary_session_id);
    active_primary_turns
        .register(&affinity_key, interaction_id, steer_inbox, cancel_token)
        .map(Some)
}

fn finalize_provider_run(
    run_result: CliRunResult,
    command: &RunCommand,
    started_at_ms: u64,
) -> Result<CliRunResult, String> {
    axon_logger::debug(&format!(
        "Daemon Provider runner 返回: session_id={}, exit_code={}, elapsed_ms={}",
        command.session.clone().unwrap_or_default(),
        run_result.exit_code,
        crate::run_commands::run_execution::now_ms().saturating_sub(started_at_ms)
    ));
    if run_result.exit_code != 0 {
        return Err(format!(
            "Provider turn 执行失败，退出码 {}：{}",
            run_result.exit_code,
            provider_failure_detail(&run_result)
        ));
    }
    Ok(run_result)
}

/// 失败回执必须带上可诊断细节，否则 Daemon 侧只能看到裸退出码。
///
/// 结构化载荷（CLI 的 `run_failed` JSON）先按诊断字段重建成**完整可解析**的紧凑 JSON，
/// 再交给截断逻辑；直接截断整段会把 JSON 切成半截，下游解析失败就只能把原始载荷
/// 甩给用户看（历史上正是如此）。
fn provider_failure_detail(run_result: &CliRunResult) -> String {
    let detail = if run_result.stderr.trim().is_empty() {
        run_result.stdout.as_str()
    } else {
        run_result.stderr.as_str()
    };
    let compact = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        return PROVIDER_FAILURE_EMPTY_DETAIL.to_owned();
    }
    if let Some(structured) = compact_structured_failure(&compact) {
        return structured;
    }
    if compact.chars().count() <= PROVIDER_FAILURE_DETAIL_MAX_CHARS {
        return compact;
    }
    let mut truncated = compact
        .chars()
        .take(PROVIDER_FAILURE_DETAIL_MAX_CHARS)
        .collect::<String>();
    truncated.push_str("...");
    truncated
}

/// 把 `run_failed` 载荷重建成只含诊断字段的紧凑 JSON；不是结构化载荷时返回 None。
fn compact_structured_failure(detail: &str) -> Option<String> {
    let start = detail.find('{')?;
    let prefix = detail[..start].trim();
    let value = serde_json::from_str::<serde_json::Value>(&detail[start..]).ok()?;
    if value.get("event").and_then(serde_json::Value::as_str) != Some("run_failed") {
        return None;
    }
    let failure = value.get("failure").cloned().unwrap_or_default();
    let mut compact_failure = serde_json::Map::new();
    for field in [
        "category",
        "code",
        "providerProtocol",
        "httpStatus",
        "retryable",
        "replaySafe",
        "attemptCount",
        "providerEventType",
        "upstreamRequestId",
        "failureKind",
        "missingField",
        "callIndex",
        "providerErrorType",
        "providerErrorParam",
    ] {
        if let Some(field_value) = failure.get(field) {
            compact_failure.insert(field.to_owned(), field_value.clone());
        }
    }
    // 只有这一项可能很长：它是给人看的结论，单独收敛到既有上限。
    compact_failure.insert(
        "redactedMessage".to_owned(),
        serde_json::Value::String(bounded_text(
            failure
                .get("redactedMessage")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default(),
        )),
    );
    let mut compact_value = serde_json::Map::new();
    compact_value.insert(
        "event".to_owned(),
        serde_json::Value::String("run_failed".to_owned()),
    );
    for field in ["provider", "model", "httpStatus"] {
        if let Some(field_value) = value.get(field) {
            compact_value.insert(field.to_owned(), field_value.clone());
        }
    }
    if let Some(provider_error) = value.get("providerError").and_then(compact_provider_error) {
        compact_value.insert("providerError".to_owned(), provider_error);
    }
    // 告警属于本轮诊断事实，压载时必须原样保留，否则客户端永远看不到。
    if let Some(warnings) = value.get("warnings") {
        compact_value.insert("warnings".to_owned(), warnings.clone());
    }
    compact_value.insert(
        "failure".to_owned(),
        serde_json::Value::Object(compact_failure),
    );
    let payload = serde_json::to_string(&serde_json::Value::Object(compact_value)).ok()?;
    Some(if prefix.is_empty() {
        payload
    } else {
        format!("{prefix} {payload}")
    })
}

/// Provider 原生错误对象只保留类型、错误码、参数与有界说明。
fn compact_provider_error(value: &serde_json::Value) -> Option<serde_json::Value> {
    let object = value.as_object()?;
    let mut compact = serde_json::Map::new();
    for field in ["errorType", "code", "param"] {
        if let Some(field_value) = object.get(field).filter(|value| !value.is_null()) {
            compact.insert(field.to_owned(), field_value.clone());
        }
    }
    if let Some(message) = object.get("message").and_then(serde_json::Value::as_str) {
        compact.insert(
            "message".to_owned(),
            serde_json::Value::String(bounded_text(message)),
        );
    }
    (!compact.is_empty()).then_some(serde_json::Value::Object(compact))
}

/// 单字段长度收敛：超出按字符截断并补省略号。
fn bounded_text(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.chars().count() <= PROVIDER_FAILURE_DETAIL_MAX_CHARS {
        return trimmed.to_owned();
    }
    let mut truncated = trimmed
        .chars()
        .take(PROVIDER_FAILURE_DETAIL_MAX_CHARS)
        .collect::<String>();
    truncated.push_str("...");
    truncated
}

fn build_provider_turn_result(
    config_path: &Path,
    run_session_id: &str,
    run_result: &CliRunResult,
) -> Result<ProviderTurnResult, String> {
    let token_usage =
        match super::run_thread_tail::latest_turn_usage_tokens_at_tail(config_path, run_session_id)
        {
            Ok(usage) => usage,
            Err(error) => {
                axon_logger::warning(&format!(
                    "读取已持久化 token usage 失败: session_id={run_session_id}, error={error}"
                ));
                None
            }
        };
    let payload = serde_json::from_str::<serde_json::Value>(&run_result.stdout)
        .map_err(|error| format!("解析 Provider JSON 输出失败：{error}"))?;
    let wire_events = extract_wire_events(&payload)?;
    let cumulative_response = payload
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    Ok(ProviderTurnResult {
        response: cumulative_response.to_owned(),
        wire_events,
        continuation: None,
        transcript_ref: payload
            .get("transcriptRef")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        token_usage,
        time_usage_ms: payload
            .get("timeUsageMs")
            .and_then(serde_json::Value::as_u64),
        agent_tree_summary: payload
            .get("agentTreeSummary")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        tool_receipt_sequence: payload
            .get("toolReceiptSequence")
            .and_then(serde_json::Value::as_u64),
    })
}

fn extract_wire_events(payload: &serde_json::Value) -> Result<Vec<WireEventEnvelope>, String> {
    payload
        .get("wireEvents")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map(|events| events.unwrap_or_default())
        .map_err(|error| format!("解析 Provider wireEvents 失败：{error}"))
}

#[cfg(test)]
#[path = "run_provider_turn_tests.rs"]
mod tests;
