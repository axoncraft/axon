//! 子代理 child_request 构造测试：身份隔离、运行上下文继承与结构化输出。

use super::super::child_persistence::SUBAGENT_RESULT_INLINE_CHAR_LIMIT;
use super::*;
use axon_session::RuntimeStore as _;

#[test]
fn child_request_overrides_system_prompt_without_tools() {
    let config_path = temp_config_path("planner-context");
    let executor = ProviderRunSubagentExecutor::new(fixture_environment(config_path.clone()));
    let mut input = fixture_execution_input("/root/planner");
    input.message = "生成执行计划".to_owned();
    input.system_prompt_override = Some("固定 Planner system prompt".to_owned());
    input.tools_enabled = false;

    let child_request = executor
        .child_request(&input, None)
        .expect("子代理应复用普通 coding 子请求");

    assert!(child_request.model_payload.model_tools.is_empty());
    assert!(
        child_request
            .execution_tools
            .read()
            .unwrap()
            .model_tools()
            .is_empty()
    );
    let messages = &child_request.model_payload.messages;
    let system_message = messages
        .iter()
        .find(|message| message.role == "system")
        .expect("子代理应保留普通 coding system 消息位置");
    assert!(
        system_message
            .content
            .starts_with("固定 Planner system prompt\n\n")
    );
    assert!(system_message.content.contains(SUBAGENT_RESULT_MARKER_TEXT));
    assert!(!system_message.cache_excluded);
    assert!(
        messages
            .iter()
            .any(|message| message.role == "user" && message.content == "生成执行计划")
    );
    let _ = fs::remove_dir_all(config_path.parent().unwrap());
}

#[test]
fn structured_child_request_omits_result_instruction_and_preserves_schema() {
    let config_path = temp_config_path("structured-output");
    let executor = ProviderRunSubagentExecutor::new(fixture_environment(config_path.clone()));
    let mut input = fixture_execution_input("/root/semantic-assessor");
    input.message = "评估本轮语义显著性".to_owned();
    input.system_prompt_override = Some("仅输出符合 schema 的 JSON".to_owned());
    input.structured_output = Some(ProviderStructuredOutputContract {
        schema: serde_json::json!({
            "type": "object",
            "required": ["schemaVersion", "shouldReflect"]
        }),
        mode: ProviderStructuredOutputMode::JsonSchema,
    });
    input.tools_enabled = false;

    let child_request = executor
        .child_request(&input, None)
        .expect("结构化子代理应复用普通 coding 子请求");

    assert_eq!(child_request.structured_output, input.structured_output);
    let system_message = child_request
        .model_payload
        .messages
        .iter()
        .find(|message| message.role == "system")
        .expect("结构化子代理应保留 system 消息");
    assert_eq!(system_message.content, "仅输出符合 schema 的 JSON");
    assert!(!system_message.content.contains(SUBAGENT_RESULT_MARKER_TEXT));
    let _ = fs::remove_dir_all(config_path.parent().unwrap());
}

#[test]
fn provider_child_request_inherits_parent_runtime_context() {
    let root = temp_config_path("child-request")
        .parent()
        .expect("临时配置路径应有父目录")
        .to_path_buf();
    let config_path = root.join("home").join("config.toml");
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("AGENTS.md"), "子代理项目规则").unwrap();
    let skill_dir = workspace.join(".axon").join("skills").join("review");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: review\ndescription: 审查代码\n---\n审查实现",
    )
    .unwrap();
    let mut environment = fixture_environment(config_path.clone());
    environment.cwd = workspace;
    environment.startup = Arc::new(
        crate::run_commands::RunStartupSnapshot::build(&config_path, &environment.cwd).unwrap(),
    );
    environment.timeout = Duration::from_secs(3);
    let parent_cancel = RunCancelToken::default();
    environment.cancel_token = Some(parent_cancel.clone());

    let executor = ProviderRunSubagentExecutor::new(environment.clone());
    let input = RunSubagentExecutionInput {
        task_path: AgentPath::parse("/root/review").unwrap(),
        message: "审查当前改动".to_owned(),
        fork_context: SubagentForkContextRuntime
            .plan(SubagentForkContextInput {
                parent_messages: vec![
                AgentModelMessage::text("system", "父上下文"),
                AgentModelMessage::text(
                    "developer",
                    "# AGENTS.md instructions for old\n\n<INSTRUCTIONS>\n旧规则\n</INSTRUCTIONS>",
                ),
                AgentModelMessage::text("user", "父级历史问题"),
                ],
                fork_turns: SubagentForkTurns::All,
                parent_usage_hint_texts: Vec::new(),
                child_usage_hint_text: None,
                usage_hint_enabled: false,
            })
            .unwrap(),
        started_at_ms: 1,
        max_runtime_ms: Some(2_000),
        model_intent: RunSubagentModelIntent::Inherit,
        model_override: None,
        reasoning_effort_override: None,
        structured_output: None,
        system_prompt_override: None,
        tools_enabled: true,
        read_only: false,
    };

    let child_request = executor
        .child_request(&input, Some(parent_cancel.child_token()))
        .expect("继承模型应能生成子代理请求");

    // 子会话标识由登记表解析：ULID，关系落在 (根会话, 代理路径) 上，不再拼接。
    assert!(
        axon_session::is_ulid(&child_request.session_id),
        "子代理会话标识必须是 ULID：{}",
        child_request.session_id
    );
    assert_eq!(
        child_request.parent_session_id.as_deref(),
        Some("01J8XQ7K3M4N5P6Q7R8S9T0V4W")
    );
    let store = super::super::super::run_agent_store::shared_runtime_store(&config_path).unwrap();
    let resolved = store
        .find_subagent_session(
            &axon_domain::DaemonSessionId::new("01J8XQ7K3M4N5P6Q7R8S9T0V4W").unwrap(),
            "/root/review",
        )
        .unwrap()
        .expect("子代理会话应已登记");
    assert_eq!(resolved.session_id.as_str(), child_request.session_id);
    assert_eq!(resolved.kind, axon_session::SessionKind::Subagent);
    assert_eq!(resolved.agent_path.as_deref(), Some("root/review"));
    assert_eq!(child_request.config_path, config_path);
    assert_eq!(child_request.cwd, environment.cwd);
    assert_eq!(child_request.prompt, "审查当前改动");
    assert_eq!(child_request.routing_key, environment.routing_key);
    assert_eq!(child_request.timeout, Duration::from_secs(2));
    assert_eq!(child_request.model_profile_id, ModelProfileId(1));
    assert_eq!(
        child_request.permission_snapshot_id,
        PermissionSnapshotId(9)
    );
    assert_eq!(
        child_request.current_agent_path,
        AgentPath::parse("/root/review").unwrap()
    );
    assert!(
        !child_request
            .model_payload
            .model_tools
            .iter()
            .any(|tool| tool.qualified_name == "builtin.spawn_agent")
    );
    assert!(
        !child_request
            .model_payload
            .model_tools
            .iter()
            .any(|tool| tool.qualified_name == "builtin.update_plan"),
        "计划权只属于主 turn，子代理 payload 必须过滤 update_plan"
    );
    assert!(
        !child_request
            .model_payload
            .model_tools
            .iter()
            .any(|tool| axon_agent_runtime::GoalToolRuntime::is_goal_tool(&tool.qualified_name)),
        "Goal 账本只属于主 turn，子代理 payload 必须过滤 builtin.goal_*"
    );
    // PAR-1 §8.2：委派与控制类工具只在主代理面。
    for hidden in [
        "builtin.delegate_to_fast",
        "builtin.send_message",
        "builtin.list_agents",
    ] {
        assert!(
            !child_request
                .model_payload
                .model_tools
                .iter()
                .any(|tool| tool.qualified_name == hidden),
            "子代理 payload 必须过滤 {hidden}"
        );
    }
    assert!(
        child_request
            .model_payload
            .messages
            .iter()
            .any(|message| message.role == "system" && message.content.contains("父上下文"))
    );
    assert!(child_request.model_payload.messages.iter().any(|message| {
        message.role == "developer"
            && message.content.contains(SUBAGENT_RESULT_MARKER_TEXT)
            && message
                .content
                .contains(&SUBAGENT_RESULT_INLINE_CHAR_LIMIT.to_string())
    }));
    assert!(
        child_request
            .model_payload
            .messages
            .iter()
            .any(|message| message.role == "developer"
                && message.content.contains("# AGENTS.md instructions")
                && message.content.contains("子代理项目规则"))
    );
    assert!(child_request.model_payload.messages.iter().any(|message| {
        message.role == "developer"
            && message.content.contains("<available-skills-context>")
            && message.content.contains("name: review")
    }));
    assert!(
        child_request
            .model_payload
            .messages
            .iter()
            .all(|message| !message.content.contains("inherited=\"parent\""))
    );
    assert!(
        child_request
            .model_payload
            .messages
            .iter()
            .all(|message| !message.content.contains("旧规则"))
    );
    assert!(child_request.selected_skill_name.is_none());
    assert!(
        child_request
            .model_payload
            .messages
            .iter()
            .all(
                |message| !message.content.contains("<tool_orchestration_protocol>")
                    && !message.content.contains("builtin.update_plan")
                    && !message.content.contains("builtin.delegate_to_fast")
            ),
        "子代理上下文不得携带主 turn 工具策略"
    );
    assert!(
        child_request
            .model_payload
            .messages
            .iter()
            .any(|message| message.content.contains("<delegation-policy>")),
        "子代理仍应保留委托机制契约"
    );
    let workspace_index = child_request
        .model_payload
        .messages
        .iter()
        .position(|message| message.content.contains("# AGENTS.md instructions"))
        .expect("子代理应复用 Workspace 稳定上下文");
    let skills_index = child_request
        .model_payload
        .messages
        .iter()
        .position(|message| message.content.contains("<available-skills-context>"))
        .expect("子代理应复用 available Skills 稳定上下文");
    let parent_history_index = child_request
        .model_payload
        .messages
        .iter()
        .position(|message| message.content == "父级历史问题")
        .expect("子代理应保留父级历史");
    assert!(workspace_index < skills_index);
    assert!(skills_index < parent_history_index);
    let child_prompt = child_request.model_payload.messages.last().unwrap();
    assert_eq!(child_prompt.role, "user");
    assert_eq!(child_prompt.content, "审查当前改动",);
    assert!(Arc::ptr_eq(
        &child_request.agent_control,
        &environment.agent_control
    ));
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&child_request.agent_graph_store),
        Arc::as_ptr(&environment.agent_graph_store)
    ));
    assert!(Arc::ptr_eq(
        &child_request.subagent_sessions,
        &environment.subagent_sessions
    ));
    assert!(Arc::ptr_eq(
        &child_request.subagent_cancel_tokens,
        &environment.subagent_cancel_tokens
    ));
    parent_cancel.cancel();
    assert!(child_request.cancel_token.unwrap().is_cancelled());
    let _ = fs::remove_dir_all(root);
}

/// G5：默认子代理（不 fork）从空历史开始，看不到父对话，且工具面过滤委派与控制类工具。
#[test]
fn default_child_starts_with_empty_history_and_filtered_tools() {
    let config_path = temp_config_path("empty-history");
    let executor = ProviderRunSubagentExecutor::new(fixture_environment(config_path.clone()));
    let mut input = fixture_execution_input("/root/default-child");
    input.message = "只做被委托的检索".to_owned();

    let child_request = executor
        .child_request(&input, None)
        .expect("子代理应复用普通 coding 子请求");

    let messages = &child_request.model_payload.messages;
    assert!(
        !messages
            .iter()
            .any(|message| message.content.contains("父上下文")),
        "默认子代理不得继承父对话历史"
    );
    assert!(
        messages
            .iter()
            .any(|message| message.role == "user" && message.content == "只做被委托的检索"),
        "单元任务必须以 user 消息出现在子代理历史里"
    );
    for hidden in [
        "builtin.delegate_to_fast",
        "builtin.send_message",
        "builtin.list_agents",
        "builtin.ask_user_question",
        "builtin.update_plan",
    ] {
        assert!(
            !child_request
                .model_payload
                .model_tools
                .iter()
                .any(|tool| tool.qualified_name == hidden),
            "子代理工具面必须过滤 {hidden}"
        );
    }
    let _ = fs::remove_dir_all(config_path.parent().unwrap());
}

/// 反思内务子代理复用同一子会话路径时：不重放旧轮历史、只挂两个只读工具、遵守低思考覆盖。
#[test]
fn internal_reflection_child_stays_stateless_narrow_tools_and_low_effort() {
    let config_path = temp_config_path("internal-reflection");
    let executor = ProviderRunSubagentExecutor::with_provider_turn_runner(
        fixture_environment(config_path.clone()),
        mock_provider_turn,
    );
    let mut first_input = fixture_execution_input("/root/self_iteration_memory_update");
    first_input.message = "审查当前改动".to_owned();
    first_input.reasoning_effort_override = Some("low".to_owned());
    let first_output = executor.execute_sync(&first_input);
    assert_eq!(first_output.status, RunSubagentExecutionStatus::Completed);

    let mut second_input = fixture_execution_input("/root/self_iteration_memory_update");
    second_input.message = "第二轮反思卡片".to_owned();
    second_input.reasoning_effort_override = Some("low".to_owned());
    let child_request = executor
        .child_request(&second_input, None)
        .expect("第二轮反思请求应构造成功");

    assert_eq!(child_request.reasoning_effort.as_deref(), Some("low"));
    assert_eq!(child_request.model_payload.messages.len(), 2);
    assert_eq!(child_request.model_payload.messages[0].role, "system");
    assert_eq!(child_request.model_payload.messages[1].role, "user");
    assert!(
        child_request
            .model_payload
            .messages
            .iter()
            .all(|message| !message.content.contains("审查当前改动")
                && !message.content.contains(MOCK_RESPONSE_CONTENT)
                && !message.content.contains("# AGENTS.md instructions")
                && !message.content.contains("<available-skills-context>")
                && !message.content.contains("<delegation-policy>")
                && !message
                    .content
                    .contains("<tool_execution_and_receipt_protocol>")),
        "内务反思子代理不得跨轮重放历史或携带编码上下文"
    );
    let mut payload_tools = child_request
        .model_payload
        .model_tools
        .iter()
        .map(|tool| tool.qualified_name.as_str())
        .collect::<Vec<_>>();
    payload_tools.sort_unstable();
    assert_eq!(
        payload_tools,
        vec![
            "builtin.memory_read",
            "builtin.memory_search",
            "builtin.turn_trace"
        ]
    );
    let mut exec_tools = child_request
        .execution_tools
        .read()
        .unwrap()
        .model_tools()
        .into_iter()
        .map(|tool| tool.qualified_name)
        .collect::<Vec<_>>();
    exec_tools.sort_unstable();
    assert_eq!(
        exec_tools,
        vec![
            "builtin.memory_read".to_owned(),
            "builtin.memory_search".to_owned(),
            "builtin.turn_trace".to_owned()
        ]
    );
    let runtime_root = crate::run_commands::run_session_store::resolved_axon_root(&config_path)
        .expect("运行时根目录应可解析");
    let detail = axon_session::ThreadService::new(axon_session::JsonlThreadEventStore)
        .read_thread_optional(&runtime_root, &child_request.run_session_id)
        .expect("读取线程快照不应失败");
    assert!(
        detail.as_ref().is_none_or(|thread| thread.turns.is_empty()),
        "内务反思子代理不得向 thread 持续写入逐字稿"
    );
    let _ = fs::remove_dir_all(config_path.parent().unwrap());
}

/// 语义显著度评估子代理在存在工作区规则与 Skill 时也只发 2 条极简消息。
#[test]
fn structured_semantic_salience_child_uses_minimal_two_message_payload() {
    let root = temp_config_path("semantic-salience-minimal")
        .parent()
        .expect("临时配置路径应有父目录")
        .to_path_buf();
    let config_path = root.join("home").join("config.toml");
    let workspace = root.join("workspace");
    let skill_dir = workspace.join(".axon").join("skills").join("review");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(workspace.join("AGENTS.md"), "编码规则").unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: review\ndescription: 审查代码\n---\n审查实现",
    )
    .unwrap();
    let mut environment = fixture_environment(config_path.clone());
    environment.cwd = workspace;
    environment.startup = Arc::new(
        crate::run_commands::RunStartupSnapshot::build(&config_path, &environment.cwd).unwrap(),
    );
    let executor = ProviderRunSubagentExecutor::new(environment);
    let mut input = fixture_execution_input("/root/self_iteration_semantic_salience");
    input.message = "评估本轮事实包".to_owned();
    input.system_prompt_override = Some("仅输出语义显著度 JSON".to_owned());
    input.structured_output = Some(ProviderStructuredOutputContract {
        schema: serde_json::json!({
            "type": "object",
            "required": ["schemaVersion", "shouldReflect"]
        }),
        mode: ProviderStructuredOutputMode::JsonSchema,
    });
    input.tools_enabled = false;

    let child_request = executor
        .child_request(&input, None)
        .expect("语义显著度请求应构造成功");

    assert_eq!(child_request.model_payload.messages.len(), 2);
    assert_eq!(child_request.model_payload.messages[0].role, "system");
    assert_eq!(
        child_request.model_payload.messages[0].content,
        "仅输出语义显著度 JSON"
    );
    assert_eq!(child_request.model_payload.messages[1].role, "user");
    assert_eq!(
        child_request.model_payload.messages[1].content,
        "评估本轮事实包"
    );
    assert!(child_request.model_payload.model_tools.is_empty());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn read_only_spawn_agent_child_strips_write_and_shell_tools() {
    let config_path = temp_config_path("read-only-subagent");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    let mut environment = fixture_environment(config_path.clone());
    environment.cwd = config_path.parent().unwrap().to_path_buf();
    environment.startup = Arc::new(
        crate::run_commands::RunStartupSnapshot::build(&config_path, &environment.cwd).unwrap(),
    );
    let executor = ProviderRunSubagentExecutor::new(environment);
    let mut input = fixture_execution_input("/root/review");
    input.read_only = true;

    let child_request = executor
        .child_request(&input, None)
        .expect("只读子代理请求应构造成功");
    let visible_names = child_request
        .model_payload
        .model_tools
        .iter()
        .map(|tool| tool.qualified_name.as_str())
        .collect::<Vec<_>>();
    assert!(visible_names.contains(&"builtin.read_file"));
    assert!(visible_names.contains(&"builtin.glob"));
    assert!(visible_names.contains(&"builtin.search"));
    for context_tool in [
        "builtin.notes_write_file",
        "builtin.notes_append_to_file",
        "builtin.notes_read_file",
        "builtin.history_list_windows",
        "builtin.get_context_remaining",
        "builtin.new_context",
    ] {
        assert!(
            visible_names.contains(&context_tool),
            "只读子代理必须保留上下文相关工具 {context_tool}"
        );
    }
    for blocked in [
        "builtin.edit",
        "builtin.shell_command",
        "builtin.memory_write",
        "builtin.spawn_agent",
    ] {
        assert!(
            !visible_names.contains(&blocked),
            "只读子代理不得暴露 {blocked}"
        );
    }
    assert!(
        child_request
            .execution_tools
            .read()
            .unwrap()
            .tool_by_qualified_name("builtin.edit")
            .is_none()
    );
    assert!(
        child_request
            .execution_tools
            .read()
            .unwrap()
            .tool_by_qualified_name("builtin.notes_write_file")
            .is_some(),
        "只读子代理的执行注册表也必须可调用便签写入"
    );
    let _ = fs::remove_dir_all(config_path.parent().unwrap());
}

#[test]
fn child_request_inherits_parent_client_channel() {
    for expected in [
        axon_client_identity::ClientChannel::Desktop,
        axon_client_identity::ClientChannel::App,
    ] {
        let config_path = temp_config_path(&format!("subagent-ua-{}", expected.as_str()));
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let mut environment = fixture_environment(config_path.clone());
        environment.client_channel = expected;
        environment.cwd = config_path.parent().unwrap().to_path_buf();
        environment.startup = Arc::new(
            crate::run_commands::RunStartupSnapshot::build(&config_path, &environment.cwd).unwrap(),
        );
        let executor = ProviderRunSubagentExecutor::new(environment);
        let input = fixture_execution_input("/root/review");

        let child_request = executor
            .child_request(&input, None)
            .expect("子代理请求应构造成功");
        assert_eq!(child_request.client_channel, expected);
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }
}

#[test]
fn fast_delegate_child_forces_none_effort_while_inherit_keeps_parent_effort() {
    let config_path = temp_config_path("fast-delegate-effort");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    let executor = ProviderRunSubagentExecutor::new(fixture_environment(config_path.clone()));

    let mut fast = fixture_execution_input("/root/delegate_fast_1");
    fast.model_intent = RunSubagentModelIntent::FastDelegate;
    fast.model_override = Some("fixture-chat".to_owned());
    fast.reasoning_effort_override = Some("high".to_owned());
    let fast_request = executor
        .child_request(&fast, None)
        .expect("快速委托应能生成子代理请求");
    assert_eq!(
        fast_request.reasoning_effort.as_deref(),
        Some(axon_config::REASONING_EFFORT_NONE),
        "快速委托必须强制关闭思考，不回落全局配置"
    );

    let inherited = fixture_execution_input("/root/inherit_child");
    let inherited_request = executor
        .child_request(&inherited, None)
        .expect("继承子代理应能生成子代理请求");
    assert_eq!(
        inherited_request.reasoning_effort.as_deref(),
        Some("high"),
        "普通子代理保持父代理档位"
    );

    let mut explicit_low = fixture_execution_input("/root/inherit_child_low");
    explicit_low.reasoning_effort_override = Some("low".to_owned());
    let explicit_low_request = executor
        .child_request(&explicit_low, None)
        .expect("带显式档位的继承子代理应能生成请求");
    assert_eq!(
        explicit_low_request.reasoning_effort.as_deref(),
        Some("low"),
        "普通子代理的显式档位覆盖保持有效"
    );

    let _ = fs::remove_dir_all(config_path.parent().unwrap());
}
