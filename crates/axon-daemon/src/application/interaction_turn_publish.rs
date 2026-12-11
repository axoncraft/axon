//! 本轮用户事件的落流与终态批次的载荷布局。
//!
//! 从 `interaction_turn_runner` 拆出：这里只有「怎么把一条事实写成事件」与
//! 「终态批次里哪一段可投递」，与运行器自身的生命周期无关。

use axon_domain::{DaemonSessionId, InteractionRecord};
use axon_session::RuntimeStore;
use axon_session_runtime::{EventPublisher, RuntimeClock, TurnEventSink};

use super::super::super::primary_turn_service::PrimaryTurnRunnerError;
use super::interaction_turn_event_sink::RuntimeTurnEventSink;

/// 用户消息事件的关联标识：只在本模块写用户气泡时使用。
const USER_CORRELATION_ID: &str = "user";

/// 本轮实际使用的工作目录：会话行有值就用它，留空回落到所属 Workspace 的根目录。
pub(crate) fn effective_cwd(session_cwd: &str, workspace_root: &str) -> String {
    if session_cwd.trim().is_empty() {
        workspace_root.to_owned()
    } else {
        session_cwd.to_owned()
    }
}

/// 把本轮的用户输入写成事件流的第一条事实。
///
/// 事件流此前只承载运行过程，用户气泡只能回查历史索引；这条事件让「用户说了什么、
/// 带了哪些附件」与助手输出落在同一条时间线上，回放因此不再需要第二条数据源。
pub(crate) fn publish_user_message(
    sink: &RuntimeTurnEventSink<'_, impl RuntimeStore, impl EventPublisher, impl RuntimeClock>,
    session_id: &DaemonSessionId,
    interaction: &InteractionRecord,
    now_ms: u64,
) -> Result<(), PrimaryTurnRunnerError> {
    let interaction_id = interaction.interaction_id.as_str();
    let envelope = axon_protocol::wire::WireEventEnvelope {
        schema_version: axon_protocol::wire::WireSchemaVersion::default(),
        event_id: axon_protocol::wire::WireCorrelationId(format!("{interaction_id}:user")),
        correlation_id: axon_protocol::wire::WireCorrelationId(USER_CORRELATION_ID.to_owned()),
        session: axon_protocol::wire::WireSessionRef {
            session_id: session_id.as_str().to_owned(),
            run_id: None,
            parent_session_id: None,
        },
        sequence: 0,
        recorded_at_ms: i64::try_from(now_ms).unwrap_or(i64::MAX),
        kind: axon_protocol::wire::WireEventKind::UserMessage(
            axon_protocol::wire::WireUserMessage {
                part_id: format!("user:{interaction_id}"),
                message_id: format!("user-message:{interaction_id}"),
                content: interaction.content.clone(),
                local_files: interaction.attachments.clone(),
            },
        ),
    };
    let event = axon_session_runtime::wire_event_to_runtime_event(&envelope)
        .map_err(PrimaryTurnRunnerError::Runtime)?;
    TurnEventSink::publish(sink, &event).map_err(PrimaryTurnRunnerError::Runtime)
}

/// 终态批次的载荷布局：事件按序在前，派生的 `turn_metrics` 追加在后。
///
/// 返回值第二项是「可投递前缀」长度：`turn_metrics` 只落库，不投递实时通道。
pub(crate) fn terminal_batch(
    payloads: Vec<(String, String)>,
    metrics: Option<(String, String)>,
) -> (Vec<(String, String)>, usize) {
    let publishable = payloads.len();
    let mut payloads = payloads;
    if let Some(metrics) = metrics {
        payloads.push(metrics);
    }
    (payloads, publishable)
}

/// 从失败回执里取出本轮告警；取不到就是空。
pub(crate) fn failure_warnings(message: &str) -> Vec<String> {
    let Some(start) = message.find("{") else {
        return Vec::new();
    };
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(&message[start..]) else {
        return Vec::new();
    };
    payload
        .get("warnings")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}
