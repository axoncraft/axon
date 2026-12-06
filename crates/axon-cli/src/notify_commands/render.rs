//! `axon notify` 中文文本输出。

use serde_json::Value;

/// 提交成功的人类可读回执。
#[must_use]
pub(crate) fn submit_text(value: &Value) -> String {
    let notification_id = value
        .get("notificationId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    format!("通知已提交：{notification_id}\n")
}

/// 撤回成功的人类可读回执。
#[must_use]
pub(crate) fn dismiss_text(value: &Value) -> String {
    let notification_id = value
        .get("notificationId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    format!("通知已撤回：{notification_id}\n")
}

/// 通知列表的人类可读投影。
pub(crate) fn list_text(value: &Value) -> Result<String, String> {
    let notifications = value
        .get("notifications")
        .and_then(Value::as_array)
        .ok_or_else(|| "通知列表响应缺少 notifications 数组".to_owned())?;
    if notifications.is_empty() {
        return Ok("暂无通知。\n".to_owned());
    }
    let mut out = String::new();
    for notification in notifications {
        out.push_str(&notification_line(notification));
        out.push('\n');
    }
    Ok(out)
}

fn notification_line(value: &Value) -> String {
    let icon = value.get("icon").and_then(Value::as_str).unwrap_or("info");
    let title = value
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let summary = value
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default();
    let status = status_label(
        value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("info"),
    );
    let wake = if value.get("wake").and_then(Value::as_bool).unwrap_or(false) {
        "已唤醒"
    } else {
        "进度"
    };
    let at = value
        .get("atMs")
        .and_then(Value::as_i64)
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|time| time.format("%H:%M").to_string())
        .unwrap_or_else(|| "--:--".to_owned());
    let progress = value
        .get("progress")
        .and_then(|progress| {
            let current = progress.get("current")?.as_u64()?;
            let total = progress.get("total").and_then(Value::as_u64);
            Some(match total {
                Some(total) => format!("{current}/{total}"),
                None => current.to_string(),
            })
        })
        .map(|progress| format!(" · {progress}"))
        .unwrap_or_default();
    let correlation = value
        .get("correlationKey")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .map(|key| format!(" · {key}"))
        .unwrap_or_default();
    format!(
        "[{}] {title} · {summary} · {at} · {status} · [{wake}]{progress}{correlation}",
        icon_label(icon)
    )
}

/// 列表里的图标只给简短标签：工具位显示名字，图片来源显示「图片」，其余原样。
fn icon_label(icon: &str) -> &str {
    if let Some(name) = icon.strip_prefix("tool/") {
        return name;
    }
    if icon.starts_with("http://") || icon.starts_with("https://") {
        return "图片";
    }
    let looks_like_path = match icon.chars().next() {
        Some('/') | Some('\\') => icon.len() > 1,
        Some(ch) if ch.is_ascii_alphabetic() => {
            icon.chars().nth(1) == Some(':') && matches!(icon.chars().nth(2), Some('/' | '\\'))
        }
        _ => false,
    };
    if looks_like_path { "图片" } else { icon }
}

fn status_label(status: &str) -> &'static str {
    match status {
        "running" => "进行中",
        "success" => "成功",
        "warning" => "警告",
        "error" => "失败",
        _ => "信息",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_contract_style_line() {
        let value = serde_json::json!({
            "notifications": [{
                "notificationId": "n-1",
                "icon": "tool/codex",
                "title": "Codex 进度",
                "summary": "编译完成",
                "status": "success",
                "wake": false,
                "atMs": 1_800_000_000_000_i64,
                "progress": { "current": 3, "total": 6 },
                "correlationKey": "task:1"
            }]
        });
        let text = list_text(&value).expect("列表应可渲染");
        assert!(text.contains("Codex 进度"));
        assert!(text.contains("成功"));
        assert!(text.contains("3/6"));
        assert!(text.contains("task:1"));
        assert!(!text.contains("—"));
    }

    #[test]
    fn icon_label_keeps_tool_name_and_folds_images() {
        assert_eq!(icon_label("tool/codex"), "codex");
        assert_eq!(icon_label("https://example.com/a.png"), "图片");
        assert_eq!(icon_label("C:\\icons\\a.png"), "图片");
        assert_eq!(icon_label("/opt/icons/a.png"), "图片");
        assert_eq!(icon_label("check"), "check");
    }
}
