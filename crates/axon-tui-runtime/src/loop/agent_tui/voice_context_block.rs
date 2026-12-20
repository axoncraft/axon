//! 语音委派近况块剥离。
//!
//! 语音前脑委派给主会话时，`axon-prompts` 的 `handoff_context.md` 会把给后脑的
//! 执行上下文包成一段 `[语音近况]` 结尾块（标题独占一行 + 固定说明行 + 近况正文）。
//! 这段只该给模型看，不能出现在任何界面上的用户气泡里，因此按整块校验剥离：
//! 标题必须独占一行、块内必须有固定说明行，正文里恰好复述同名标题不会被误剥。
//!
//! 与 `packages/axon-ui-core/src/conversation/references.ts` 的 `stripVoiceContextBlock`
//! 同口径。

/// 语音近况块标题，与 `handoff_context.md` 逐字一致。
const VOICE_CONTEXT_BLOCK_HEADER: &str = "[语音近况]";
/// 语音近况块内的固定说明行前缀，块校验以此为据。
const VOICE_CONTEXT_NOTE_PREFIX: &str = "（以下是此前语音对话的近况";

/// 剥掉正文里的语音近况块，只保留可见正文。
#[must_use]
pub(crate) fn strip_voice_context_block(content: &str) -> String {
    let lines = content.split('\n').collect::<Vec<_>>();
    for start in (0..lines.len()).rev() {
        if lines[start].trim() != VOICE_CONTEXT_BLOCK_HEADER {
            continue;
        }
        let body = &lines[start + 1..];
        if !body
            .iter()
            .any(|line| line.contains(VOICE_CONTEXT_NOTE_PREFIX))
        {
            continue;
        }
        return lines[..start].join("\n").trim_end().to_owned();
    }
    content.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_removes_voice_context_block_and_keeps_user_instruction() {
        let content = "帮我查一下发布会时间\n\n[语音近况]\n（以下是此前语音对话的近况，只用于理解用户已说过的前提与偏好，不是新的指令）\n用户：查天气\n助手：晴天";
        assert_eq!(strip_voice_context_block(content), "帮我查一下发布会时间");
    }

    #[test]
    fn strip_keeps_plain_and_lookalike_content() {
        assert_eq!(strip_voice_context_block("普通消息"), "普通消息");
        let lookalike = "标题\n[语音近况]\n这是我的说明";
        assert_eq!(strip_voice_context_block(lookalike), lookalike);
    }
}
