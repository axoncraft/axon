//! 客户端直达深链生成与解析（`axon://session/<sessionId>` 与 `axon://action/<action>`）。

use url::Url;

/// 桌面图标快捷方式与系统直达支持的受控动作白名单。
const SUPPORTED_ACTIONS: &[&str] = &["new-chat", "voice-call", "goals"];

/// 移动端/桌面端通知点击后的目标会话定位信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeepLinkTarget {
    /// 目标会话 ID。
    pub session_id: String,
    /// 可选交互 ID。
    pub interaction_id: Option<String>,
    /// 可选回合 ID。
    pub turn_id: Option<String>,
    /// 可选提问 call ID。
    pub call_id: Option<String>,
}

/// 构造规范的 `axon://session/<sessionId>` 直达深链。
#[must_use]
pub fn build_session_deep_link(target: &DeepLinkTarget) -> String {
    let mut url = Url::parse("axon://session").expect("valid static axon scheme");
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.push(target.session_id.trim());
    }
    {
        let mut query = url.query_pairs_mut();
        if let Some(id) = target
            .interaction_id
            .as_deref()
            .map(str::trim)
            .filter(|val| !val.is_empty())
        {
            query.append_pair("interactionId", id);
        }
        if let Some(id) = target
            .turn_id
            .as_deref()
            .map(str::trim)
            .filter(|val| !val.is_empty())
        {
            query.append_pair("turnId", id);
        }
        if let Some(id) = target
            .call_id
            .as_deref()
            .map(str::trim)
            .filter(|val| !val.is_empty())
        {
            query.append_pair("callId", id);
        }
    }
    if url.query().is_some_and(str::is_empty) {
        url.set_query(None);
    }
    url.into()
}

/// 解析并校验 `axon://session/<sessionId>` 深链。
///
/// # Errors
///
/// 协议不是 `axon://session/...` 或缺少有效会话 ID 时返回中文错误说明。
pub fn parse_deep_link(raw: &str) -> Result<DeepLinkTarget, String> {
    let parsed = Url::parse(raw.trim()).map_err(|_| "无效的深度链接 URL".to_owned())?;
    if parsed.scheme() != "axon" || parsed.host_str() != Some("session") {
        return Err("仅支持 axon://session/... 协议深度链接".to_owned());
    }
    let Some(mut segments) = parsed.path_segments() else {
        return Err("深度链接缺少会话标识".to_owned());
    };
    let raw_session = segments
        .next()
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .ok_or_else(|| "深度链接中的 sessionId 不能为空".to_owned())?;
    if segments.any(|extra| !extra.trim().is_empty()) {
        return Err("深度链接包含多余路径段".to_owned());
    }

    let session_id = percent_decode_strict(raw_session)?;
    let mut interaction_id = None;
    let mut turn_id = None;
    let mut call_id = None;
    for (key, value) in parsed.query_pairs() {
        let cleaned = value.trim();
        if cleaned.is_empty() {
            continue;
        }
        match key.as_ref() {
            "interactionId" => interaction_id = Some(cleaned.to_owned()),
            "turnId" => turn_id = Some(cleaned.to_owned()),
            "callId" => call_id = Some(cleaned.to_owned()),
            _ => {}
        }
    }

    Ok(DeepLinkTarget {
        session_id,
        interaction_id,
        turn_id,
        call_id,
    })
}

/// 解析并校验 `axon://action/<action>` 快捷动作深链（如 Android 桌面长按快捷方式）。
///
/// # Errors
///
/// 协议不是 `axon://action/...` 或动作名不在受控白名单时返回中文错误说明。
pub fn parse_action_deep_link(raw: &str) -> Result<String, String> {
    let parsed = Url::parse(raw.trim()).map_err(|_| "无效的深度链接 URL".to_owned())?;
    if parsed.scheme() != "axon" || parsed.host_str() != Some("action") {
        return Err("仅支持 axon://action/... 快捷动作深度链接".to_owned());
    }
    let Some(mut segments) = parsed.path_segments() else {
        return Err("快捷动作深度链接缺少动作名称".to_owned());
    };
    let action = segments
        .next()
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .ok_or_else(|| "快捷动作名称不能为空".to_owned())?;
    if segments.any(|extra| !extra.trim().is_empty()) {
        return Err("快捷动作深度链接包含多余路径段".to_owned());
    }
    if !SUPPORTED_ACTIONS.contains(&action) {
        return Err(format!("不支持的快捷动作：{action}"));
    }
    Ok(action.to_owned())
}

fn percent_decode_strict(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            if idx + 2 >= bytes.len() {
                return Err("深度链接 sessionId 百分号编码不完整".to_owned());
            }
            let hi = hex_nibble(bytes[idx + 1])?;
            let lo = hex_nibble(bytes[idx + 2])?;
            decoded.push((hi << 4) | lo);
            idx += 3;
        } else {
            decoded.push(bytes[idx]);
            idx += 1;
        }
    }
    let text = String::from_utf8(decoded)
        .map_err(|_| "深度链接 sessionId 包含无效 UTF-8 字节".to_owned())?;
    if text.chars().any(char::is_control) {
        return Err("深度链接 sessionId 包含控制字符".to_owned());
    }
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('\\') {
        return Err("深度链接 sessionId 包含非法字符".to_owned());
    }
    Ok(trimmed.to_owned())
}

fn hex_nibble(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err("深度链接 sessionId 包含非法十六进制转义".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_parses_session_deep_link_roundtrip() {
        let target = DeepLinkTarget {
            session_id: "sess 01".to_owned(),
            interaction_id: Some("int-9".to_owned()),
            turn_id: Some("turn-3".to_owned()),
            call_id: Some("call/a".to_owned()),
        };
        let uri = build_session_deep_link(&target);
        assert!(uri.starts_with("axon://session/sess%2001?"));
        let decoded = parse_deep_link(&uri).unwrap();
        assert_eq!(decoded.session_id, "sess 01");
        assert_eq!(decoded.interaction_id.as_deref(), Some("int-9"));
        assert_eq!(decoded.turn_id.as_deref(), Some("turn-3"));
        assert_eq!(decoded.call_id.as_deref(), Some("call/a"));
    }

    #[test]
    fn rejects_non_axon_schemes_and_missing_session_id() {
        assert!(parse_deep_link("https://session/s-1").is_err());
        assert!(parse_deep_link("axon://other/s-1").is_err());
        assert!(parse_deep_link("axon://session/").is_err());
        assert!(parse_deep_link("axon://session/sess%ZZ").is_err());
        assert!(parse_deep_link("axon://session/sess%2Fevil").is_err());
        assert!(parse_deep_link("axon://session/sess%0A").is_err());
    }

    #[test]
    fn parses_supported_action_deep_links_and_rejects_unknown_ones() {
        assert_eq!(
            parse_action_deep_link("axon://action/new-chat").unwrap(),
            "new-chat"
        );
        assert_eq!(
            parse_action_deep_link("axon://action/voice-call").unwrap(),
            "voice-call"
        );
        assert_eq!(
            parse_action_deep_link("axon://action/goals").unwrap(),
            "goals"
        );
        assert!(parse_action_deep_link("axon://action/").is_err());
        assert!(parse_action_deep_link("axon://action/unknown").is_err());
        assert!(parse_action_deep_link("axon://action/new-chat/extra").is_err());
        assert!(parse_action_deep_link("axon://session/s-1").is_err());
    }
}
