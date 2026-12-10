//! 与 transport 无关的 Agent Turn 执行边界。

use super::provider_request_builder::{ProviderTurnRequest, build_provider_turn_request};
use crate::model::{
    ActionExecutionRequest, NextExecutionRequest, RuntimeEvent, SessionExecutionContext,
    TURN_COMPLETED_EVENT, TurnExecutionError, TurnExecutionOutcome,
};
use crate::ports::{TurnEventSink, TurnExecutor};
use axon_protocol::wire::WireEventEnvelope;
use axon_session::CheckpointTelemetry;

const WIRE_EVENT: &str = "wire_event";
const REMOTE_CONTROL_ACTION_KIND: &str = "remote_control";
const REMOTE_CONTROL_RESPONSE_PREFIX: &str = "远控控制命令已持久化处理：";

/// Provider runner 的规范化输出。
#[derive(Debug, Clone)]
pub struct ProviderTurnResult {
    /// 最终回复文本。
    pub response: String,
    /// Provider/tool loop 产生的稳定 wire events。
    pub wire_events: Vec<WireEventEnvelope>,
    /// 可选下一步 continuation。
    pub continuation: Option<ContinuationResult>,
    /// 可选 transcript/运行会话引用。
    pub transcript_ref: Option<String>,
    /// Provider 返回的 token 使用量。
    pub token_usage: Option<u64>,
    /// Provider turn 耗时。
    pub time_usage_ms: Option<u64>,
    /// Agent tree 摘要。
    pub agent_tree_summary: Option<String>,
    /// 已确认 tool receipt 序号。
    pub tool_receipt_sequence: Option<u64>,
}

/// Provider runner 的 continuation。
#[derive(Debug, Clone)]
pub struct ContinuationResult {
    /// 关联的 Goal；缺失时由当前 Action 的 Goal 继承。
    pub goal_id: Option<axon_domain::GoalId>,
    /// 父 Execution；缺失时由当前 Action 补齐。
    pub parent_execution_id: Option<axon_domain::ExecutionId>,
    /// 当前阶段标识。
    pub stage: Option<String>,
    /// 原始 transport context JSON。
    pub transport_context_json: Option<String>,
    /// Action 类型。
    pub kind: String,
    /// 优先级。
    pub priority: i32,
    /// 幂等键。
    pub dedupe_key: String,
    /// JSON payload。
    pub payload_json: String,
}

/// 具体 Provider/Agent 实现由组合根注入。
pub trait ProviderTurnRunner: Send + Sync {
    /// 执行一次 provider turn；失败必须携带结构化类别。
    fn run(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResult, TurnExecutionError>;

    /// 带实时事件通道地执行一次 provider turn。
    ///
    /// 支持实时投影的实现必须在运行过程中把每条运行事件即时送入 `sink`，并照常返回
    /// 规范化结果：收口时的持久投影仍以返回结果为准，逐条通道只补足过程中的可见性。
    /// 默认实现不支持实时投影，退化为批量执行。
    fn run_streaming(
        &self,
        request: ProviderTurnRequest,
        _sink: Option<&dyn TurnEventSink>,
    ) -> Result<ProviderTurnResult, TurnExecutionError> {
        self.run(request)
    }

    /// 执行不需要 Provider 请求的本地持久 Action。
    fn run_local_action(
        &self,
        _request: ProviderTurnRequest,
    ) -> Result<ProviderTurnResult, TurnExecutionError> {
        Err(TurnExecutionError::permanent(
            "当前 Provider runner 不支持本地持久 Action",
        ))
    }
}

/// 把本轮的输入写成会话流的第一条用户消息。
///
/// 与主 turn 的 `publish_user_message`、子代理的 `subagent_user_message_event` 同一套帧：
/// 会话从一条用户消息开始，界面不需要任何特殊起点逻辑。
fn publish_turn_input(
    sink: &dyn TurnEventSink,
    action: &axon_session::SessionActionRecord,
    content: &str,
) -> Result<(), TurnExecutionError> {
    use axon_protocol::wire::{
        WireCorrelationId, WireEventEnvelope, WireEventKind, WireSchemaVersion, WireSessionRef,
        WireUserMessage,
    };
    let action_id = action.action_id.as_str();
    let recorded_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default();
    let envelope = WireEventEnvelope {
        schema_version: WireSchemaVersion::default(),
        event_id: WireCorrelationId(format!("{action_id}:user")),
        correlation_id: WireCorrelationId("user".to_owned()),
        session: WireSessionRef {
            session_id: action.session_id.as_str().to_owned(),
            run_id: None,
            parent_session_id: None,
        },
        sequence: 0,
        recorded_at_ms,
        kind: WireEventKind::UserMessage(WireUserMessage {
            part_id: format!("user:{action_id}"),
            message_id: format!("user-message:{action_id}"),
            content: content.to_owned(),
            local_files: Vec::new(),
        }),
    };
    let event =
        crate::wire_event_to_runtime_event(&envelope).map_err(TurnExecutionError::permanent)?;
    sink.publish(&event).map_err(TurnExecutionError::permanent)
}

/// 把持久 Action 转换为 provider 输入并规范化事件输出。
#[derive(Debug, Clone)]
pub struct AgentTurnExecutor<R> {
    runner: R,
}

impl<R> AgentTurnExecutor<R> {
    /// 创建执行器。
    #[must_use]
    pub const fn new(runner: R) -> Self {
        Self { runner }
    }
}

impl<R: ProviderTurnRunner> AgentTurnExecutor<R> {
    fn execute_inner(
        &self,
        request: ActionExecutionRequest,
        sink: Option<&dyn TurnEventSink>,
    ) -> Result<TurnExecutionOutcome, TurnExecutionError> {
        let ActionExecutionRequest {
            action,
            context,
            runtime_profile,
            record_turn_input,
        } = request;
        if action.kind == REMOTE_CONTROL_ACTION_KIND {
            return execute_remote_control_action(&action, &context);
        }
        let input = build_provider_turn_request(&action, &context, runtime_profile)
            .map_err(TurnExecutionError::permanent)?;
        let transport_context = input.transport_context.clone();
        if let Some(sink) = sink {
            // 会话的第一帧是它的输入事实：主 turn 与子代理都这样开场，后台执行同样如此，
            // 否则前端只能给这类会话另写「没有首条消息」的渲染分支。主 turn 已经在
            // 入队后写过一条带附件的，不在这里重复。
            if record_turn_input {
                publish_turn_input(sink, &action, &input.prompt)?;
            }
        }
        let mut result = self.runner.run_streaming(input, sink)?;
        if action.goal_id.is_some()
            && result.continuation.is_none()
            && let Some(report) = super::goal_execution_report::parse(&result.response)
            && let Some(next) = report.continuation
        {
            if next.stage.trim().is_empty() || next.prompt.trim().is_empty() {
                return Err(TurnExecutionError::permanent(
                    "Task continuation 的 stage 和 prompt 不能为空",
                ));
            }
            result.continuation = Some(ContinuationResult {
                goal_id: action.goal_id.clone(),
                parent_execution_id: axon_domain::ExecutionId::new(action.action_id.as_str()).ok(),
                stage: Some(next.stage.clone()),
                transport_context_json: transport_context.as_ref().map(ToString::to_string),
                kind: action.kind.clone(),
                priority: action.priority,
                dedupe_key: format!("next-{}-{}", action.action_id.as_str(), next.stage),
                payload_json: serde_json::json!({"prompt": next.prompt}).to_string(),
            });
        }
        if let Some(sink) = sink {
            // 顺序契约：canonical assistant -> foreground/run completed -> turn_completed。
            // 收口失败必须在此终止，禁止在 durable 缺口上继续追加 turn_completed。
            super::agent_turn_canonical_terminal::publish_canonical_terminal_events(
                sink,
                &result.wire_events,
            )?;
        }
        let mut response_payload = serde_json::json!({
            "actionId": action.action_id,
            "kind": action.kind,
            "response": result.response,
            "transportContext": transport_context,
        })
        .to_string();
        /*
         * 成功轮次的终态由执行器自己组装，sink 收不到这条 `turn_completed`，因此这里
         * 主动把工具名补上：投影据此直接落库，不必回扫本轮事件日志。清单为空时写空数组，
         * 把「确实没有工具」这件事显式告诉投影；没接 sink 时拿不到清单，保持缺键，
         * 由投影回扫兜底。
         */
        if let Some(sink) = sink {
            response_payload = with_tool_names(response_payload, sink.tool_names());
        }
        let next_execution = result.continuation.map(|item| NextExecutionRequest {
            goal_id: action.goal_id.clone(),
            parent_execution_id: axon_domain::ExecutionId::new(action.action_id.as_str()).ok(),
            stage: item.stage,
            transport_context_json: transport_context.map(|value| value.to_string()),
            kind: item.kind,
            priority: item.priority,
            dedupe_key: item.dedupe_key,
            payload_json: item.payload_json,
            goal_revision: action.goal_revision,
            context_version: action.context_version,
        });
        let checkpoint = CheckpointTelemetry {
            transcript_ref: result.transcript_ref,
            token_usage: result.token_usage,
            time_usage_ms: result.time_usage_ms,
            agent_tree_summary: result.agent_tree_summary,
            tool_receipt_sequence: result.tool_receipt_sequence,
        };
        let mut events = if sink.is_none() {
            result
                .wire_events
                .into_iter()
                .map(|event| {
                    wire_event_to_runtime_event(&event).expect("WireEventEnvelope 序列化必须成功")
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        events.push(RuntimeEvent {
            event_type: TURN_COMPLETED_EVENT.to_owned(),
            payload_json: response_payload,
        });
        Ok(TurnExecutionOutcome {
            events,
            next_execution,
            checkpoint,
        })
    }
}

impl<R: ProviderTurnRunner> TurnExecutor for AgentTurnExecutor<R> {
    fn execute(
        &self,
        request: ActionExecutionRequest,
    ) -> Result<TurnExecutionOutcome, TurnExecutionError> {
        self.execute_inner(request, None)
    }

    fn execute_streaming(
        &self,
        request: ActionExecutionRequest,
        sink: Option<&dyn TurnEventSink>,
    ) -> Result<TurnExecutionOutcome, TurnExecutionError> {
        self.execute_inner(request, sink)
    }
}

/// 把 Provider wire 事件规范化为实时投影使用的 Runtime 事件。
pub fn wire_event_to_runtime_event(event: &WireEventEnvelope) -> Result<RuntimeEvent, String> {
    serde_json::to_string(event)
        .map(|payload_json| RuntimeEvent {
            event_type: WIRE_EVENT.to_owned(),
            payload_json,
        })
        .map_err(|error| format!("Provider wire 事件序列化失败：{error}"))
}

fn execute_remote_control_action(
    action: &axon_session::SessionActionRecord,
    context: &SessionExecutionContext,
) -> Result<TurnExecutionOutcome, TurnExecutionError> {
    let payload: serde_json::Value =
        serde_json::from_str(&action.payload_json).map_err(|error| {
            TurnExecutionError::permanent(format!("远控控制 Action payload 解析失败：{error}"))
        })?;
    let control = payload
        .get("control")
        .ok_or_else(|| TurnExecutionError::permanent("远控控制 Action 缺少 control payload"))?;
    let preview = control
        .get("preview")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("控制命令");
    let session_id = &context.run_session_id;
    let response_payload = serde_json::json!({
        "actionId": action.action_id,
        "kind": action.kind,
        "response": remote_control_response(preview, session_id),
        "transportContext": payload.get("transportContext").cloned(),
    })
    .to_string();
    Ok(TurnExecutionOutcome {
        events: vec![RuntimeEvent {
            event_type: TURN_COMPLETED_EVENT.to_owned(),
            payload_json: response_payload,
        }],
        next_execution: None,
        checkpoint: CheckpointTelemetry::default(),
    })
}

fn remote_control_response(preview: &str, _session_id: &str) -> String {
    let command = preview
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_start_matches('/')
        .to_ascii_lowercase();
    match command.as_str() {
        "stop" | "cancel" | "interrupt" => "已停止当前会话。".to_owned(),
        "status" => "状态: 已处理".to_owned(),
        "queue" => "队列查询已完成。".to_owned(),
        _ => format!("{REMOTE_CONTROL_RESPONSE_PREFIX}{preview}"),
    }
}

/// 把工具名注入终态载荷；空清单也写成空数组，载荷不可解析时原样返回。
///
/// 成功轮次的终态由执行器自己组装、不经过 sink 的分派路径，工具名因此要在这里补。
/// 逐轮事实投影靠这个键**是否存在**区分两种情况：「本轮确实没有调用工具」与「老记录
/// 缺该字段」。零工具轮若省略该键，投影只能回扫本轮最多 4000 帧事件日志才能确认没有
/// 工具，每个零工具轮都要付一次整轮解压，因此这里始终写入数组。
fn with_tool_names(payload_json: String, names: Vec<String>) -> String {
    let Ok(mut payload) = serde_json::from_str::<serde_json::Value>(&payload_json) else {
        return payload_json;
    };
    if !payload.is_object() {
        return payload_json;
    }
    payload["toolNames"] =
        serde_json::Value::Array(names.into_iter().map(serde_json::Value::String).collect());
    serde_json::to_string(&payload).unwrap_or(payload_json)
}

#[cfg(test)]
#[path = "agent_turn_executor_tests.rs"]
mod tests;
