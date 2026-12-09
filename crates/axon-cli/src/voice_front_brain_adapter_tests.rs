//! 语音前脑适配器单测：模型解析、思考强度、工具彻底隔离、三协议前缀缓存高命中率与连接预热。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

use axon_agent_runtime::{
    AgentToolRegistryRuntime, PromptCacheProviderWireFormat, PromptCacheProviderWireInput,
    PromptCacheProviderWireRuntime, ProviderStreamProtocol, ProviderStreamingHttpRequestInput,
    ProviderStreamingHttpRequestRuntime, ToolRegistry,
};
use axon_client_identity::ClientChannel;
use axon_config::{AxonConfig, ModelConfig, ProviderConfig, ThinkingOffWire};
use axon_daemon::{
    FrontBrainHandoffSnapshot, FrontBrainMessage, FrontBrainPendingQuestion, TOOL_ANSWER_QUESTION,
    TOOL_CANCEL_HANDOFF, TOOL_COMPACT_CONTEXT, TOOL_HANDOFF_TO_AGENT, TOOL_QUERY_HANDOFF,
    VoiceFrontBrain, build_front_brain_system_prompt, format_front_brain_handoff_snapshot,
    front_brain_tools,
};
use axon_domain::UserQuestionOption;

use super::*;

fn sample_config_with_protocol(protocol: &str, base_url: String) -> AxonConfig {
    let mut config = AxonConfig {
        providers: vec![ProviderConfig {
            name: "main-provider".to_owned(),
            protocol: protocol.to_owned(),
            base_url,
            api_key: Some("test-key".to_owned()),
            enabled: true,
            ..ProviderConfig::default()
        }],
        models: vec![
            ModelConfig {
                name: "smart".to_owned(),
                id: "gpt-5.4".to_owned(),
                provider: "main-provider".to_owned(),
                ..ModelConfig::default()
            },
            ModelConfig {
                name: "fast-voice".to_owned(),
                id: "gpt-5.4-mini".to_owned(),
                provider: "main-provider".to_owned(),
                ..ModelConfig::default()
            },
        ],
        ..AxonConfig::default()
    };
    config.agent.default_model = "smart".to_owned();
    config.agent.fast_model = "fast-voice".to_owned();
    config
}

fn sample_handoffs_running() -> Vec<FrontBrainHandoffSnapshot> {
    vec![FrontBrainHandoffSnapshot {
        handoff_id: "handoff-1".to_owned(),
        interaction_id: "int-1".to_owned(),
        instruction: "修改配置解析并跑单测".to_owned(),
        status: "running".to_owned(),
        pending_question: None,
        outcome: None,
    }]
}

fn sample_handoffs_waiting() -> Vec<FrontBrainHandoffSnapshot> {
    vec![FrontBrainHandoffSnapshot {
        handoff_id: "handoff-1".to_owned(),
        interaction_id: "int-1".to_owned(),
        instruction: "修改配置解析并跑单测".to_owned(),
        status: "waiting_question".to_owned(),
        pending_question: Some(FrontBrainPendingQuestion {
            call_id: "call-77".to_owned(),
            summary: "是否覆盖旧配置".to_owned(),
        }),
        outcome: None,
    }]
}

fn plan_http_body(
    balanced: &ChannelBalancedModel,
    messages: Vec<AgentModelMessage>,
) -> (
    axon_agent_runtime::ProviderPromptCachePlan,
    serde_json::Value,
    axon_agent_runtime::PromptCacheProviderWirePlan,
) {
    let transport_input = build_front_brain_transport_input(balanced, messages).expect("构建输入");
    let cache_plan = transport_input.prompt_cache_plan.clone();
    let format = match transport_input.protocol {
        ProviderStreamProtocol::OpenAiResponses => PromptCacheProviderWireFormat::OpenAiResponses,
        ProviderStreamProtocol::OpenAiCompatible => {
            PromptCacheProviderWireFormat::OpenAiCompatibleChat
        }
        ProviderStreamProtocol::AnthropicMessages => {
            PromptCacheProviderWireFormat::AnthropicMessages
        }
    };
    let wire_plan = PromptCacheProviderWireRuntime.lower(&PromptCacheProviderWireInput {
        format,
        capabilities: transport_input.capabilities,
        supports_vision: transport_input.supports_vision,
        messages: transport_input.messages.clone(),
        model_tools: transport_input.model_tools.clone(),
        prompt_cache_plan: cache_plan.clone(),
    });
    let req_plan = ProviderStreamingHttpRequestRuntime
        .plan_with_channel(
            ProviderStreamingHttpRequestInput {
                provider_name: transport_input.provider_name,
                capabilities: transport_input.capabilities,
                supports_vision: transport_input.supports_vision,
                protocol: transport_input.protocol,
                base_url: transport_input.base_url,
                model_id: transport_input.model_id,
                messages: transport_input.messages,
                attachment_archive_root: None,
                model_tools: transport_input.model_tools,
                prompt_cache_plan: transport_input.prompt_cache_plan,
                api_key_env: transport_input.api_key_env,
                api_key: transport_input.api_key,
                service_tier: transport_input.service_tier,
                reasoning_effort: transport_input.reasoning_effort,
                reasoning_summary: transport_input.reasoning_summary,
                structured_output: transport_input.structured_output,
                server_conversation_state_ref: None,
                anthropic_max_tokens: transport_input.anthropic_max_tokens,
            },
            ClientChannel::Desktop,
        )
        .expect("HTTP 请求规划");
    let body: serde_json::Value = serde_json::from_str(&req_plan.body_text).expect("请求 JSON");
    (cache_plan, body, wire_plan)
}

#[test]
fn resolve_front_model_prefers_voice_front_model_and_falls_back_to_default() {
    let mut config = sample_config_with_protocol("openai", "https://api.example.com".to_owned());
    let fallback = resolve_front_model(&config, "sess-1", 100).expect("fallback to default");
    assert_eq!(fallback.model.id, "gpt-5.4");

    config.voice.front_model = Some("fast-voice".to_owned());
    let preferred = resolve_front_model(&config, "sess-1", 100).expect("explicit front model");
    assert_eq!(preferred.model.id, "gpt-5.4-mini");

    config.providers[0].enabled = false;
    assert!(resolve_front_model(&config, "sess-1", 100).is_err());
}

#[test]
fn reasoning_effort_respects_protocol_and_thinking_off_wire() {
    assert_eq!(
        front_brain_reasoning_effort(
            ProviderStreamProtocol::OpenAiResponses,
            ThinkingOffWire::ProtocolDefault,
        )
        .as_deref(),
        Some("none")
    );
    assert_eq!(
        front_brain_reasoning_effort(
            ProviderStreamProtocol::OpenAiCompatible,
            ThinkingOffWire::ProtocolDefault,
        )
        .as_deref(),
        Some("none")
    );
    assert_eq!(
        front_brain_reasoning_effort(
            ProviderStreamProtocol::AnthropicMessages,
            ThinkingOffWire::ProtocolDefault,
        ),
        None
    );
    assert_eq!(
        front_brain_reasoning_effort(
            ProviderStreamProtocol::AnthropicMessages,
            ThinkingOffWire::ThinkingType,
        )
        .as_deref(),
        Some("none")
    );
}

#[test]
fn five_voice_tools_are_strictly_isolated_from_backend_goal_subagent_and_cron() {
    let voice_tools = front_brain_tools();
    let voice_names: Vec<&str> = voice_tools.iter().map(|tool| tool.name).collect();
    assert_eq!(
        voice_names,
        vec![
            TOOL_HANDOFF_TO_AGENT,
            TOOL_QUERY_HANDOFF,
            TOOL_CANCEL_HANDOFF,
            TOOL_ANSWER_QUESTION,
            TOOL_COMPACT_CONTEXT,
        ]
    );
    for tool in &voice_tools {
        let schema_str = tool.parameters.to_string();
        assert!(!tool.description.contains("后台任务"));
        assert!(!tool.description.contains("目标"));
        assert!(!schema_str.contains("后台任务"));
        assert!(!schema_str.contains("目标"));
        assert!(!schema_str.to_ascii_lowercase().contains("goal"));
    }

    let mut registry = ToolRegistry::new();
    let report =
        AgentToolRegistryRuntime::register_builtin_tools(&mut registry).expect("注册主会话工具");
    let backend_names: Vec<&str> = report
        .registered_tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    for voice_tool in &voice_names {
        assert!(
            !backend_names.contains(voice_tool),
            "后脑（主会话/Goal/Subagent/Cron）工具表绝不应注入前脑工具 {voice_tool}"
        );
    }
}

#[test]
fn prefix_cache_stays_invariant_across_handoff_snapshots_budget_warnings_and_turns() {
    let static_system = build_front_brain_system_prompt("我是专注简洁中文播报的搭档。");
    assert!(!static_system.contains("后台任务"));
    assert!(!static_system.contains("目标"));

    let snap = format_front_brain_handoff_snapshot(&sample_handoffs_waiting()).expect("委派快照");
    assert!(!snap.contains("后台任务"));
    assert!(!snap.contains("目标"));

    let history_turn1 = vec![
        FrontBrainMessage::user("你好"),
        FrontBrainMessage::assistant("你好，有什么需要帮忙？"),
    ];
    let history_turn2 = vec![
        FrontBrainMessage::user("你好"),
        FrontBrainMessage::assistant("你好，有什么需要帮忙？"),
        FrontBrainMessage::user("帮我看看项目单测"),
        FrontBrainMessage::assistant("好的，已经转交主会话异步处理了。"),
    ];

    for protocol in ["openai", "openai-chatcompletions", "anthropic"] {
        let config = sample_config_with_protocol(protocol, "https://api.example.com".to_owned());
        let balanced = resolve_front_model(&config, "sess-cache", 100).expect("模型解析");

        let m_empty = build_model_messages(
            &static_system,
            "sess-alpha",
            &[],
            None,
            &history_turn1,
            "帮我看看项目单测",
            &[],
            None,
        );
        let m_running = build_model_messages(
            &static_system,
            "sess-alpha",
            &[],
            None,
            &history_turn1,
            "跑得怎么样",
            &sample_handoffs_running(),
            None,
        );
        let m_waiting = build_model_messages(
            &static_system,
            "sess-beta",
            &[],
            None,
            &history_turn2,
            "覆盖吧",
            &sample_handoffs_waiting(),
            Some("窗口接近预算上限，请调用 compact_context"),
        );
        let m_same_sess_turn2 = build_model_messages(
            &static_system,
            "sess-alpha",
            &[],
            None,
            &history_turn2,
            "覆盖吧",
            &sample_handoffs_waiting(),
            Some("窗口接近预算上限，请调用 compact_context"),
        );

        let (plan_empty, body_empty, wire_empty) = plan_http_body(&balanced, m_empty);
        let (plan_running, body_running, wire_running) = plan_http_body(&balanced, m_running);
        let (plan_waiting, body_waiting, wire_waiting) = plan_http_body(&balanced, m_waiting);
        let (plan_same_turn2, body_same_turn2, wire_same_turn2) =
            plan_http_body(&balanced, m_same_sess_turn2);

        assert_eq!(
            plan_empty.stable_prefix_hash,
            plan_running.stable_prefix_hash
        );
        assert_eq!(
            plan_empty.stable_prefix_hash,
            plan_waiting.stable_prefix_hash
        );
        assert_eq!(
            plan_empty.stable_prefix_hash,
            plan_same_turn2.stable_prefix_hash
        );
        assert_eq!(plan_empty.namespace_key, plan_running.namespace_key);
        assert_eq!(plan_empty.namespace_key, plan_waiting.namespace_key);
        assert_eq!(plan_empty.namespace_key, plan_same_turn2.namespace_key);

        if protocol == "openai" {
            assert!(
                !body_empty["instructions"]
                    .to_string()
                    .contains("voice-session-context")
            );
            assert_eq!(body_empty["instructions"], body_running["instructions"]);
            assert_eq!(body_empty["instructions"], body_waiting["instructions"]);
            assert_eq!(
                body_empty["prompt_cache_key"],
                body_waiting["prompt_cache_key"]
            );
            let input_empty = body_empty["input"].as_array().unwrap();
            let input_running = body_running["input"].as_array().unwrap();
            let input_waiting = body_waiting["input"].as_array().unwrap();
            let input_same_turn2 = body_same_turn2["input"].as_array().unwrap();
            assert!(input_empty[0].to_string().contains("session_id=sess-alpha"));
            assert!(
                input_waiting[0]
                    .to_string()
                    .contains("session_id=sess-beta")
            );
            assert_eq!(input_empty[0..3], input_running[0..3]);
            assert_eq!(input_empty[0..3], input_same_turn2[0..3]);
            let last_two: String = input_waiting[input_waiting.len() - 2..]
                .iter()
                .map(|v| v.to_string())
                .collect();
            assert!(last_two.contains("voice-handoff-snapshot"));
            assert!(last_two.contains("payload-budget-gate"));
        } else if protocol == "openai-chatcompletions" {
            let msgs_empty = body_empty["messages"].as_array().unwrap();
            let msgs_waiting = body_waiting["messages"].as_array().unwrap();
            let msgs_same_turn2 = body_same_turn2["messages"].as_array().unwrap();
            assert_eq!(msgs_empty[0], msgs_waiting[0]);
            assert!(msgs_empty[1].to_string().contains("session_id=sess-alpha"));
            assert!(msgs_waiting[1].to_string().contains("session_id=sess-beta"));
            assert_eq!(msgs_empty[0..4], msgs_same_turn2[0..4]);
            let tail_waiting: String = msgs_waiting[msgs_waiting.len() - 2..]
                .iter()
                .map(|v| v.to_string())
                .collect();
            assert!(tail_waiting.contains("voice-handoff-snapshot"));
            assert!(tail_waiting.contains("payload-budget-gate"));
        } else {
            let sys_json = serde_json::to_string(&wire_empty.anthropic_system).unwrap();
            assert!(!sys_json.contains("voice-session-context"));
            assert_eq!(wire_empty.anthropic_system, wire_running.anthropic_system);
            assert_eq!(wire_empty.anthropic_system, wire_waiting.anthropic_system);
            assert_eq!(
                wire_empty.anthropic_system,
                wire_same_turn2.anthropic_system
            );
            assert!(
                wire_empty.anthropic_messages[0]
                    .to_string()
                    .contains("session_id=sess-alpha")
            );
            assert!(
                wire_waiting.anthropic_messages[0]
                    .to_string()
                    .contains("session_id=sess-beta")
            );
            assert_eq!(
                wire_empty.anthropic_messages[0],
                wire_same_turn2.anthropic_messages[0]
            );
            let stripped_empty: Vec<_> = wire_empty.anthropic_messages[0..3]
                .iter()
                .map(strip_anthropic_cache_control)
                .collect();
            let stripped_same_turn2: Vec<_> = wire_same_turn2.anthropic_messages[0..3]
                .iter()
                .map(strip_anthropic_cache_control)
                .collect();
            assert_eq!(stripped_empty, stripped_same_turn2);
            assert!(
                wire_waiting
                    .anthropic_messages
                    .last()
                    .unwrap()
                    .to_string()
                    .contains("payload-budget-gate")
            );
        }
    }
}

fn strip_anthropic_cache_control(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(strip_anthropic_cache_control).collect())
        }
        serde_json::Value::Object(map) => {
            let mut next = serde_json::Map::new();
            for (k, v) in map {
                if k == "cache_control" {
                    continue;
                }
                next.insert(k.clone(), strip_anthropic_cache_control(v));
            }
            serde_json::Value::Object(next)
        }
        other => other.clone(),
    }
}

#[test]
fn prewarm_sends_head_with_auth_respects_cooldown_and_resets_on_reload() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 1024];
            let mut req = Vec::new();
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            stream
                .write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            tx.send(String::from_utf8_lossy(&req).into_owned()).unwrap();
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let cfg = sample_config_with_protocol("openai-chatcompletions", format!("http://{addr}/v1"));
    std::fs::write(&cfg_path, toml::to_string(&cfg).unwrap()).unwrap();

    let brain = CliVoiceFrontBrain::new(cfg_path, cfg);
    brain.prewarm("简练科技助手", &[]);
    brain.prewarm("简练科技助手", &[]);

    let first = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert!(first.starts_with("HEAD /v1/chat/completions HTTP/1.1"));
    assert!(
        first
            .to_ascii_lowercase()
            .contains("authorization: bearer test-key")
    );
    assert!(rx.try_recv().is_err(), "冷却期内不得发送第二次预热请求");

    brain.reload();
    brain.prewarm("简练科技助手", &[]);
    let second = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert!(second.starts_with("HEAD /v1/chat/completions HTTP/1.1"));
    server.join().unwrap();
}

#[test]
fn spoken_answer_maps_matching_option_or_custom_text() {
    let questions = vec![UserQuestionItem {
        id: "q1".to_owned(),
        question: "是否继续?".to_owned(),
        header: None,
        detail: None,
        options: vec![
            UserQuestionOption {
                label: "确认覆盖".to_owned(),
                description: None,
            },
            UserQuestionOption {
                label: "取消".to_owned(),
                description: None,
            },
        ],
        multi_select: false,
    }];
    let matched = map_spoken_answer_to_items(&questions, "确认覆盖").expect("matched");
    assert_eq!(matched[0].selected, vec!["确认覆盖".to_owned()]);
    assert_eq!(matched[0].custom, None);

    let custom = map_spoken_answer_to_items(&questions, "先保留备份再继续").expect("custom");
    assert!(custom[0].selected.is_empty());
    assert_eq!(custom[0].custom.as_deref(), Some("先保留备份再继续"));
}

#[test]
fn is_available_requires_supported_protocol_and_credentials_except_loopback() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");

    // 1. 不受支持的协议（如 dashscope 文本模型）即使校验通过也不可用作前脑。
    let unsupported =
        sample_config_with_protocol("dashscope", "https://dashscope.aliyuncs.com/v1".to_owned());
    let brain_unsupported = CliVoiceFrontBrain::new(cfg_path.clone(), unsupported);
    assert!(!brain_unsupported.is_available());

    // 2. 非回环地址缺失凭据时不可用。
    let mut no_cred = sample_config_with_protocol("openai", "https://api.openai.com/v1".to_owned());
    no_cred.providers[0].api_key = None;
    no_cred.providers[0].api_key_env = None;
    assert!(!CliVoiceFrontBrain::new(cfg_path.clone(), no_cred).is_available());

    // 3. 本地回环地址免密可用。
    let mut loopback = sample_config_with_protocol(
        "openai-chatcompletions",
        "http://127.0.0.1:11434/v1".to_owned(),
    );
    loopback.providers[0].api_key = None;
    loopback.providers[0].api_key_env = None;
    assert!(CliVoiceFrontBrain::new(cfg_path.clone(), loopback).is_available());

    // 4. 远端有有效凭据且协议支持时可用。
    let valid = sample_config_with_protocol("openai", "https://api.openai.com/v1".to_owned());
    assert!(CliVoiceFrontBrain::new(cfg_path, valid).is_available());
}

#[test]
fn spoken_answer_guards_multi_question_negation_and_cross_session_lookup() {
    use axon_domain::{UserQuestionRecord, UserQuestionState};
    use axon_session::{SqliteRuntimeStore, UserQuestionStore};

    // 1. 否定词与多问拒签防护
    let yes_no = vec![UserQuestionItem {
        id: "q1".to_owned(),
        question: "是否继续?".to_owned(),
        header: None,
        detail: None,
        options: vec![
            UserQuestionOption {
                label: "是".to_owned(),
                description: None,
            },
            UserQuestionOption {
                label: "继续".to_owned(),
                description: None,
            },
            UserQuestionOption {
                label: "方案B".to_owned(),
                description: None,
            },
        ],
        multi_select: false,
    }];
    let negated_yes = map_spoken_answer_to_items(&yes_no, "不是").expect("不应报错");
    assert!(
        negated_yes[0].selected.is_empty(),
        "「不是」绝不可误选「是」"
    );
    assert_eq!(negated_yes[0].custom.as_deref(), Some("不是"));

    let negated_cont = map_spoken_answer_to_items(&yes_no, "不要继续").expect("不应报错");
    assert!(
        negated_cont[0].selected.is_empty(),
        "「不要继续」绝不可误选「继续」"
    );

    let chosen_b = map_spoken_answer_to_items(&yes_no, "我选方案B").expect("应当命中");
    assert_eq!(chosen_b[0].selected, vec!["方案B".to_owned()]);

    let multi = vec![yes_no[0].clone(), yes_no[0].clone()];
    let err = map_spoken_answer_to_items(&multi, "方案B").unwrap_err();
    assert!(err.contains("2 个子问题"), "多问卡片必须拒签并返回明确提示");

    // 2. 跨会话 callId 与已结算提问隔离（使用真实 SqliteRuntimeStore）
    let store = SqliteRuntimeStore::from_root(axon_test_support::test_temp_root());
    store
        .insert_question(&UserQuestionRecord {
            question_id: "uq-other".to_owned(),
            idempotency_key: "idem-other".to_owned(),
            session_id: "secret-other-session".to_owned(),
            interaction_id: "int-other".to_owned(),
            turn_id: "turn-other".to_owned(),
            tool_call_id: "call-other".to_owned(),
            questions_json: "[]".to_owned(),
            handoff_text: None,
            state: UserQuestionState::Pending,
            deadline_at_ms: 99_999,
            answer_json: None,
            answered_at_ms: None,
            answered_channel: None,
            delivered: false,
            delivery_mode: None,
            created_at_ms: 1_000,
            expires_at_ms: 86_400_000,
        })
        .unwrap();
    store
        .insert_question(&UserQuestionRecord {
            question_id: "uq-done".to_owned(),
            idempotency_key: "idem-done".to_owned(),
            session_id: "sess-current".to_owned(),
            interaction_id: "int-done".to_owned(),
            turn_id: "turn-done".to_owned(),
            tool_call_id: "call-done".to_owned(),
            questions_json: "[]".to_owned(),
            handoff_text: None,
            state: UserQuestionState::Answered,
            deadline_at_ms: 99_999,
            answer_json: Some("[]".to_owned()),
            answered_at_ms: Some(123),
            answered_channel: None,
            delivered: false,
            delivery_mode: None,
            created_at_ms: 1_000,
            expires_at_ms: 86_400_000,
        })
        .unwrap();

    let cross_err =
        resolve_target_question(&store, "sess-current", Some("call-other")).unwrap_err();
    assert!(
        !cross_err.contains("secret-other-session"),
        "跨会话拒绝时绝不可泄露他会话 ID：{cross_err}"
    );
    let settled_err =
        resolve_target_question(&store, "sess-current", Some("call-done")).unwrap_err();
    assert!(settled_err.contains("已结束"), "已结算提问不得重复作答");
}

#[test]
fn prewarm_failure_does_not_lock_cooldown() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_addr = listener.local_addr().unwrap();
    drop(listener);

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let cfg =
        sample_config_with_protocol("openai-chatcompletions", format!("https://{dead_addr}/v1"));
    std::fs::write(&cfg_path, toml::to_string(&cfg).unwrap()).unwrap();

    let brain = CliVoiceFrontBrain::new(cfg_path, cfg);
    brain.prewarm("简练科技助手", &[]);
    assert!(
        brain.last_prewarm.lock().unwrap().is_none(),
        "预热失败时不得写入冷却时间窗，以免锁死 25 秒重暖"
    );
}

#[test]
fn front_spoken_text_prefers_complete_report_over_partial_stream() {
    assert_eq!(
        select_front_spoken_text(
            "好，我看看。".to_owned(),
            "好，我看看。结果已经完成。".to_owned()
        ),
        "好，我看看。结果已经完成。",
        "完成报告包含流式增量未覆盖的末段时必须采用完整文本"
    );
    assert_eq!(
        select_front_spoken_text("只有流式增量。".to_owned(), "  ".to_owned()),
        "只有流式增量。",
        "报告为空时才回退到流式聚合"
    );
}

#[test]
fn missing_report_tail_is_backfilled_as_a_delta() {
    let mut aggregated = "好，我看看。".to_owned();
    let mut emitted = Vec::new();

    emit_missing_stream_tail(
        &mut aggregated,
        "好，我看看。结果已经完成。",
        &mut |piece| emitted.push(piece.to_owned()),
    );

    assert_eq!(aggregated, "好，我看看。结果已经完成。");
    assert_eq!(
        emitted,
        vec!["结果已经完成。"],
        "报告末段未进入增量时必须补发，确保时间线与 TTS 同步收口"
    );
}

#[test]
fn complete_stream_does_not_repeat_the_report_tail() {
    let mut aggregated = "完整内容。".to_owned();
    let mut emitted = 0usize;

    emit_missing_stream_tail(&mut aggregated, "完整内容。", &mut |_| emitted += 1);

    assert_eq!(emitted, 0, "增量已覆盖完整报告时不得重复朗读");
}
