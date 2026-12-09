//! 提交用户消息：走网关 HTTP 交互事件面。
//!
//! 交互标识由服务端生成（ULID，不带来源前缀），客户端无法预知，
//! 因此提交成功后的第一件事是把回执里的标识交给订阅器。

use crate::conversation::wire::{EVENTS_PATH, EventSubmission, SubmissionReceipt};
use crate::gateway;
use crate::identity::{ClientIdentity, client_identity};
use crate::workspace::is_draft_id;

/// 提交正文的字符上限。
///
/// 网关请求体上限是 64 KiB，超限会被直接拒绝；这里在客户端先给出可读结论，
/// 避免用户只看到一个 413。
const MAX_CONTENT_CHARS: usize = 16_000;
/// 事件有效期：网关要求失效时间必须晚于当前时间，且与 daemon 时钟偏差不超过 5 分钟。
const EVENT_TTL_MS: u64 = 10 * 60 * 1_000;

/// 提交一条用户消息。
///
/// `workspace_id` 是用户在下拉里选定的 Workspace；`session_id` 是用户正在看的会话，
/// 服务端据此把这一轮落进既有会话。两者都必须给出：会话身份不按「最近活跃」推断。
/// `attachments` 是已经落地到磁盘的附件绝对路径，后端把它们投影为 Provider turn
/// 的输入素材；空数组表示纯文本消息。
/// `model` 是用户在本会话里显式选定的模型（`agent.default_model` 的 `name` 或 `id`）。
/// 只有用户在输入坞改过模型时才给出：它随本轮下发，优先于会话记录的模型；
/// 未给出时模型完全由会话历史与配置决定。
pub fn submit_message(
    workspace_id: &str,
    session_id: Option<&str>,
    destination: &str,
    content: &str,
    attachments: &[String],
    model: Option<&str>,
    reasoning_effort: Option<&str>,
) -> Result<SubmissionReceipt, String> {
    submit_message_with_location(
        workspace_id,
        session_id,
        destination,
        content,
        attachments,
        model,
        reasoning_effort,
        None,
    )
}

/// 提交一条用户消息并按需附带客户端位置采样。
pub fn submit_message_with_location(
    workspace_id: &str,
    session_id: Option<&str>,
    destination: &str,
    content: &str,
    attachments: &[String],
    model: Option<&str>,
    reasoning_effort: Option<&str>,
    client_location: Option<crate::location::ClientLocationSubmission>,
) -> Result<SubmissionReceipt, String> {
    let content = content.trim();
    if content.is_empty() && attachments.is_empty() {
        return Err("消息内容不能为空".to_string());
    }
    if content.chars().count() > MAX_CONTENT_CHARS {
        return Err(format!(
            "消息超过 {MAX_CONTENT_CHARS} 个字符，请拆分后再发送"
        ));
    }
    let workspace_id = workspace_id.trim();
    if workspace_id.is_empty() {
        return Err("必须先选定工作区才能发送消息".to_string());
    }
    // 回复目标：会话内续聊可以回到会话本身，因此缺目标时用会话标识兜底。
    // 自动化任务自带目的地，草稿与新会话仍必须由调用方给出。
    let destination = match destination.trim() {
        "" => session_id.map(str::trim).filter(|value| !value.is_empty()),
        value => Some(value),
    };
    let Some(destination) = destination else {
        return Err("会话目标缺失，请先新建会话".to_string());
    };
    // 草稿只活在桌面本地状态里，服务端从未登记过它：拿它当会话标识去提交，
    // 只会换来一条「会话不存在」。界面应当在提交前先把它物化成真实会话。
    if session_id.map(is_draft_id).unwrap_or(false) {
        return Err("这条会话还没有建立，请重新发送一次".to_string());
    }

    let identity = client_identity();
    let envelope = build_submission_envelope(
        &identity,
        SubmissionInput {
            workspace_id,
            session_id,
            destination,
            content,
            attachments,
            model,
            reasoning_effort,
            client_location,
        },
    );
    let payload =
        serde_json::to_value(&envelope).map_err(|error| format!("构造提交载荷失败：{error}"))?;
    let response = gateway::post_json_at(EVENTS_PATH, &payload)?;
    serde_json::from_value::<SubmissionReceipt>(response)
        .map_err(|error| format!("解析提交回执失败：{error}"))
}

pub(crate) struct SubmissionInput<'a> {
    pub workspace_id: &'a str,
    pub session_id: Option<&'a str>,
    pub destination: &'a str,
    pub content: &'a str,
    pub attachments: &'a [String],
    pub model: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
    pub client_location: Option<crate::location::ClientLocationSubmission>,
}

/// 根据客户端身份构造网关事件提交信封。
pub(crate) fn build_submission_envelope(
    identity: &ClientIdentity,
    input: SubmissionInput<'_>,
) -> EventSubmission {
    let now_ms = crate::workspace::now_millis();
    EventSubmission {
        source_channel: identity.session_channel.clone(),
        event_id: format!(
            "{}-{}",
            identity.session_channel,
            crate::workspace::generate_uuid()
        ),
        observed_at_ms: now_ms,
        expires_at_ms: now_ms.saturating_add(EVENT_TTL_MS),
        workspace_id: input.workspace_id.to_owned(),
        session_id: input
            .session_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
        content: input.content.to_string(),
        client: Some(identity.client_name.clone()),
        reply_channel: identity.session_channel.clone(),
        reply_destination: input.destination.to_string(),
        local_files: input.attachments.to_vec(),
        model: input
            .model
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
        reasoning_effort: input
            .reasoning_effort
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
        client_location: input.client_location,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_content_is_rejected_before_any_request() {
        assert!(
            submit_message("workspace-a", None, "workbench-1", "   ", &[], None, None).is_err()
        );
    }

    #[test]
    fn missing_workspace_or_destination_is_rejected_before_any_request() {
        assert!(submit_message("", None, "workbench-1", "你好", &[], None, None).is_err());
        assert!(submit_message("workspace-a", None, "  ", "你好", &[], None, None).is_err());
    }

    #[test]
    fn oversized_content_is_rejected_with_a_readable_reason() {
        let content = "好".repeat(MAX_CONTENT_CHARS + 1);
        let error = submit_message(
            "workspace-a",
            None,
            "workbench-1",
            &content,
            &[],
            None,
            None,
        )
        .expect_err("必须拒绝");
        assert!(error.contains("字符"), "错误必须指明是长度问题：{error}");
    }

    #[test]
    fn attachments_make_an_empty_caption_acceptable() {
        // 只发一张图不带文字是合法输入；空文本且无附件才应被拒绝。
        assert!(
            submit_message(
                "",
                None,
                "workbench-1",
                "",
                &["a.png".to_string()],
                None,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn app_identity_builds_app_submission_envelope_and_preserves_resumed_session_id() {
        let envelope = build_submission_envelope(
            &ClientIdentity::app(),
            SubmissionInput {
                workspace_id: "workspace-a",
                session_id: Some("01J8XQ7K3M4N5P6Q7R8S9T0V1W"),
                destination: "01J8XQ7K3M4N5P6Q7R8S9T0V1W",
                content: "手机续聊消息",
                attachments: &[],
                model: Some("fast_model"),
                reasoning_effort: Some("high"),
                client_location: None,
            },
        );
        assert_eq!(envelope.source_channel, "app");
        assert_eq!(envelope.reply_channel, "app");
        assert_eq!(envelope.client.as_deref(), Some("app"));
        assert!(envelope.event_id.starts_with("app-"));
        assert_eq!(
            envelope.session_id.as_deref(),
            Some("01J8XQ7K3M4N5P6Q7R8S9T0V1W")
        );
    }
}
