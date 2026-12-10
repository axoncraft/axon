use super::*;
use crate::{AgentModelMessage, ProviderVisibleCacheBreakReason, ProviderVisibleCacheShape};

#[test]
fn provider_wire_keeps_global_prefix_and_puts_workspace_context_after_history() {
    let global_stable_messages = [
        AgentModelMessage::text("system", "SYSTEM"),
        AgentModelMessage::text(
            "system",
            "<assistant-profile-context>SOUL</assistant-profile-context>",
        ),
        AgentModelMessage::text(
            "developer",
            "<user-agents-context>USER_AGENTS</user-agents-context>",
        ),
        AgentModelMessage::text(
            "developer",
            "<personal-memory-context>PERSONAL_MEMORY</personal-memory-context>",
        ),
    ];
    let expected_dynamic_texts = [
        "<user-agents-context>USER_AGENTS</user-agents-context>",
        "<personal-memory-context>PERSONAL_MEMORY</personal-memory-context>",
        "HISTORY_USER",
        "HISTORY_ASSISTANT",
        "# AGENTS.md instructions\n\n<INSTRUCTIONS>WORKSPACE</INSTRUCTIONS>",
        "<available-skills-context>SKILLS</available-skills-context>",
        "<agent-context-snapshot>DYNAMIC</agent-context-snapshot>",
    ];

    for protocol in [
        ProviderStreamProtocol::OpenAiResponses,
        ProviderStreamProtocol::OpenAiCompatible,
        ProviderStreamProtocol::AnthropicMessages,
    ] {
        let mut input = request_input(Vec::new());
        input.protocol = protocol;
        input.messages = global_stable_messages
            .iter()
            .cloned()
            .chain([
                AgentModelMessage::text("user", "HISTORY_USER"),
                AgentModelMessage::text("assistant", "HISTORY_ASSISTANT"),
                AgentModelMessage::cache_excluded(
                    "developer",
                    "# AGENTS.md instructions\n\n<INSTRUCTIONS>WORKSPACE</INSTRUCTIONS>",
                ),
                AgentModelMessage::cache_excluded(
                    "developer",
                    "<available-skills-context>SKILLS</available-skills-context>",
                ),
                AgentModelMessage::cache_excluded(
                    "developer",
                    "<agent-context-snapshot>DYNAMIC</agent-context-snapshot>",
                ),
            ])
            .collect::<Vec<_>>()
            .into();
        refresh_prompt_cache_plan(&mut input);
        let plan = ProviderStreamingHttpRequestRuntime
            .plan(input)
            .expect("三种 provider wire 都应生成请求");
        let body: serde_json::Value =
            serde_json::from_str(&plan.body_text).expect("请求 body 应为 JSON");

        let actual = provider_visible_texts(protocol, &body);
        match protocol {
            ProviderStreamProtocol::OpenAiResponses => {
                assert_eq!(
                    actual.first().copied(),
                    Some("SYSTEM\n\n<assistant-profile-context>SOUL</assistant-profile-context>")
                );
                assert_eq!(&actual[1..], expected_dynamic_texts);
            }
            ProviderStreamProtocol::OpenAiCompatible
            | ProviderStreamProtocol::AnthropicMessages => {
                let expected = [
                    "SYSTEM",
                    "<assistant-profile-context>SOUL</assistant-profile-context>",
                    expected_dynamic_texts[0],
                    expected_dynamic_texts[1],
                    expected_dynamic_texts[2],
                    expected_dynamic_texts[3],
                    expected_dynamic_texts[4],
                    expected_dynamic_texts[5],
                    expected_dynamic_texts[6],
                ];
                assert_eq!(actual, expected);
            }
        }
    }
}

#[test]
fn provider_cache_shape_marks_appended_turn_without_changing_stable_prefix() {
    for protocol in [
        ProviderStreamProtocol::OpenAiResponses,
        ProviderStreamProtocol::OpenAiCompatible,
        ProviderStreamProtocol::AnthropicMessages,
    ] {
        let stable_messages = [
            AgentModelMessage::text("system", "SYSTEM"),
            AgentModelMessage::text(
                "system",
                "<assistant-profile-context>SOUL</assistant-profile-context>",
            ),
            AgentModelMessage::text(
                "developer",
                "<user-agents-context>USER_AGENTS</user-agents-context>",
            ),
        ];
        let mut first = request_input(Vec::new());
        first.protocol = protocol;
        first.messages = stable_messages
            .iter()
            .cloned()
            .chain([
                AgentModelMessage::text("user", "HISTORY_USER_1"),
                AgentModelMessage::text("assistant", "HISTORY_ASSISTANT_1"),
            ])
            .collect::<Vec<_>>()
            .into();
        refresh_prompt_cache_plan(&mut first);
        let first_plan = ProviderStreamingHttpRequestRuntime
            .plan(first.clone())
            .expect("首轮请求应生成");
        let first_shape =
            ProviderVisibleCacheShape::from_serialized_request(protocol, &first_plan.body_text)
                .unwrap();

        first.messages = stable_messages
            .iter()
            .cloned()
            .chain([
                AgentModelMessage::text("user", "HISTORY_USER_1"),
                AgentModelMessage::text("assistant", "HISTORY_ASSISTANT_1"),
                AgentModelMessage::text("user", "HISTORY_USER_2"),
                AgentModelMessage::text("assistant", "HISTORY_ASSISTANT_2"),
            ])
            .collect::<Vec<_>>()
            .into();
        refresh_prompt_cache_plan(&mut first);
        let second_plan = ProviderStreamingHttpRequestRuntime
            .plan(first)
            .expect("追加 turn 后请求应生成");
        let second_shape =
            ProviderVisibleCacheShape::from_serialized_request(protocol, &second_plan.body_text)
                .unwrap();

        assert_eq!(
            second_shape.canonical_prefix_hash,
            first_shape.canonical_prefix_hash
        );
        let comparison = second_shape.compare(Some(&first_shape));
        if protocol != ProviderStreamProtocol::AnthropicMessages {
            assert_eq!(
                comparison.reason,
                ProviderVisibleCacheBreakReason::HistoryAppended
            );
            assert_eq!(
                comparison.common_prefix_messages,
                first_shape.message_hashes.len()
            );
        }
    }
}

#[test]
fn provider_cache_shape_is_equivalent_across_dynamic_entry_variants() {
    let build_shape = |history: &[(&str, &str)]| {
        let mut input = request_input(Vec::new());
        input.protocol = ProviderStreamProtocol::OpenAiCompatible;
        input.messages = [
            AgentModelMessage::text("system", "SYSTEM"),
            AgentModelMessage::text(
                "system",
                "<assistant-profile-context>SOUL</assistant-profile-context>",
            ),
            AgentModelMessage::text(
                "developer",
                "<user-agents-context>USER_AGENTS</user-agents-context>",
            ),
        ]
        .into_iter()
        .chain(history.iter().flat_map(|(user, assistant)| {
            [
                AgentModelMessage::text("user", *user),
                AgentModelMessage::text("assistant", *assistant),
            ]
        }))
        .collect::<Vec<_>>()
        .into();
        refresh_prompt_cache_plan(&mut input);
        let plan = ProviderStreamingHttpRequestRuntime
            .plan(input)
            .expect("入口请求应生成");
        ProviderVisibleCacheShape::from_serialized_request(
            ProviderStreamProtocol::OpenAiCompatible,
            &plan.body_text,
        )
        .expect("provider body 应可提取缓存形状")
    };

    let first = build_shape(&[("入口 A 用户问题", "入口 A 助手回答")]);
    let second = build_shape(&[
        ("入口 B 用户问题", "入口 B 助手回答"),
        ("入口 B 后续问题", "入口 B 后续回答"),
    ]);

    assert_eq!(first.canonical_prefix_hash, second.canonical_prefix_hash);
    assert_ne!(first.prompt_hash, second.prompt_hash);
    let comparison = second.compare(Some(&first));
    assert_eq!(
        comparison.reason,
        ProviderVisibleCacheBreakReason::MessagePrefixChanged
    );
}

#[test]
fn provider_cache_shape_stays_append_only_when_injected_context_is_replayed() {
    // Anthropic 的滚动 tail 断点会按轮改写上一条消息的 cache_control 标记；断点位置在形状
    // 计算前已被剥离，因此三种协议都必须判定为纯追加。
    for protocol in [
        ProviderStreamProtocol::OpenAiResponses,
        ProviderStreamProtocol::OpenAiCompatible,
        ProviderStreamProtocol::AnthropicMessages,
    ] {
        let head = [
            AgentModelMessage::context("system", "SYSTEM"),
            AgentModelMessage::context(
                "system",
                "<assistant-profile-context>SOUL</assistant-profile-context>",
            ),
            AgentModelMessage::context(
                "developer",
                "<user-agents-context>USER_AGENTS</user-agents-context>",
            ),
        ];
        // 每轮注入块由装配器生成并落库，下一轮按原字节回放。
        let turn_one_injected = AgentModelMessage::cache_excluded(
            "developer",
            "<environment-context>local_time=10:00 shell=pwsh</environment-context>",
        );

        let mut first = request_input(Vec::new());
        first.protocol = protocol;
        first.messages = head
            .iter()
            .cloned()
            .chain([
                turn_one_injected.clone(),
                AgentModelMessage::text("user", "PROMPT_1"),
            ])
            .collect::<Vec<_>>()
            .into();
        refresh_prompt_cache_plan(&mut first);
        let first_protocol = first.protocol;
        let first_plan = ProviderStreamingHttpRequestRuntime
            .plan(first)
            .expect("首轮请求应生成");
        let first_shape = ProviderVisibleCacheShape::from_serialized_request(
            first_protocol,
            &first_plan.body_text,
        )
        .unwrap();

        let mut second = request_input(Vec::new());
        second.protocol = protocol;
        second.messages = head
            .iter()
            .cloned()
            .chain([
                turn_one_injected,
                AgentModelMessage::text("user", "PROMPT_1"),
                AgentModelMessage::text("assistant", "ANSWER_1"),
                AgentModelMessage::cache_excluded(
                    "developer",
                    "<environment-context>local_time=10:01 shell=pwsh</environment-context>",
                ),
                AgentModelMessage::text("user", "PROMPT_2"),
            ])
            .collect::<Vec<_>>()
            .into();
        refresh_prompt_cache_plan(&mut second);
        let second_plan = ProviderStreamingHttpRequestRuntime
            .plan(second)
            .expect("次轮请求应生成");
        let second_shape =
            ProviderVisibleCacheShape::from_serialized_request(protocol, &second_plan.body_text)
                .unwrap();

        let comparison = second_shape.compare(Some(&first_shape));
        assert_eq!(
            comparison.reason,
            ProviderVisibleCacheBreakReason::HistoryAppended,
            "{protocol:?} 回放注入块后必须仍是只追加"
        );
        assert_eq!(
            comparison.common_prefix_messages,
            first_shape.message_hashes.len(),
            "{protocol:?} 上一轮 Provider 可见消息必须全部留在前缀里"
        );
    }
}

#[test]
fn anthropic_cross_turn_injected_context_does_not_mutate_system_prefix() {
    let head = [
        AgentModelMessage::context("system", "SYSTEM"),
        AgentModelMessage::context(
            "developer",
            "<user-agents-context>USER_AGENTS</user-agents-context>",
        ),
        AgentModelMessage::injected_context(
            "developer",
            "# AGENTS.md instructions\n\n<INSTRUCTIONS>WORKSPACE</INSTRUCTIONS>",
        ),
    ];
    let turn1_clock =
        AgentModelMessage::injected_context("developer", "<clock-context>t1</clock-context>");
    let turn2_clock =
        AgentModelMessage::injected_context("developer", "<clock-context>t2</clock-context>");

    let mut first = request_input(Vec::new());
    first.protocol = ProviderStreamProtocol::AnthropicMessages;
    first.messages = head
        .iter()
        .cloned()
        .chain([
            turn1_clock.clone(),
            AgentModelMessage::text("user", "PROMPT_1"),
        ])
        .collect::<Vec<_>>()
        .into();
    refresh_prompt_cache_plan(&mut first);
    let first_plan = ProviderStreamingHttpRequestRuntime.plan(first).unwrap();
    let first_body: serde_json::Value = serde_json::from_str(&first_plan.body_text).unwrap();

    let mut second = request_input(Vec::new());
    second.protocol = ProviderStreamProtocol::AnthropicMessages;
    second.messages = head
        .iter()
        .cloned()
        .chain([
            turn1_clock,
            AgentModelMessage::text("user", "PROMPT_1"),
            AgentModelMessage::text("assistant", "ANSWER_1"),
            turn2_clock,
            AgentModelMessage::text("user", "PROMPT_2"),
        ])
        .collect::<Vec<_>>()
        .into();
    refresh_prompt_cache_plan(&mut second);
    let second_plan = ProviderStreamingHttpRequestRuntime.plan(second).unwrap();
    let second_body: serde_json::Value = serde_json::from_str(&second_plan.body_text).unwrap();

    assert_eq!(
        second_body["system"], first_body["system"],
        "第二轮新增 InjectedContext 不得漂移进 Anthropic system 前缀"
    );
    let second_msg_texts = second_body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>();
    assert!(second_msg_texts.contains(&"<clock-context>t2</clock-context>"));
}

/// 计划书 §5.1 的门禁剧本：多步工具循环 + 多轮续聊 + 注入块按轮回放，前缀必须始终只追加。
///
/// 覆盖 Phase 1 的三条止血线：工具循环里的断点不得失效（D1）、历史标记从第一条请求起就
/// 保持确定（D2）、轮内注入块按原字节回放（D3 的判重前提）。任何一处回退都会让比较结果从
/// `history_appended` 变成 `message_prefix_changed`。
///
/// 断点覆盖读数（字符占比，D1 修复前后在同一剧本上实测）：修复后 24 次请求全程 100%；
/// 修复前的基线在工具循环中段掉到 7.79%（1/13 条消息、115/1477 字符），只在每轮末尾的
/// 最终答复消息上回弹到 100%。也就是说工具循环里的每一步工具输出都要按全价重算。
#[test]
fn multi_step_tool_loop_keeps_prefix_append_only_across_turns() {
    const STEPS_PER_TURN: usize = 6;
    const TURNS: usize = 3;
    for protocol in [
        ProviderStreamProtocol::OpenAiResponses,
        ProviderStreamProtocol::OpenAiCompatible,
        ProviderStreamProtocol::AnthropicMessages,
    ] {
        let mut history = vec![
            AgentModelMessage::context("system", "SYSTEM"),
            AgentModelMessage::context(
                "system",
                "<assistant-profile-context>SOUL</assistant-profile-context>",
            ),
            AgentModelMessage::context(
                "developer",
                "<user-agents-context>USER_AGENTS</user-agents-context>",
            ),
        ];
        let mut previous: Option<ProviderVisibleCacheShape> = None;
        let mut cache_key: Option<String> = None;
        for turn in 0..TURNS {
            history.push(AgentModelMessage::cache_excluded(
                "developer",
                format!("<clock-context>turn={turn}</clock-context>"),
            ));
            history.push(AgentModelMessage::text("user", format!("第 {turn} 轮提问")));
            let (shape, key) = plan_and_compare(protocol, &history, previous, turn);
            assert_stable_cache_key(protocol, &mut cache_key, key, turn);
            previous = Some(shape);
            for step in 0..STEPS_PER_TURN {
                let call_id = format!("call-{turn}-{step}");
                history.push(tool_call_message(&call_id));
                history.push(AgentModelMessage::tool_result(
                    &call_id,
                    format!("第 {turn} 轮第 {step} 步输出"),
                    true,
                ));
                let (shape, key) = plan_and_compare(protocol, &history, previous, turn);
                assert_stable_cache_key(protocol, &mut cache_key, key, turn);
                previous = Some(shape);
            }
            history.push(AgentModelMessage::text(
                "assistant",
                format!("第 {turn} 轮答复"),
            ));
            let (shape, key) = plan_and_compare(protocol, &history, previous, turn);
            assert_stable_cache_key(protocol, &mut cache_key, key, turn);
            previous = Some(shape);
        }
    }
}

/// `prompt_cache_key` 在会话内必须恒定：它由稳定前缀哈希派生，一旦漂移，整条会话会被
/// 分到新的服务端缓存副本上。
fn assert_stable_cache_key(
    protocol: ProviderStreamProtocol,
    previous: &mut Option<String>,
    current: Option<String>,
    turn: usize,
) {
    let Some(current) = current else {
        return;
    };
    if let Some(previous) = previous.as_ref() {
        assert_eq!(
            &current, previous,
            "{protocol:?} 第 {turn} 轮：prompt_cache_key 在会话内必须恒定"
        );
    }
    *previous = Some(current);
}

fn plan_and_compare(
    protocol: ProviderStreamProtocol,
    history: &[AgentModelMessage],
    previous: Option<ProviderVisibleCacheShape>,
    turn: usize,
) -> (ProviderVisibleCacheShape, Option<String>) {
    let mut input = request_input(vec![model_tool()]);
    input.protocol = protocol;
    input.messages = crate::AgentModelHistorySnapshot::from(history.to_vec())
        .with_history_window_id(Some(crate::DEFAULT_WINDOW_ID.to_owned()));
    refresh_prompt_cache_plan(&mut input);
    let plan = ProviderStreamingHttpRequestRuntime
        .plan(input)
        .expect("请求应生成");
    let body: serde_json::Value = serde_json::from_str(&plan.body_text).expect("body 应为 JSON");
    if protocol != ProviderStreamProtocol::AnthropicMessages {
        assert!(
            !contains_breakpoint(&body),
            "{protocol:?} 不得携带 Anthropic 的 cache_control"
        );
    }
    let cache_key = body
        .get("prompt_cache_key")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let shape = ProviderVisibleCacheShape::from_serialized_request(protocol, &plan.body_text)
        .expect("缓存形状应可提取");
    if let Some(previous) = previous.as_ref() {
        let comparison = shape.compare(Some(previous));
        assert_eq!(
            comparison.reason,
            ProviderVisibleCacheBreakReason::HistoryAppended,
            "{protocol:?} 第 {turn} 轮：工具循环里只允许尾部追加，实际 common={}/{}",
            comparison.common_prefix_messages,
            previous.message_hashes.len()
        );
        assert_eq!(
            comparison.common_prefix_messages,
            previous.message_hashes.len(),
            "{protocol:?} 第 {turn} 轮：上一轮消息必须全部留在前缀里"
        );
    }
    if protocol == ProviderStreamProtocol::AnthropicMessages {
        // 计划书 §6.1 离线指标层：断点覆盖的输入占比必须 >= 98%，否则每步工具结果都要按
        // 全价重算。以序列化字符数作 token 的等比替代（同一请求内比例稳定）。
        let coverage = breakpoint_char_coverage(&plan.body_text);
        assert_eq!(
            shape.breakpoint_covered_messages,
            shape.message_hashes.len(),
            "第 {turn} 轮：断点必须盖到最新一条消息，工具历史不得落在断点之外"
        );
        assert!(
            coverage.0 * 100 >= coverage.1 * 98,
            "第 {turn} 轮：断点覆盖的输入占比必须 >= 98%，实际 {}/{}",
            coverage.0,
            coverage.1
        );
    }
    (shape, cache_key)
}

/// 断点覆盖的字符占比：返回（最后一处断点之前含本身的字符数，全部消息字符数）。
fn breakpoint_char_coverage(body_text: &str) -> (usize, usize) {
    let body: serde_json::Value = serde_json::from_str(body_text).expect("body 应为 JSON");
    let messages = body["messages"]
        .as_array()
        .expect("Anthropic messages 数组");
    let mut weights = Vec::with_capacity(messages.len());
    let mut last_marked = None;
    for (index, message) in messages.iter().enumerate() {
        weights.push(
            serde_json::to_string(message)
                .map(|text| text.chars().count())
                .unwrap_or_default(),
        );
        if contains_breakpoint(message) {
            last_marked = Some(index);
        }
    }
    let total = weights.iter().sum();
    let covered = last_marked
        .map(|index| weights[..=index].iter().sum())
        .unwrap_or(0);
    (covered, total)
}

fn contains_breakpoint(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            map.contains_key("cache_control") || map.values().any(contains_breakpoint)
        }
        serde_json::Value::Array(items) => items.iter().any(contains_breakpoint),
        _ => false,
    }
}

fn tool_call_message(call_id: &str) -> AgentModelMessage {
    AgentModelMessage::text("assistant", "").with_tool_calls(vec![
        crate::AgentModelToolCallMetadata {
            id: call_id.to_owned(),
            name: "builtin.shell_command".to_owned(),
            input: "{}".into(),
        },
    ])
}

fn provider_visible_texts(protocol: ProviderStreamProtocol, body: &serde_json::Value) -> Vec<&str> {
    match protocol {
        ProviderStreamProtocol::OpenAiResponses => {
            let mut texts = vec![body["instructions"].as_str().unwrap_or_default()];
            texts.extend(
                body["input"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|item| item["content"].as_array().into_iter().flatten())
                    .filter_map(|part| part["text"].as_str()),
            );
            texts
        }
        ProviderStreamProtocol::OpenAiCompatible => body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|message| message["content"].as_str())
            .collect(),
        ProviderStreamProtocol::AnthropicMessages => {
            let mut texts = body["system"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>();
            texts.extend(
                body["messages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|message| message["content"].as_array().into_iter().flatten())
                    .filter_map(|block| block["text"].as_str()),
            );
            texts
        }
    }
}
