//! 用户手动终止一条正在执行的工具调用（前台 shell / 检索）。
//!
//! 走工作台扩展面的单工具终止入口：服务端只置位该工具调用的子取消令牌，
//! 不中断本轮与同轮其它工具；被终止的调用以「用户已手动终止」的回执回到模型。
//! 回执里的 `cancelled` 是服务端真实结论：调用已结束或不存在时返回 false，
//! 调用方不得据此假装终止成功。

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::conversation::wire::SESSIONS_PATH;
use crate::gateway;

/// 单工具终止回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCancelReceipt {
    /// 目标车道。
    pub session_id: String,
    /// 被终止的工具调用 partId。
    pub part_id: String,
    /// 是否命中正在执行的工具调用并受理终止。
    pub cancelled: bool,
}

/// 手动终止某条车道上正在执行的一项工具调用。
pub fn cancel_tool(session_id: &str, part_id: &str) -> Result<ToolCancelReceipt, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err("车道标识不能为空".to_string());
    }
    let part_id = part_id.trim();
    if part_id.is_empty() {
        return Err("工具调用标识不能为空".to_string());
    }
    let path = format!(
        "{SESSIONS_PATH}/{session_id}/tool-calls/{}/cancel",
        part_id_segment(part_id)
    );
    let payload = gateway::post_json_at(&path, &serde_json::json!({}))?;
    serde_json::from_value::<ToolCancelReceipt>(payload)
        .map_err(|error| format!("解析工具终止回执失败：{error}"))
}

/// 工具调用 partId 在 URL 里的写法：`tool-part:stream:7:0:call-1` 整体编成一个路径段。
fn part_id_segment(part_id: &str) -> String {
    let mut encoded = String::with_capacity(part_id.len());
    for byte in part_id.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    #[test]
    fn empty_identifiers_are_rejected_before_any_request() {
        assert!(super::cancel_tool("  ", "tool-part:1").is_err());
        assert!(super::cancel_tool("session-1", "  ").is_err());
    }

    #[test]
    fn part_id_is_encoded_into_one_url_segment() {
        assert_eq!(
            super::part_id_segment("tool-part:stream:7:0:call-1"),
            "tool-part%3Astream%3A7%3A0%3Acall-1"
        );
        assert_eq!(super::part_id_segment("a/b"), "a%2Fb");
        assert_eq!(super::part_id_segment("a%20b"), "a%2520b");
    }
}
