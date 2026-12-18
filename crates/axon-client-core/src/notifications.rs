//! 通知资格与文案：一轮结束要不要提醒、提醒时写什么。
//!
//! 这里只做纯判定，窗口状态与系统能力留在 `desktop_shell`：
//! 「要不要弹」与「弹什么」都能被单测逐条钉住，不必真开一个窗口。
//!
//! 分流口径（与产品对齐）：
//! - **前台**（窗口可见且聚焦）只推界面标识，不发系统通知；
//! - **后台**发系统通知：标题取会话标题，正文取 AI 回复正文的摘要；
//! - 回复为空且本轮成功时不弹，只有标题的通知等于骗人点开；
//!   失败与中断改为写明状态，必须被看见。

use std::collections::{HashMap, HashSet, VecDeque};

use crate::conversation::wire::StreamEvent;

const DELIVERED_NOTICE_CAP: usize = 1024;

/// 收口事件类型，与后端一致。
pub const EVENT_TURN_COMPLETED: &str = "turn_completed";
/// 运行过程事件类型：其中承载轮次生命周期。
pub const EVENT_WIRE: &str = "wire_event";
/// 提问类提示的状态前缀。
const QUESTION_PREFIX: &str = "question_";
/// 通知标题的最大字符数：系统通知只露一行标题，超出部分会被系统自己切掉。
const TITLE_LIMIT: usize = 48;
/// 通知正文的最大字符数：它不是阅读区，120 字已经能说完一条结论。
const BODY_LIMIT: usize = 120;
/// 截断时补的省略号：单个字符，不写成三个点。
const ELLIPSIS: char = '…';

/// 一次轮到用户知道的提示。
#[derive(Debug)]
pub struct TurnNotice {
    /// 提示标识：轮次标识或提问标识，用于去重。
    pub id: String,
    /// 终态：completed / failed / interrupted，以及 question_pending 等。
    pub status: String,
    /// 状态标签：本轮已完成 / 本轮执行失败 / 模型需要您的确认。
    pub title: String,
    /// 可读正文：AI 回复正文的压平摘要，或提问正文；没有可读内容时为空串。
    pub body: String,
}

impl TurnNotice {
    /// 是否是「有事等你做」的提问提示。
    fn is_question(&self) -> bool {
        self.status.starts_with(QUESTION_PREFIX)
    }

    /// 计算与服务端移动端离线推送口径一致的全局去重 `notice_id`。
    #[must_use]
    pub fn notice_id(&self, session_id: &str) -> Option<String> {
        let session_id = session_id.trim();
        let id = self.id.trim();
        if session_id.is_empty() || id.is_empty() {
            return None;
        }
        if let Some(q_status) = self.status.strip_prefix(QUESTION_PREFIX) {
            return Some(format!("question:{session_id}:{id}:{q_status}"));
        }
        Some(format!("turn:{session_id}:{id}:{}", self.status))
    }
}

/// 一条提示的标题与正文；`None` 表示这条不该弹。
///
/// 标题只写会话标题：状态已经在正文里说清，一条通知里两个主体只会让人读两遍。
pub fn notification_copy(
    notice: &TurnNotice,
    session_title: Option<&str>,
) -> Option<(String, String)> {
    notification_copy_with_preview(notice, session_title, NotificationPreview::Summary)
}

/// 通知预览策略：与网关 `remote.push.default_privacy_mode` 同一口径。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationPreview {
    /// 隐藏正文，仅提示状态（默认，也是隐私安全兜底）。
    #[default]
    Redacted,
    /// 附带简短摘要。
    Summary,
}

impl NotificationPreview {
    /// 解析配置值；未知取值按隐藏正文处理。
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case("summary") {
            Self::Summary
        } else {
            Self::Redacted
        }
    }

    /// 返回规范字符串表示。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Redacted => "redacted",
            Self::Summary => "summary",
        }
    }
}

/// 按通知预览策略生成标题与正文；`None` 表示这条不该弹。
///
/// `Redacted` 不向系统通知栏暴露回复摘要与问题原文，只保留「有事发生」这一事实；
/// 会话标题仍保留，用于分辨是哪条会话。
pub fn notification_copy_with_preview(
    notice: &TurnNotice,
    session_title: Option<&str>,
    preview: NotificationPreview,
) -> Option<(String, String)> {
    let session = session_title
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if preview == NotificationPreview::Redacted {
        let title = session.unwrap_or(&notice.title);
        let body = if notice.is_question() {
            "请回到 Axon 作答".to_owned()
        } else {
            match notice.status.as_str() {
                "completed" => "有新回复，点击查看".to_owned(),
                "failed" => "本轮执行失败，点击查看".to_owned(),
                "interrupted" => "本轮已中断，点击查看".to_owned(),
                _ => format!("{}，点击查看", notice.title),
            }
        };
        return Some((clip(title, TITLE_LIMIT), clip(&body, BODY_LIMIT)));
    }
    if notice.is_question() {
        // 标题只写会话标题：问题本身就是正文，标题再挂状态标签就读了两遍。
        let title = session.unwrap_or(&notice.title);
        let body = if notice.body.is_empty() {
            "请回到 Axon 作答".to_owned()
        } else {
            notice.body.clone()
        };
        return Some((clip(title, TITLE_LIMIT), clip(&body, BODY_LIMIT)));
    }
    let title = session.unwrap_or(&notice.title);
    let body = match (notice.body.as_str(), notice.status.as_str()) {
        // 成功：正文就是回复摘要。
        ("", "completed") => return None,
        ("", _) => format!("{}，可在 Axon 中查看详情", notice.title),
        // 失败与中断：状态说明贴在摘要之前，摘要再长也不能把它挤掉。
        (body, "completed") => body.to_owned(),
        (body, _) => format!("{}：{body}", notice.title),
    };
    Some((clip(title, TITLE_LIMIT), clip(&body, BODY_LIMIT)))
}

/// 压平空白：多行正文直接贴进通知会带出一串空格，读起来是断裂的。
fn flatten(text: &str) -> String {
    let mut flattened = String::with_capacity(text.len());
    let mut in_space = false;
    for character in text.chars() {
        if character.is_whitespace() {
            in_space = true;
            continue;
        }
        if in_space && !flattened.is_empty() {
            flattened.push(' ');
        }
        in_space = false;
        flattened.push(character);
    }
    flattened
}

/// 压平并按正文上限收口。
pub fn compact_body(text: &str) -> String {
    clip(&flatten(text), BODY_LIMIT)
}

/// 按字符上限收口，能落在句读上就落在句读上。
///
/// 截断点太靠前（不足半程）时宁可硬切：一个逗号之后的半句话不算摘要。
/// 收口后去掉悬空标点，再补一个省略号；原文截断处本就是省略号时不重复补。
fn clip(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let head: Vec<char> = text.chars().take(limit).collect();
    let floor = (limit / 2).max(1);
    let mut cut = head.len();
    for (index, character) in head.iter().enumerate().rev() {
        if !is_clause_break(*character) {
            continue;
        }
        if index + 1 >= floor {
            cut = index + 1;
        }
        break;
    }
    let mut clipped: String = head[..cut].iter().collect();
    while clipped.ends_with(is_clip_tail) {
        clipped.pop();
    }
    if !clipped.is_empty() && !clipped.ends_with(ELLIPSIS) {
        clipped.push(ELLIPSIS);
    }
    clipped
}

/// 可以作为收口落点的句读。ASCII 句点不算：小数点与缩写都会被它切开。
const fn is_clause_break(character: char) -> bool {
    matches!(
        character,
        '。' | '！' | '？' | '；' | '，' | '、' | '!' | '?' | ';' | ','
    )
}

/// 收口时要去掉的悬空标点与空白。
const fn is_clip_tail(character: char) -> bool {
    character.is_whitespace() || is_clause_break(character) || matches!(character, '：' | ':')
}

/// 整轮终态生命周期的事件类别；`StreamingCompleted` 等分段收口不是轮末。
const RUN_LIFECYCLE_KIND: &str = "RunLifecycle";

/// 从一帧事件里判断是否构成「一轮结束」。
///
/// 收口事件是首选；但订阅端未必收得到终态帧，而整轮 `RunLifecycle` 终态是 durable 的
/// 运行事件、稳定到达，因此两条路都认，避免通知整体失效。
/// 每段 provider 流结束都会发 `StreamingCompleted`（同为 regularTurn + completed），
/// 把这种分段收口当轮末会在首段就登记去重，真正的轮末通知被永久吞掉。
fn turn_notice(event_type: &str, payload_json: &str) -> Option<TurnNotice> {
    if event_type == EVENT_TURN_COMPLETED {
        let payload: serde_json::Value = serde_json::from_str(payload_json).unwrap_or_default();
        let status = payload
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("completed");
        let id = payload
            .get("interactionId")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let body = payload
            .get("response")
            .and_then(serde_json::Value::as_str)
            .map(compact_body)
            .unwrap_or_default();
        return Some(TurnNotice {
            id,
            status: status.to_owned(),
            title: status_title(status).to_owned(),
            body,
        });
    }
    if event_type != EVENT_WIRE {
        return None;
    }
    let envelope: serde_json::Value = serde_json::from_str(payload_json).ok()?;
    let kind = envelope.get("kind")?;
    if kind.get("type").and_then(serde_json::Value::as_str) != Some("turnLifecycle") {
        return None;
    }
    let payload = kind.get("payload")?;
    if payload.get("kind").and_then(serde_json::Value::as_str) != Some(RUN_LIFECYCLE_KIND) {
        return None;
    }
    if payload.get("phase").and_then(serde_json::Value::as_str) != Some("regularTurn") {
        return None;
    }
    let raw_status = payload
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if raw_status != "completed" && raw_status != "failed" {
        return None;
    }
    // 失败终态里「用户中断」与「真的失败」同为 failed，靠 summary 区分，
    // 与 turn_completed 的 interrupted 口径对齐。
    let status = if raw_status == "failed"
        && payload.get("summary").and_then(serde_json::Value::as_str) == Some("interrupted")
    {
        "interrupted"
    } else {
        raw_status
    };
    // 生命周期事件不带正文：正文由订阅流上的回复帧补，缺了就走空正文口径。
    Some(TurnNotice {
        id: envelope
            .get("interactionId")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "{}:{status}",
                    payload
                        .get("turnId")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                )
            }),
        status: status.to_owned(),
        title: status_title(status).to_owned(),
        body: String::new(),
    })
}

/// 终态到提示标题。
const fn status_title(status: &str) -> &'static str {
    match status.as_bytes() {
        b"failed" => "本轮执行失败",
        b"interrupted" => "本轮已中断",
        _ => "本轮已完成",
    }
}

/// 问答提问的通知标题。
fn question_title(status: &str) -> &'static str {
    if status == "suspended" {
        "任务已挂起，等待回复"
    } else {
        "模型需要您的确认"
    }
}

/// 跨流聚合的单轮通知去重与文本追踪器。
#[derive(Default)]
pub struct NotificationState {
    replies: HashMap<String, String>,
    finished: HashSet<String>,
    delivered_notices: HashSet<String>,
    delivered_order: VecDeque<String>,
}

impl NotificationState {
    /// 登记一条已由在线前端或离线系统推送送达的通知唯一标识，防止双通道重复弹窗。
    pub fn mark_delivered(&mut self, notice_id: &str) {
        let key = notice_id.trim();
        if key.is_empty() || self.delivered_notices.contains(key) {
            return;
        }
        if self.delivered_order.len() >= DELIVERED_NOTICE_CAP
            && let Some(oldest) = self.delivered_order.pop_front()
        {
            self.delivered_notices.remove(&oldest);
        }
        let owned = key.to_owned();
        self.delivered_notices.insert(owned.clone());
        self.delivered_order.push_back(owned);
    }

    /// 判断指定 `notice_id` 是否已投递过。
    #[must_use]
    pub fn is_delivered(&self, notice_id: &str) -> bool {
        let key = notice_id.trim();
        !key.is_empty() && self.delivered_notices.contains(key)
    }

    /// 收到在线通知前判定并登记去重：已通过系统推送等途径送达时返回 `false`。
    pub fn should_emit_online_notification(&mut self, notice_id: &str) -> bool {
        let key = notice_id.trim();
        if key.is_empty() || self.is_delivered(key) {
            return false;
        }
        self.mark_delivered(key);
        true
    }
    /// 消费一条对话流事件，若触发单轮结束则返回通知载荷。
    pub fn observe(&mut self, event: &StreamEvent) -> Option<TurnNotice> {
        let (subscribe_id, event_type, payload_json) = match event {
            StreamEvent::Frame {
                replay: false,
                subscribe_id,
                event_type,
                payload_json,
                ..
            } => (subscribe_id, event_type, payload_json),
            StreamEvent::Subscribed { subscribe_id, .. }
            | StreamEvent::Failure { subscribe_id, .. } => {
                self.replies.remove(subscribe_id);
                return None;
            }
            StreamEvent::Frame { replay: true, .. } => return None,
        };
        if let Some(reply) = assistant_reply(event_type, payload_json) {
            self.replies.insert(subscribe_id.clone(), reply);
        }
        if let Some(notice) = question_notice(event_type, payload_json) {
            let key = format!("question:{}", notice.id);
            if !self.finished.insert(key) {
                return None;
            }
            return Some(notice);
        }
        let mut notice = turn_notice(event_type, payload_json)?;
        let reply = self.replies.remove(subscribe_id);
        // 终态按 Interaction 去重；订阅标识只有 `interaction:` 与 `session-turns:` 两种。
        let key = notice.id.clone();
        if notice.id.is_empty() || !self.finished.insert(key) {
            return None;
        }
        if let Some(reply) = reply {
            notice.body = reply;
        }
        Some(notice)
    }
}

fn assistant_reply(event_type: &str, payload_json: &str) -> Option<String> {
    if event_type != EVENT_WIRE {
        return None;
    }
    let envelope: serde_json::Value = serde_json::from_str(payload_json).ok()?;
    let kind = envelope.get("kind")?;
    if kind.get("type")?.as_str()? != "assistantMessage" {
        return None;
    }
    let content = kind.get("payload")?.get("content")?.as_str()?;
    (!content.trim().is_empty()).then(|| compact_body(content))
}

fn question_notice(event_type: &str, payload_json: &str) -> Option<TurnNotice> {
    if event_type != EVENT_WIRE {
        return None;
    }
    let envelope: serde_json::Value = serde_json::from_str(payload_json).ok()?;
    let kind = envelope.get("kind")?;
    if kind.get("type")?.as_str()? != "userQuestion" {
        return None;
    }
    let payload = kind.get("payload")?;
    let status = payload.get("status")?.as_str()?;
    if status != "pending" && status != "suspended" {
        return None;
    }
    let call_id = payload.get("callId")?.as_str()?;
    let title = question_title(status).to_owned();
    // 正文取问题本身；挂起交接语只在没有可展示的问题时兜底。
    let body = payload
        .get("questions")
        .and_then(serde_json::Value::as_array)
        .and_then(|questions| questions.first())
        .and_then(|question| question.get("question"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| payload.get("handoff").and_then(serde_json::Value::as_str))
        .unwrap_or_default();

    Some(TurnNotice {
        id: call_id.to_owned(),
        status: format!("{QUESTION_PREFIX}{status}"),
        title,
        body: compact_body(body),
    })
}

#[cfg(test)]
#[path = "notifications_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "notifications_push_tests.rs"]
mod push_tests;
