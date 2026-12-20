//! 助手事件流的进程内订阅：把本轮增量与终态投递给语音会话。
//!
//! 语音不新开 WS、不回环 HTTP：这里直接用 `GatewayContext::subscribe` 订阅既有
//! 事件桥，按本次提交的 Interaction 过滤，只把本轮的助手文本与终态取出来。

use super::super::gateway_kernel::{GatewayContext, GatewayEvent, GatewaySubscriptionRequest};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc as tokio_mpsc;

/// 订阅线程轮询步长：足够小以让停播及时，又不产生忙等。
const SUBSCRIPTION_POLL: Duration = Duration::from_millis(20);

/// 订阅线程投递给会话的信号；`epoch` 用于丢弃旧轮次的迟到信号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TurnSignal {
    /// 助手文本增量。
    Delta {
        /// 轮次。
        epoch: u32,
        /// 增量文本。
        text: String,
    },
    /// 工具调用事件：触发慢工具口语等待计时器。
    ToolCall {
        /// 轮次。
        epoch: u32,
    },
    /// 后台任务发起了用户提问（`ask_user_question`）。
    Question {
        /// 轮次（前台直接监听时使用，后台任务监听可从 interaction_id 关联）。
        epoch: u32,
        /// 提问工具调用 ID。
        call_id: String,
        /// 问题摘要正文。
        summary: String,
    },
    /// 本轮终态。
    Completed {
        /// 轮次。
        epoch: u32,
        /// 收口回复正文；没有时为空。
        response: Option<String>,
    },
    /// 本轮异常失败或不确定。
    Failed {
        /// 轮次。
        epoch: u32,
        /// 失败原因摘要；没有时为空。
        reason: Option<String>,
    },
    /// 本轮被取消/中断。
    Interrupted {
        /// 轮次。
        epoch: u32,
    },
    /// 订阅已断开。
    Closed {
        /// 轮次。
        epoch: u32,
    },
}

/// 解析后、尚未标注轮次的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedEvent {
    Delta(String),
    ToolCall,
    Question { call_id: String, summary: String },
    Completed(Option<String>),
    Failed(Option<String>),
    Interrupted,
}

/// 拉起本轮的事件订阅线程；`stop` 置位后线程在一个轮询步长内退出。
pub(super) fn spawn_turn_subscription(
    context: GatewayContext,
    workspace_id: String,
    interaction_id: String,
    epoch: u32,
    sink: tokio_mpsc::Sender<TurnSignal>,
    stop: Arc<AtomicBool>,
) {
    spawn_turn_subscription_mapped(
        context,
        workspace_id,
        interaction_id,
        epoch,
        sink,
        |signal| signal,
        stop,
    );
}

/// 拉起事件订阅线程并 direct-map 到目标通道，省掉中间转发协程与缓冲跳。
pub(super) fn spawn_turn_subscription_mapped<T, F>(
    context: GatewayContext,
    workspace_id: String,
    interaction_id: String,
    epoch: u32,
    sink: tokio_mpsc::Sender<T>,
    map: F,
    stop: Arc<AtomicBool>,
) where
    T: Send + 'static,
    F: Fn(TurnSignal) -> T + Send + 'static,
{
    std::thread::spawn(move || {
        let request = GatewaySubscriptionRequest {
            workspace_id,
            interaction_id,
            resume_cursor: None,
        };
        let mut stream = match context.subscribe(request) {
            Ok(stream) => stream,
            Err(_) => {
                let _ = sink.blocking_send(map(TurnSignal::Closed { epoch }));
                return;
            }
        };
        while !stop.load(Ordering::Relaxed) {
            match stream.recv_timeout(SUBSCRIPTION_POLL) {
                Ok(Some(event)) => {
                    let Some(parsed) = parse_turn_event(&event) else {
                        continue;
                    };
                    let signal = match parsed {
                        ParsedEvent::Delta(text) => TurnSignal::Delta { epoch, text },
                        ParsedEvent::ToolCall => TurnSignal::ToolCall { epoch },
                        ParsedEvent::Question { call_id, summary } => TurnSignal::Question {
                            epoch,
                            call_id,
                            summary,
                        },
                        ParsedEvent::Completed(response) => {
                            TurnSignal::Completed { epoch, response }
                        }
                        ParsedEvent::Failed(reason) => TurnSignal::Failed { epoch, reason },
                        ParsedEvent::Interrupted => TurnSignal::Interrupted { epoch },
                    };
                    let terminal = matches!(
                        signal,
                        TurnSignal::Completed { .. }
                            | TurnSignal::Failed { .. }
                            | TurnSignal::Interrupted { .. }
                    );
                    if sink.blocking_send(map(signal)).is_err() || terminal {
                        return;
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = sink.blocking_send(map(TurnSignal::Closed { epoch }));
                    return;
                }
            }
        }
    });
}

/// 从网关事件里取出本轮可消费的内容。
fn parse_turn_event(event: &GatewayEvent) -> Option<ParsedEvent> {
    match event.event_type.as_str() {
        "wire_event" => {
            let value: serde_json::Value = serde_json::from_str(&event.payload_json).ok()?;
            assistant_delta(&value)
                .map(ParsedEvent::Delta)
                .or_else(|| {
                    user_question_prompt(&value)
                        .map(|(call_id, summary)| ParsedEvent::Question { call_id, summary })
                })
                .or_else(|| is_tool_call(&value).then_some(ParsedEvent::ToolCall))
        }
        "turn_completed" => Some(ParsedEvent::Completed(response_of(&event.payload_json))),
        "turn_failed" | "turn_uncertain" => {
            Some(ParsedEvent::Failed(failure_reason_of(&event.payload_json)))
        }
        "interaction.status" => {
            let status: String = serde_json::from_str(&event.payload_json).ok()?;
            match status.as_str() {
                "understood" => Some(ParsedEvent::Completed(None)),
                "rejected" => Some(ParsedEvent::Failed(None)),
                "interrupted" => Some(ParsedEvent::Interrupted),
                _ => None,
            }
        }
        _ => None,
    }
}

/// 从 `userQuestion` wire event 提取处于等待作答状态的 `(call_id, question_summary)`。
fn user_question_prompt(value: &serde_json::Value) -> Option<(String, String)> {
    let kind = value.get("kind")?;
    if kind.get("type")?.as_str()? != "userQuestion" {
        return None;
    }
    let payload = kind.get("payload")?;
    let status = payload.get("status")?.as_str()?;
    if !matches!(status, "pending" | "extended") {
        return None;
    }
    let call_id = payload.get("callId")?.as_str()?.trim();
    if call_id.is_empty() {
        return None;
    }
    let summary = payload
        .get("questions")
        .and_then(serde_json::Value::as_array)
        .and_then(|items| items.first())
        .and_then(|first| first.get("question"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("主会话委派有待确认的问题")
        .to_owned();
    Some((call_id.to_owned(), summary))
}

fn is_tool_call(value: &serde_json::Value) -> bool {
    value
        .pointer("/kind/type")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|kind| kind == "toolCall")
}

/// 只有增量助手消息才是可朗读文本；非增量消息由终态兜底，不重复。
fn assistant_delta(value: &serde_json::Value) -> Option<String> {
    let kind = value.get("kind")?;
    if kind.get("type")?.as_str()? != "assistantMessage" {
        return None;
    }
    let message = kind.get("payload")?;
    if message.get("delta").and_then(serde_json::Value::as_bool) != Some(true) {
        return None;
    }
    let content = message.get("content")?.as_str()?;
    (!content.is_empty()).then(|| content.to_owned())
}

/// 终态事件里的收口回复；没有正文时为空。
fn response_of(payload_json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(payload_json).ok()?;
    value
        .get("response")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// 失败或不确定事件里的原因摘要；没有时为空。
fn failure_reason_of(payload_json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(payload_json).ok()?;
    for key in ["error", "message", "reason", "response"] {
        if let Some(text) = value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            return Some(text.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{ParsedEvent, parse_turn_event};
    use crate::infrastructure::gateway_kernel::GatewayEvent;

    fn event(event_type: &str, payload_json: &str) -> GatewayEvent {
        GatewayEvent {
            event_type: event_type.to_owned(),
            payload_json: payload_json.to_owned(),
            cursor: None,
            replay: false,
        }
    }

    #[test]
    fn assistant_delta_is_extracted() {
        let payload = r#"{"interactionId":"interaction-1","kind":{"type":"assistantMessage","payload":{"partId":"p1","messageId":"m1","content":"第一句。","delta":true}}}"#;
        assert_eq!(
            parse_turn_event(&event("wire_event", payload)),
            Some(ParsedEvent::Delta("第一句。".to_owned()))
        );
    }

    #[test]
    fn tool_call_is_recognized_and_other_kinds_are_ignored() {
        let complete = r#"{"kind":{"type":"assistantMessage","payload":{"content":"最终消息","delta":false}}}"#;
        assert_eq!(parse_turn_event(&event("wire_event", complete)), None);
        let tool = r#"{"kind":{"type":"toolCall","payload":{"name":"shell"}}}"#;
        assert_eq!(
            parse_turn_event(&event("wire_event", tool)),
            Some(ParsedEvent::ToolCall)
        );
        let reasoning = r#"{"kind":{"type":"reasoning","payload":{"content":"..."}}}"#;
        assert_eq!(parse_turn_event(&event("wire_event", reasoning)), None);
    }

    #[test]
    fn terminal_events_carry_the_closing_response() {
        let completed = r#"{"interactionId":"interaction-1","response":"结果已经写进报告。"}"#;
        assert_eq!(
            parse_turn_event(&event("turn_completed", completed)),
            Some(ParsedEvent::Completed(Some(
                "结果已经写进报告。".to_owned()
            )))
        );
        assert_eq!(
            parse_turn_event(&event("interaction.status", r#""understood""#)),
            Some(ParsedEvent::Completed(None))
        );
        assert_eq!(
            parse_turn_event(&event("interaction.status", r#""processing""#)),
            None,
            "非终态不得触发收口"
        );
    }

    #[test]
    fn user_question_wire_event_is_extracted() {
        let pending = r#"{"kind":{"type":"userQuestion","payload":{"callId":"call-7","status":"pending","questions":[{"id":"q1","question":"是否覆盖已有配置？"}]}}}"#;
        assert_eq!(
            parse_turn_event(&event("wire_event", pending)),
            Some(ParsedEvent::Question {
                call_id: "call-7".to_owned(),
                summary: "是否覆盖已有配置？".to_owned(),
            })
        );
        let settled = r#"{"kind":{"type":"userQuestion","payload":{"callId":"call-7","status":"settled","questions":[]}}}"#;
        assert_eq!(parse_turn_event(&event("wire_event", settled)), None);
    }
}
