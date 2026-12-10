use super::prompt_cache_tests::{
    anthropic_cache_control_count, has_reason, model_tool, test_prompt_cache_plan, tool_history,
};
use super::{
    AgentModelMessage, PROMPT_CACHE_CONTROL_TYPE_EPHEMERAL,
    PROMPT_CACHE_WIRE_REASON_TAIL_UNCACHEABLE, PROMPT_CACHE_WIRE_REASON_TOOL_SCHEMA_EMPTY,
    PromptCacheHintTarget, PromptCacheProviderWireFormat, PromptCacheProviderWireInput,
    PromptCacheProviderWireRuntime,
};

// 工具循环的断点覆盖：多步工具调用是命中率雪崩的现场，必须有机械断言钉住。
#[test]
fn prompt_cache_wire_skips_empty_tool_result_cache_control() {
    let plan = PromptCacheProviderWireRuntime.lower(&PromptCacheProviderWireInput {
        format: PromptCacheProviderWireFormat::AnthropicMessages,
        capabilities: axon_config::ProviderCapabilities::for_protocol(
            axon_config::PROVIDER_PROTOCOL_ANTHROPIC,
        ),
        supports_vision: true,
        messages: tool_history("call_search", "   ").into(),
        model_tools: Vec::new(),
        prompt_cache_plan: test_prompt_cache_plan(PromptCacheProviderWireFormat::AnthropicMessages),
    });

    assert_eq!(
        plan.anthropic_messages[1]["content"][0]["type"],
        "tool_result"
    );
    // 空输出的工具结果没有可缓存正文，断点回补到上一条 tool_use 消息上。
    assert!(
        plan.anthropic_messages[1]["content"][0]
            .get("cache_control")
            .is_none()
    );
    assert_eq!(plan.anthropic_messages[0]["content"][0]["type"], "tool_use");
    assert_eq!(
        plan.anthropic_messages[0]["content"][0]["cache_control"]["type"],
        PROMPT_CACHE_CONTROL_TYPE_EPHEMERAL
    );
    assert!(
        plan.applied_hints
            .contains(&PromptCacheHintTarget::RecentMessageTail)
    );
    assert!(has_reason(
        &plan.reasons,
        PROMPT_CACHE_WIRE_REASON_TOOL_SCHEMA_EMPTY
    ));
}

#[test]
fn prompt_cache_wire_projects_anthropic_tool_use_blocks_from_metadata() {
    let plan = PromptCacheProviderWireRuntime.lower(&PromptCacheProviderWireInput {
        format: PromptCacheProviderWireFormat::AnthropicMessages,
        capabilities: axon_config::ProviderCapabilities::for_protocol(
            axon_config::PROVIDER_PROTOCOL_ANTHROPIC,
        ),
        supports_vision: true,
        messages: vec![
            AgentModelMessage::text("assistant", "").with_tool_calls(vec![
                crate::AgentModelToolCallMetadata {
                    id: "call_search".to_owned(),
                    name: "builtin_search".to_owned(),
                    input: r#"{"query":"panic"}"#.into(),
                },
            ]),
        ]
        .into(),
        model_tools: Vec::new(),
        prompt_cache_plan: test_prompt_cache_plan(PromptCacheProviderWireFormat::AnthropicMessages),
    });

    assert_eq!(plan.anthropic_messages[0]["role"], "assistant");
    assert_eq!(plan.anthropic_messages[0]["content"][0]["type"], "tool_use");
    assert_eq!(
        plan.anthropic_messages[0]["content"][0]["id"],
        "call_search"
    );
    assert_eq!(
        plan.anthropic_messages[0]["content"][0]["name"],
        "builtin_search"
    );
    assert_eq!(
        plan.anthropic_messages[0]["content"][0]["input"]["query"],
        "panic"
    );
    // 纯 tool_use 消息是多步工具循环里的主要历史载体，断点必须落在最后一个 tool_use 块上。
    assert_eq!(
        plan.anthropic_messages[0]["content"][0]["cache_control"]["type"],
        PROMPT_CACHE_CONTROL_TYPE_EPHEMERAL
    );
    assert!(
        plan.applied_hints
            .contains(&PromptCacheHintTarget::RecentMessageTail)
    );
    assert!(!has_reason(
        &plan.reasons,
        PROMPT_CACHE_WIRE_REASON_TAIL_UNCACHEABLE
    ));
    assert!(has_reason(
        &plan.reasons,
        PROMPT_CACHE_WIRE_REASON_TOOL_SCHEMA_EMPTY
    ));
}

#[test]
fn prompt_cache_wire_caches_tool_result_breakpoints() {
    let plan = PromptCacheProviderWireRuntime.lower(&PromptCacheProviderWireInput {
        format: PromptCacheProviderWireFormat::AnthropicMessages,
        capabilities: axon_config::ProviderCapabilities::for_protocol(
            axon_config::PROVIDER_PROTOCOL_ANTHROPIC,
        ),
        supports_vision: true,
        messages: tool_history("call_search", "status=completed").into(),
        model_tools: Vec::new(),
        prompt_cache_plan: test_prompt_cache_plan(PromptCacheProviderWireFormat::AnthropicMessages),
    });

    assert_eq!(plan.anthropic_messages[1]["role"], "user");
    assert_eq!(
        plan.anthropic_messages[1]["content"][0]["type"],
        "tool_result"
    );
    assert_eq!(
        plan.anthropic_messages[1]["content"][0]["tool_use_id"],
        "call_search"
    );
    assert_eq!(
        plan.anthropic_messages[1]["content"][0]["content"],
        "status=completed"
    );
    assert_eq!(
        plan.anthropic_messages[1]["content"][0]["cache_control"]["type"],
        PROMPT_CACHE_CONTROL_TYPE_EPHEMERAL
    );
    assert!(
        plan.applied_hints
            .contains(&PromptCacheHintTarget::RecentMessageTail)
    );
    assert!(has_reason(
        &plan.reasons,
        PROMPT_CACHE_WIRE_REASON_TOOL_SCHEMA_EMPTY
    ));
}

/// 多步工具循环是命中率雪崩的现场：断点必须覆盖到工具历史尾部，而不是死锁在首条 user 上。
#[test]
fn prompt_cache_wire_covers_multi_step_tool_loop_with_rolling_breakpoints() {
    let mut messages = vec![
        AgentModelMessage::text("system", "system prompt"),
        AgentModelMessage::text("user", "把仓库跑通"),
    ];
    for index in 0..3 {
        messages.extend(tool_history(
            &format!("call_{index}"),
            &format!("第 {index} 步输出"),
        ));
    }
    let plan = PromptCacheProviderWireRuntime.lower(&PromptCacheProviderWireInput {
        format: PromptCacheProviderWireFormat::AnthropicMessages,
        capabilities: axon_config::ProviderCapabilities::for_protocol(
            axon_config::PROVIDER_PROTOCOL_ANTHROPIC,
        ),
        supports_vision: true,
        messages: messages.into(),
        model_tools: vec![model_tool()],
        prompt_cache_plan: test_prompt_cache_plan(PromptCacheProviderWireFormat::AnthropicMessages),
    });

    // 断点预算 4 一分为四：system 1 + 工具 schema 1 + 滚动尾 2。
    assert_eq!(anthropic_cache_control_count(&plan), 4);
    // 倒数第二条消息是最后一个 tool_use 的 assistant 消息，断点落在它的最后一个块上：
    // 该块之前（含全部工具历史）都进入可命中前缀。
    let pre_tail = plan.anthropic_messages[plan.anthropic_messages.len() - 2]["content"]
        .as_array()
        .expect("Anthropic content blocks");
    let last_block = pre_tail.last().expect("最后一个块");
    assert_eq!(last_block["type"], "tool_use");
    assert_eq!(
        last_block["cache_control"]["type"],
        PROMPT_CACHE_CONTROL_TYPE_EPHEMERAL
    );
    // 最新一条工具结果同样打 WRITE 断点。
    let latest = plan.anthropic_messages.last().expect("最新消息")["content"]
        .as_array()
        .expect("Anthropic content blocks");
    assert_eq!(latest[0]["type"], "tool_result");
    assert_eq!(
        latest[0]["cache_control"]["type"],
        PROMPT_CACHE_CONTROL_TYPE_EPHEMERAL
    );
}
