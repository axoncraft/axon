use super::*;
use axon_agent_runtime::{AgentModelMessageKind, AgentModelToolCallMetadata};
use axon_config::{AxonConfig, ConfigLoader};
use axon_domain::{ToolDefinition, ToolId, ToolOutputPolicy, ToolPermissionPolicy, ToolSchema};
use std::fs;

const TEST_MCP_TOOL_ID: ToolId = ToolId(9_001);

#[test]
fn model_history_preserves_order_and_cache_flags() {
    let history = serde_json::json!([
        {"role": "user", "content": "summary", "cache_excluded": true},
        {"role": "assistant", "content": "kept answer"}
    ])
    .to_string();

    let messages = model_history_messages(Some(&history)).unwrap();

    assert_eq!(
        messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        ["summary", "kept answer"]
    );
    assert!(messages[0].cache_excluded);
    assert!(!messages[1].cache_excluded);
}

#[test]
fn runtime_constraints_do_not_present_home_as_workspace() {
    let home = "C:/Users/test/.axon";
    let constraints = cli_runtime_constraints(None, home, None, &[], &[], 16, 16);

    assert!(constraints.contains("个人 Home：C:/Users/test/.axon"));
    assert!(constraints.contains("当前工作地点（Workspace）：未选择（当前目录位于 Home）"));
    assert!(!constraints.contains("当前工作地点（Workspace）：C:/Users/test/.axon"));
}

#[test]
fn environment_context_omits_shell_and_terminal_lines() {
    let context = cli_environment_context(None, None, &[]);
    let rendered = context.render();
    assert!(!rendered.contains("shell:"));
    assert!(!rendered.contains("terminal:"));
}

#[test]
fn structured_tool_history_uses_current_agent_message_schema() {
    let history = serde_json::to_string(&vec![
        AgentModelMessage::text("assistant", "").with_tool_calls(vec![
            AgentModelToolCallMetadata {
                id: "call-1".to_owned(),
                name: "mcp.search".to_owned(),
                input: r#"{"query":"axon"}"#.into(),
            },
        ]),
        AgentModelMessage::tool_result("call-1", r#"{"hits":1}"#, true),
    ])
    .unwrap();

    let messages = model_history_messages(Some(&history)).unwrap();
    let call = messages[0]
        .provider_metadata
        .as_ref()
        .and_then(|metadata| metadata.tool_calls.as_ref())
        .and_then(|calls| calls.first())
        .expect("assistant 应保留结构化 tool call");
    let result = messages[1]
        .provider_metadata
        .as_ref()
        .and_then(|metadata| metadata.tool_result.as_ref())
        .expect("tool message 应保留结构化 result");

    assert_eq!(call.id, "call-1");
    assert_eq!(call.input.canonical_text(), r#"{"query":"axon"}"#);
    assert_eq!(result.call_id, "call-1");
    assert!(result.success);
}

#[test]
fn cli_payload_places_workspace_instructions_and_skills_before_history_and_cacheable() {
    let root = temp_root("prompt-fragments");
    let config_path = root.join("runtime").join("config.toml");
    let cwd = root.join("workspace");
    let skill_dir = cwd.join(".axon").join("skills").join("review");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    fs::write(cwd.join("AGENTS.md"), "项目规则").unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: review\ndescription: Review code\n---\nReview body",
    )
    .unwrap();
    ConfigLoader::save_to_path(&config_path, &AxonConfig::default()).unwrap();
    let mut startup = RunStartupSnapshot::build(&config_path, &cwd).unwrap();
    startup.personal_memory = Some(axon_memory::PersonalMemorySnapshot {
        id: "personal-memory-test".to_owned(),
        revision: 1,
        context: vec!["用户偏好中文".to_owned()],
    });
    startup.user_agents = Some(AgentModelMessage::context(
        "developer",
        "<user-agents-context>全局规则</user-agents-context>",
    ));

    let soul_message = AgentModelMessage::context(
        "system",
        "<assistant-profile-context>\n主代理 Soul\n</assistant-profile-context>",
    );
    let model_history = serde_json::to_string(&vec![AgentModelMessage::text(
        "assistant",
        "history-marker",
    )])
    .unwrap();
    let prompt = "please use skill://project/review on this diff";
    let skill_context = prepare_cli_run_skill_context(&startup, prompt, 128_000);
    let registry = startup.execution_tools_for_session(&config_path, "session-1");
    let registry = registry
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (payload, skill_selection) = build_cli_run_model_payload(
        CliRunModelPayloadInput {
            transport_context: None,
            notification_chat_id: None,
            delegatable_models: &[],
            memory_hits: &[],
            soul_context_message: Some(&soul_message),
            persona_state_message: None,
            env_context_block: None,
            memory_thread_context: None,
            include_personal_memory: true,
            memory_disclosure_policy: DisclosurePolicy::PrivateOnly,
            cwd: &cwd.to_string_lossy(),
            workspace_snapshot: None,
            startup: &startup,
            stable_prefix: &startup.prompt_context.stable_prefix,
            context_window: 128_000,
            max_subagent_threads: 16,
            max_subagent_active_turns: 16,
            model_history_json: Some(&model_history),
            ledger_context: None,
        },
        skill_context,
        &registry,
    )
    .unwrap();

    assert_eq!(skill_selection.name.as_deref(), Some("review"));
    let user_message = payload
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "user")
        .expect("payload 应包含最终 user message");
    assert_eq!(user_message.content, "please use  on this diff");
    assert!(!user_message.content.contains("Review body"));
    let workspace_message = payload
        .messages
        .iter()
        .find(|message| {
            message.role == "developer"
                && message.content.contains("# AGENTS.md instructions")
                && message.content.contains("<INSTRUCTIONS>")
        })
        .expect("payload 应包含 AGENTS.md developer context");
    assert!(workspace_message.content.contains("项目规则"));
    assert!(!workspace_message.cache_excluded);
    let workspace_index = message_index(&payload, "# AGENTS.md instructions");
    let personal_index = message_index(&payload, "<personal-memory-context>");
    let user_agents_index = message_index(&payload, "<user-agents-context>");
    let skills_index = message_index(&payload, "<available-skills-context>");
    let selected_skill_index = message_index(&payload, "<selected-skill-context>");
    let final_user_index = payload.messages.len() - 1;
    assert!(!payload.messages[skills_index].cache_excluded);
    let soul_index = message_index(&payload, "<assistant-profile-context>");
    let pane_index = message_index(&payload, "<agent-pane-context>");
    let context_snapshot_index = message_index(&payload, "<agent-context-snapshot>");
    let history_index = payload
        .messages
        .iter()
        .position(|message| message.content == "history-marker")
        .expect("payload 应包含模型历史");
    assert_eq!(payload.messages[soul_index].role, "system");
    assert!(!payload.messages[soul_index].cache_excluded);
    assert!(soul_index < user_agents_index);
    assert!(user_agents_index < personal_index);
    assert!(personal_index < workspace_index);
    assert!(workspace_index < skills_index);
    assert!(skills_index < history_index);
    assert!(history_index < context_snapshot_index);
    assert!(context_snapshot_index < pane_index);
    assert!(payload.messages[context_snapshot_index].cache_excluded);
    assert!(payload.messages[pane_index].cache_excluded);
    assert!(history_index < selected_skill_index);
    assert!(selected_skill_index < final_user_index);
    assert!(payload.messages[selected_skill_index].cache_excluded);
    let routing_message = payload
        .messages
        .iter()
        .find(|message| message.content.contains("<capability-routing>"))
        .expect("payload 应包含当前轮次能力路由");
    assert_eq!(routing_message.role, "developer");
    assert!(routing_message.cache_excluded);
    let routing_index = payload
        .messages
        .iter()
        .position(|message| message.content.contains("<capability-routing>"))
        .unwrap();
    assert!(history_index < routing_index);
    assert!(routing_index < final_user_index);
    let environment_index = message_index(&payload, "<environment-context>");
    assert!(history_index < environment_index);
    assert!(environment_index < context_snapshot_index);
    assert!(payload.messages[environment_index].cache_excluded);
    assert_eq!(
        payload.messages[environment_index]
            .content
            .matches("workspace")
            .count(),
        0,
        "环境补充不得重复注入 Workspace"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cli_payload_exposes_mcp_tools_without_deferred_catalog() {
    let root = temp_root("deferred-mcp-routing");
    let config_path = root.join("runtime").join("config.toml");
    let cwd = root.join("workspace");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    ConfigLoader::save_to_path(&config_path, &AxonConfig::default()).unwrap();
    let mut startup = RunStartupSnapshot::build(&config_path, &cwd).unwrap();
    startup.personal_memory = Some(axon_memory::PersonalMemorySnapshot {
        id: "personal-memory-subagent-test".to_owned(),
        revision: 1,
        context: vec!["不应注入子代理".to_owned()],
    });
    startup.execution_tools.register(test_mcp_tool()).unwrap();

    let prompt = "query the project database";
    let skill_context = prepare_cli_run_skill_context(&startup, prompt, 128_000);
    let registry = startup.execution_tools_for_session(&config_path, "session-mcp");
    let registry = registry
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (payload, _) = build_cli_run_model_payload(
        CliRunModelPayloadInput {
            transport_context: None,
            notification_chat_id: None,
            delegatable_models: &[],
            memory_hits: &[],
            soul_context_message: None,
            persona_state_message: None,
            env_context_block: None,
            memory_thread_context: None,
            include_personal_memory: false,
            memory_disclosure_policy: DisclosurePolicy::Workspace,
            cwd: &cwd.to_string_lossy(),
            workspace_snapshot: None,
            startup: &startup,
            stable_prefix: &startup.prompt_context.stable_prefix,
            context_window: 128_000,
            max_subagent_threads: 16,
            max_subagent_active_turns: 16,
            model_history_json: None,
            ledger_context: None,
        },
        skill_context,
        &registry,
    )
    .unwrap();

    assert!(
        payload.messages.iter().all(|message| {
            !message
                .content
                .trim_start()
                .starts_with("<personal-memory-context>")
                && !message.content.contains("不应注入子代理")
        }),
        "子代理 payload 不得注入 Personal 记忆块"
    );
    assert!(
        payload
            .messages
            .iter()
            .all(|message| !message.content.contains("[Deferred MCP")),
        "MCP schema 已全量下发，payload 不得再出现 deferred 目录或候选"
    );
    assert!(
        payload
            .model_tools
            .iter()
            .any(|tool| tool.qualified_name == "mcp__team__query_db"),
        "会话注册表内的 MCP 工具必须直接进入 provider 工具列表"
    );
    let _ = fs::remove_dir_all(root);
}

fn test_mcp_tool() -> ToolDefinition {
    ToolDefinition {
        id: TEST_MCP_TOOL_ID,
        namespace: "mcp__team".to_owned(),
        name: "query_db".to_owned(),
        description: "Query the project database".to_owned(),
        schema: ToolSchema::new(
            1,
            serde_json::json!({
                "type": "object",
                "properties": { "query": { "type": "string" } },
                "required": ["query"]
            }),
        ),
        enabled: true,
        concurrency_policy: axon_domain::ToolConcurrencyPolicy::Exclusive,
        output_policy: ToolOutputPolicy::BoundedSummary,
        permission_policy: ToolPermissionPolicy::ReadOnly,
    }
}

fn message_index(payload: &AgentModelPayload, marker: &str) -> usize {
    payload
        .messages
        .iter()
        .position(|message| {
            matches!(message.role.as_str(), "system" | "developer")
                && message.content.trim_start().starts_with(marker)
        })
        .unwrap_or_else(|| panic!("payload 应包含 stable context marker {marker}"))
}

fn temp_root(label: &str) -> std::path::PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("系统时间应晚于 UNIX_EPOCH")
        .as_nanos();
    axon_test_support::test_temp_root()
        .join(format!("axon-cli-{label}-{}-{nonce}", std::process::id()))
}

#[test]
fn cli_payload_carries_persona_state_only_when_provided() {
    let root = temp_root("persona-state");
    let config_path = root.join("runtime").join("config.toml");
    let cwd = root.join("workspace");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    ConfigLoader::save_to_path(&config_path, &AxonConfig::default()).unwrap();
    let startup = RunStartupSnapshot::build(&config_path, &cwd).unwrap();
    let prompt = "继续";
    let registry = startup.execution_tools_for_session(&config_path, "session-1");
    let registry = registry
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let persona_message = AgentModelMessage::cache_excluded(
        "developer",
        "<persona-state-context>\nmode: casual\n</persona-state-context>",
    );

    let build = |persona: Option<&AgentModelMessage>| {
        let (payload, _) = build_cli_run_model_payload(
            CliRunModelPayloadInput {
                transport_context: None,
                notification_chat_id: None,
                delegatable_models: &[],
                memory_hits: &[],
                soul_context_message: None,
                persona_state_message: persona,
                env_context_block: None,
                memory_thread_context: None,
                include_personal_memory: false,
                memory_disclosure_policy: DisclosurePolicy::PrivateOnly,
                cwd: &cwd.to_string_lossy(),
                workspace_snapshot: None,
                startup: &startup,
                stable_prefix: &startup.prompt_context.stable_prefix,
                context_window: 128_000,
                max_subagent_threads: 16,
                max_subagent_active_turns: 16,
                model_history_json: None,
                ledger_context: None,
            },
            prepare_cli_run_skill_context(&startup, prompt, 128_000),
            &registry,
        )
        .unwrap();
        payload
    };

    let with_persona = build(Some(&persona_message));
    let without_persona = build(None);

    assert!(
        with_persona
            .messages
            .iter()
            .any(|message| message.content.contains("<persona-state-context>")),
        "提供人格状态段时 payload 必须带上它"
    );
    assert!(
        !without_persona
            .messages
            .iter()
            .any(|message| message.content.contains("<persona-state-context>")),
        "未提供时不得凭空出现人格状态段"
    );
}

#[test]
fn environment_context_carries_session_facts_from_transport() {
    let transport = serde_json::json!({
        "channel": "desktop",
        "originChannel": "cli",
        "destination": "workbench-1",
    });
    let context = cli_environment_context(Some(&transport), Some("oc_notify"), &[]);
    let rendered = context.render();

    // 车道渠道是 desktop，但这一轮由 CLI 续聊：环境上下文说的是本轮来源。
    assert!(rendered.contains("origin_channel: cli"));
    assert!(!rendered.contains("origin_channel: desktop"));
    assert!(rendered.contains("session_destination: workbench-1"));
    assert!(rendered.contains("notification_chat_id: oc_notify"));
    // 提示词只给事实：具体用法由技能与文档解释，命令面变化时这里不用改。
    assert!(!rendered.contains("axon cron"));
}

#[test]
fn environment_context_omits_absent_session_facts() {
    let context = cli_environment_context(None, Some("   "), &[]);
    let rendered = context.render();

    assert!(!rendered.contains("origin_channel:"));
    assert!(!rendered.contains("session_destination:"));
    assert!(!rendered.contains("notification_chat_id:"));
}

/// 熔断期沿用缓存目录的 MCP server 用尾部 note 表达，不改写工具描述。
#[test]
fn degraded_mcp_server_produces_a_tail_runtime_note() {
    let statuses = vec![
        RunStartupMcpCacheStatus {
            server_id: "mcp_alpha".to_owned(),
            disposition: axon_mcp_runtime::MCP_SCHEMA_DISPOSITION_DEGRADED.to_owned(),
            failed: true,
            failure: Some("握手超时".to_owned()),
        },
        RunStartupMcpCacheStatus {
            server_id: "mcp_beta".to_owned(),
            disposition: "hit".to_owned(),
            failed: false,
            failure: None,
        },
    ];

    let note = mcp_degraded_runtime_note(&statuses, &[]).expect("熔断 server 必须产生 note");

    assert_eq!(
        note.kind,
        AgentModelMessageKind::RuntimeNote(AgentRuntimeNoteKind::McpServerDegraded)
    );
    assert!(note.cache_excluded, "note 不得进入静态前缀");
    assert!(note.content.contains("mcp_alpha"), "必须点名是哪台 server");
    assert!(
        !note.content.contains("mcp_beta"),
        "健康 server 不得被写进 note"
    );
    assert!(note.content.contains("快速拒绝"));
}

/// 没有熔断 server 时不产生 note；同一份 note 已在历史里就不再重复追加。
#[test]
fn degraded_mcp_note_is_absent_or_deduplicated() {
    let healthy = vec![RunStartupMcpCacheStatus {
        server_id: "mcp_beta".to_owned(),
        disposition: "hit".to_owned(),
        failed: false,
        failure: None,
    }];
    assert!(mcp_degraded_runtime_note(&healthy, &[]).is_none());
    assert!(mcp_degraded_runtime_note(&[], &[]).is_none());

    let degraded = vec![RunStartupMcpCacheStatus {
        server_id: "mcp_alpha".to_owned(),
        disposition: axon_mcp_runtime::MCP_SCHEMA_DISPOSITION_DEGRADED.to_owned(),
        failed: true,
        failure: None,
    }];
    let first = mcp_degraded_runtime_note(&degraded, &[]).expect("首次必须产生 note");
    assert!(
        mcp_degraded_runtime_note(&degraded, &[first]).is_none(),
        "同一份 note 已在历史里时不得重复追加"
    );
}

/// 静态前缀冻结提示只在非首次请求出现一次，并讲清「改动何时生效」。
#[test]
fn frozen_prefix_note_is_emitted_once_after_the_first_request() {
    assert!(
        frozen_prefix_runtime_note(&[]).is_none(),
        "首次请求不追加冻结提示"
    );

    let note = frozen_prefix_runtime_note(&[AgentModelMessage::text("user", "上一轮提问")])
        .expect("非首次请求必须给出冻结提示");
    assert_eq!(
        note.kind,
        AgentModelMessageKind::RuntimeNote(AgentRuntimeNoteKind::PrefixFrozen)
    );
    assert!(note.cache_excluded, "提示不得进入静态前缀");
    assert!(note.content.contains("新会话或换窗后生效"));

    assert!(
        frozen_prefix_runtime_note(&[note]).is_none(),
        "同一份提示已在历史里时不得重复追加"
    );
}
