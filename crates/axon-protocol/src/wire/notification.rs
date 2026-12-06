//! 通知 wire 协议类型（`axon.wire.v4`）。
//!
//! 通知是会话事件流的一部分，但不等于用户输入：`wake=false` 只做展示，
//! `wake=true` 才允许触发下一轮。字段命名与 HTTP 入口保持 camelCase 对齐，
//! 端侧可以直接把同一份 JSON 投影成 transcript cell。

use serde::{Deserialize, Serialize};

/// 通知事件种类。
pub const WIRE_NOTIFICATION_KIND_NOTIFICATION: &str = "notification";
/// 系统提示事件种类。
pub const WIRE_NOTIFICATION_KIND_SYSTEM_NOTICE: &str = "system_notice";
/// 通知状态取值。
pub const WIRE_NOTIFICATION_STATUSES: [&str; 5] =
    ["info", "running", "success", "warning", "error"];
/// 通知图标取值；协议只传枚举字符串，不传图片。
pub const WIRE_NOTIFICATION_ICONS: [&str; 7] = [
    "tool/claude",
    "tool/codex",
    "tool/opencode",
    "check",
    "alert",
    "clock",
    "info",
];

/// 远程图片图标的最大字符数：只做长度护栏，不在这里抓取图片。
pub const WIRE_NOTIFICATION_ICON_URL_MAX_CHARS: usize = 2048;
/// 本地图片路径的最大字符数；路径不要求存在，是否存在由端侧读取时决定。
pub const WIRE_NOTIFICATION_ICON_PATH_MAX_CHARS: usize = 1024;
/// 工具图标的统一前缀：`tool/<名字>`。新增 CLI 不需要改协议枚举。
pub const WIRE_NOTIFICATION_TOOL_ICON_PREFIX: &str = "tool/";
/// 工具名最大字符数。
pub const WIRE_NOTIFICATION_TOOL_NAME_MAX_CHARS: usize = 32;

/// 通知事件载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireNotificationEvent {
    /// 通知稳定标识。
    pub notification_id: String,
    /// 事件种类：`notification` 或 `system_notice`。
    pub kind: String,
    /// 通知标题。
    pub title: String,
    /// 通知摘要。
    pub summary: String,
    /// 状态：`info` / `running` / `success` / `warning` / `error`。
    pub status: String,
    /// 图标枚举值。
    pub icon: String,
    /// 是否允许唤醒下一轮。
    pub wake: bool,
    /// 事件发生时间，Unix 毫秒。
    pub at_ms: i64,
    /// 聚合键；同键通知在端侧折叠为一条并保留最新状态。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_key: Option<String>,
    /// 结构化进度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<WireNotificationProgress>,
    /// 可点击链接。
    #[serde(default)]
    pub links: Vec<WireNotificationLink>,
}

/// 通知进度。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireNotificationProgress {
    /// 当前进度。
    pub current: u64,
    /// 总量；未知时省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    /// 当前步骤标签。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// 通知链接。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireNotificationLink {
    /// 链接文案。
    pub label: String,
    /// 链接地址。
    pub href: String,
}

/// 判断通知种类是否在协议枚举内。
#[must_use]
pub fn wire_notification_kind_is_valid(kind: &str) -> bool {
    matches!(
        kind,
        WIRE_NOTIFICATION_KIND_NOTIFICATION | WIRE_NOTIFICATION_KIND_SYSTEM_NOTICE
    )
}

/// 判断通知状态是否在协议枚举内。
#[must_use]
pub fn wire_notification_status_is_valid(status: &str) -> bool {
    WIRE_NOTIFICATION_STATUSES.contains(&status)
}

/// 判断通知图标是否在协议枚举内。
#[must_use]
pub fn wire_notification_icon_is_valid(icon: &str) -> bool {
    WIRE_NOTIFICATION_ICONS.contains(&icon)
        || wire_notification_tool_name(icon).is_some()
        || wire_notification_icon_is_image_source(icon)
}

/// 从 `tool/<名字>` 取出工具名；不是工具图标或名字形态不合法时返回 `None`。
///
/// 名字只允许小写字母、数字、下划线与连字符，避免把路径片段或任意文本塞进图标位。
#[must_use]
pub fn wire_notification_tool_name(icon: &str) -> Option<&str> {
    let name = icon.strip_prefix(WIRE_NOTIFICATION_TOOL_ICON_PREFIX)?;
    let char_count = name.chars().count();
    if char_count == 0 || char_count > WIRE_NOTIFICATION_TOOL_NAME_MAX_CHARS {
        return None;
    }
    name.chars()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_')
        .then_some(name)
}

/// 判断图标值是否是图片来源：http(s) 地址或本地绝对路径。
///
/// 协议只传字符串：远程地址由端侧直接加载，本地路径交给端侧的附件字节通道读取。
/// 这里只做形态与长度校验，不访问网络、也不判断文件是否存在。
#[must_use]
pub fn wire_notification_icon_is_image_source(icon: &str) -> bool {
    if icon.chars().any(char::is_control) {
        return false;
    }
    let lower = icon.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return !icon.chars().any(char::is_whitespace)
            && icon.chars().count() <= WIRE_NOTIFICATION_ICON_URL_MAX_CHARS;
    }
    if icon.chars().count() > WIRE_NOTIFICATION_ICON_PATH_MAX_CHARS {
        return false;
    }
    is_absolute_path(icon)
}

/// 本地绝对路径：Windows 盘符、UNC 与 POSIX 根路径三种形态。
fn is_absolute_path(icon: &str) -> bool {
    let mut chars = icon.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first == '/' {
        return icon.len() > 1;
    }
    if first == '\\' {
        return icon.starts_with("\\\\") && icon.len() > 2;
    }
    if !first.is_ascii_alphabetic() {
        return false;
    }
    matches!(chars.next(), Some(':')) && matches!(chars.next(), Some('/' | '\\'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_event_serializes_camel_case_and_skips_optional_fields() {
        let event = WireNotificationEvent {
            notification_id: "n-1".to_owned(),
            kind: WIRE_NOTIFICATION_KIND_NOTIFICATION.to_owned(),
            title: "codex".to_owned(),
            summary: "done".to_owned(),
            status: "running".to_owned(),
            icon: "tool/codex".to_owned(),
            wake: false,
            at_ms: 1,
            correlation_key: None,
            progress: Some(WireNotificationProgress {
                current: 3,
                total: Some(6),
                label: None,
            }),
            links: Vec::new(),
        };
        let value = serde_json::to_value(&event).expect("通知事件应可序列化");
        assert_eq!(value["notificationId"], "n-1");
        assert_eq!(value["atMs"], 1);
        assert!(value.get("correlationKey").is_none());
        assert!(value["progress"].get("label").is_none());
        assert!(value["links"].as_array().is_some_and(Vec::is_empty));
        let decoded: WireNotificationEvent =
            serde_json::from_value(value).expect("通知事件应可反序列化");
        assert_eq!(decoded, event);
    }

    #[test]
    fn enums_match_contract() {
        assert!(wire_notification_kind_is_valid("notification"));
        assert!(wire_notification_kind_is_valid("system_notice"));
        assert!(!wire_notification_kind_is_valid("notice"));
        assert!(wire_notification_status_is_valid("warning"));
        assert!(!wire_notification_status_is_valid("failed"));
        assert!(wire_notification_icon_is_valid("tool/opencode"));
        // 通用工具位：新增 CLI 不必改协议枚举，前端未注册的品牌回退到通用图标。
        assert!(wire_notification_icon_is_valid("tool/unknown"));
        assert_eq!(wire_notification_tool_name("tool/codex"), Some("codex"));
        assert!(!wire_notification_icon_is_valid("tool/"));
        assert!(!wire_notification_icon_is_valid("tool/Bad Name"));
        assert!(!wire_notification_icon_is_valid("tool/a b"));
        assert!(wire_notification_icon_is_valid(
            "https://example.com/codex.png"
        ));
        assert!(wire_notification_icon_is_valid("C:\\icons\\codex.png"));
        assert!(wire_notification_icon_is_valid("/opt/icons/codex.png"));
        assert!(!wire_notification_icon_is_valid(
            "data:image/png;base64,AAAA"
        ));
        assert!(!wire_notification_icon_is_valid("relative/codex.png"));
        assert!(!wire_notification_icon_is_valid(
            "https://example.com/a b.png"
        ));
    }
}
