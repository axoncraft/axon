//! 注入块的内容级去重。
//!
//! 每轮重算的路由提示与线索块如果与历史里最后一份逐字节相同，再注入一次不会改变
//! 模型判断，只会让本轮新增的尾巴变长。判据只有一条：同标记注入块里最新的那一条
//! 是否与候选完全一致；一致即跳过，不一致（或从未出现过）才注入。

use axon_agent_runtime::{
    AgentModelMessage, AgentModelPayload, PromptFragment, WORKSPACE_INSTRUCTIONS_START_MARKER,
};

const CLOCK_CONTEXT_MARKER: &str = "<clock-context>";

/// 历史里最后一份同标记的注入块是否与候选 fragment 逐字节一致。
pub(crate) fn context_block_already_replayed(
    history: &[AgentModelMessage],
    fragment: &dyn PromptFragment,
) -> bool {
    let (start_marker, _) = fragment.markers();
    context_block_matches(history, start_marker, &fragment.render())
}

/// 过滤掉已在历史里逐字节出现过的那批 fragment。
pub(crate) fn filter_replayed_fragments(
    history: &[AgentModelMessage],
    fragments: Vec<Box<dyn PromptFragment>>,
) -> Vec<Box<dyn PromptFragment>> {
    fragments
        .into_iter()
        .filter(|fragment| !context_block_already_replayed(history, fragment.as_ref()))
        .collect()
}

/// 同上的消息版本：按块类型提取标记，兼容无独立起止标签的 `AGENTS.md` 注入。
pub(crate) fn context_message_already_replayed(
    history: &[AgentModelMessage],
    message: &AgentModelMessage,
) -> bool {
    let marker = context_block_marker(&message.content);
    context_block_matches(history, marker, &message.content)
}

/// 跨轮移除与既有前缀逐字节重复的注入上下文，避免每多聊一轮就把固定上下文再追加一份。
///
/// 始终保留 `<clock-context>`（每轮都会刷新的轻量时间块）；同时严格校验切片边界与
/// `injected_context_messages` 一致，避免在非标准消息序列上错删。
pub(crate) fn dedupe_payload_injected_context(payload: &mut AgentModelPayload) {
    let injected_count = payload.injected_context_messages.len();
    if injected_count == 0 {
        return;
    }
    let Some(injected_end) = payload.messages.len().checked_sub(1) else {
        return;
    };
    let Some(injected_start) = injected_end.checked_sub(injected_count) else {
        return;
    };
    if injected_start == 0
        || payload.messages[injected_start..injected_end] != payload.injected_context_messages[..]
    {
        return;
    }

    let kept = {
        let prefix = &payload.messages[..injected_start];
        payload
            .injected_context_messages
            .iter()
            .filter(|message| {
                is_clock_context_message(message)
                    || !context_message_already_replayed(prefix, message)
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    if kept.len() == injected_count {
        return;
    }
    payload.injected_context_messages = kept.clone();
    payload.messages.splice(injected_start..injected_end, kept);
}

fn is_clock_context_message(message: &AgentModelMessage) -> bool {
    context_block_marker(&message.content) == CLOCK_CONTEXT_MARKER
}

fn context_block_marker(content: &str) -> &str {
    let trimmed = content.trim_start();
    if trimmed.starts_with(WORKSPACE_INSTRUCTIONS_START_MARKER) {
        return WORKSPACE_INSTRUCTIONS_START_MARKER;
    }
    trimmed.split('\n').next().unwrap_or_default().trim()
}

fn context_block_matches(history: &[AgentModelMessage], marker: &str, candidate: &str) -> bool {
    if marker.is_empty() {
        return false;
    }
    history
        .iter()
        .rev()
        .find(|message| is_context_dedupe_candidate(message) && message.content.contains(marker))
        .is_some_and(|message| message.content.trim() == candidate.trim())
}

fn is_context_dedupe_candidate(message: &AgentModelMessage) -> bool {
    message.kind == axon_agent_runtime::AgentModelMessageKind::InjectedContext
        || (matches!(message.role.as_str(), "developer" | "system")
            && message.source == axon_agent_runtime::AgentModelMessageSource::Context)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn injected(content: &str) -> AgentModelMessage {
        AgentModelMessage::injected_context("developer", content)
    }

    /// 与历史里最新一份同标记块一致时不再重复注入。
    #[test]
    fn identical_block_is_skipped() {
        let history = vec![
            injected("<memory-thread-context>\n旧线索\n</memory-thread-context>"),
            injected("<memory-thread-context>\n周报\n</memory-thread-context>"),
        ];
        let candidate = injected("<memory-thread-context>\n周报\n</memory-thread-context>");
        assert!(context_message_already_replayed(&history, &candidate));
    }

    /// 内容变化时必须重新注入，判据只看最新一份。
    #[test]
    fn changed_block_is_replayed() {
        let history = vec![
            injected("<memory-thread-context>\n周报\n</memory-thread-context>"),
            injected("<memory-thread-context>\n周报收尾\n</memory-thread-context>"),
        ];
        let candidate = injected("<memory-thread-context>\n周报\n</memory-thread-context>");
        assert!(
            !context_message_already_replayed(&history, &candidate),
            "判据必须只看最新一份同标记块"
        );
    }

    /// 从未出现过的块必须注入。
    #[test]
    fn absent_block_is_replayed() {
        let history = vec![injected("<other-context>别的块</other-context>")];
        let candidate = injected("<memory-thread-context>\n周报\n</memory-thread-context>");
        assert!(!context_message_already_replayed(&history, &candidate));
    }

    /// fragment 路径：渲染结果与落库内容同形时才判定为已回放。
    #[test]
    fn fragment_path_compares_rendered_block() {
        let fragment = ProbeFragment::new("周报");
        let rendered = fragment.render();
        let history = vec![
            injected("<probe-context>\n旧内容\n</probe-context>"),
            injected(&rendered),
        ];
        assert!(context_block_already_replayed(&history, &fragment));
        assert!(!context_block_already_replayed(&[], &fragment));
    }

    #[test]
    fn workspace_instructions_match_latest_across_workspace_switches() {
        let workspace_a = injected("# AGENTS.md instructions for /ws/a\n\n<INSTRUCTIONS>\nA\n");
        let workspace_b = injected("# AGENTS.md instructions for /ws/b\n\n<INSTRUCTIONS>\nB\n");
        assert!(context_message_already_replayed(
            std::slice::from_ref(&workspace_a),
            &workspace_a
        ));
        assert!(!context_message_already_replayed(
            &[workspace_a.clone(), workspace_b],
            &workspace_a
        ));
    }

    #[test]
    fn assistant_or_user_mentioning_marker_does_not_break_dedupe() {
        let agents = injected("# AGENTS.md instructions for /ws/a\n\n<INSTRUCTIONS>\nA\n");
        let skills = injected("<available-skills-context>\n- review\n</available-skills-context>");
        let history = vec![
            agents.clone(),
            skills.clone(),
            AgentModelMessage::text("user", "请检查 <available-skills-context>"),
            AgentModelMessage::text(
                "assistant",
                "已检查 # AGENTS.md instructions 与 <available-skills-context>",
            ),
        ];

        assert!(context_message_already_replayed(&history, &agents));
        assert!(context_message_already_replayed(&history, &skills));
    }

    #[test]
    fn dedupe_payload_injected_context_skips_replayed_blocks_and_keeps_clock() {
        let stable = AgentModelMessage::context("system", "system");
        let agents = injected("# AGENTS.md instructions for /ws/a\n\n<INSTRUCTIONS>\nA\n");
        let skills = injected("<available-skills-context>\n- review\n</available-skills-context>");
        let clock = injected("<clock-context>\nnow: 1\n</clock-context>");
        let user = AgentModelMessage::text("user", "第二轮");
        let mut payload = AgentModelPayload {
            messages: vec![
                stable,
                agents.clone(),
                skills.clone(),
                AgentModelMessage::text("user", "第一轮"),
                AgentModelMessage::text("assistant", "第一轮答复"),
                agents.clone(),
                skills.clone(),
                clock.clone(),
                user.clone(),
            ],
            model_tools: Vec::new(),
            context_section_count: 0,
            agent_pane_included: true,
            injected_context_messages: vec![agents, skills, clock.clone()],
        };

        dedupe_payload_injected_context(&mut payload);

        assert_eq!(payload.injected_context_messages, vec![clock.clone()]);
        assert_eq!(payload.messages.len(), 7);
        assert_eq!(payload.messages[5], clock);
        assert_eq!(payload.messages[6], user);
    }

    #[derive(Debug)]
    struct ProbeFragment {
        content: String,
    }

    impl ProbeFragment {
        fn new(content: &str) -> Self {
            Self {
                content: content.to_owned(),
            }
        }
    }

    impl PromptFragment for ProbeFragment {
        fn metadata(&self) -> axon_agent_runtime::PromptFragmentMetadata {
            axon_agent_runtime::PromptFragmentMetadata::dynamic_unbudgeted_developer()
        }

        fn markers(&self) -> (&'static str, &'static str) {
            Self::type_markers()
        }

        fn type_markers() -> (&'static str, &'static str) {
            ("<probe-context>", "</probe-context>")
        }

        fn body(&self) -> String {
            format!("\n{}\n", self.content)
        }
    }
}
