//! 普通 Coding `RunRequest` 的统一构建流程。

use super::subagent_tool_scope::{restrict_subagent_execution_tools, subagent_tool_visible};
use super::*;

impl RunRequest {
    pub(in crate::run_commands) fn from_command(
        command: &RunCommand,
        config: &AxonConfig,
        config_path: &Path,
        session: RunRequestSession<'_>,
        cwd: Option<&Path>,
        options: RunRequestBuildOptions,
    ) -> Result<Self, String> {
        Self::build(command, config, config_path, session, cwd, None, options)
    }

    fn build(
        command: &RunCommand,
        config: &AxonConfig,
        config_path: &Path,
        session: RunRequestSession<'_>,
        cwd: Option<&Path>,
        resolved_channel: Option<(&str, &str)>,
        options: RunRequestBuildOptions,
    ) -> Result<Self, String> {
        let startup = options.startup;
        let cancel_token = options.cancel_token;
        let subagent_event_bus = options.subagent_event_bus;
        let subagent_session_sinks = options.subagent_session_sinks;
        let agent_identity = options.agent_identity;
        let client_channel = options.client_channel;
        let performance = options.performance;
        let (prepared, previous_session) = session.prepare(command, config, cwd)?;
        let command = &prepared.command;
        let cwd = prepared.cwd;
        let prompt = prepared.prompt;
        let attached_files = prepared.attached_files;
        let session_id = prepared.session_id;
        let run_session_id = prepared.run_session_id;
        let model_history_json = prepared.model_history_json;
        let balanced = match resolved_channel {
            Some((provider_name, model_id)) => {
                resolved_request_channel(config, provider_name, model_id)?
            }
            None => select_request_channel(command, config, &session_id, agent_identity)?,
        };
        let channel_chain = balanced.chain;
        let model = balanced.model;
        let session_title_turn = super::run_session_title::is_session_title_transport(
            options.transport_context.as_ref(),
        );
        // 快速子代理与标题生成不继承主 turn 的思考强度：交由模型自身默认值决定。
        let reasoning_effort = if !session_title_turn && agent_identity.is_primary() {
            Some(resolve_run_reasoning_effort(command, config))
        } else {
            None
        };
        let provider = balanced.provider;
        let routing_key = balanced.routing_key;
        let model_profile_id = resolve_model_profile_id(config, &provider.name, &model.name)
            .unwrap_or(CLI_RUN_DEFAULT_MODEL_PROFILE_ID);
        validate_run_provider(&provider)?;
        let (mut model_input, execution_tools) = if session_title_turn {
            // 标题生成是一次性无工具摘要：跳过工作区快照、Skill、AGENTS.md、记忆与全部工具 schema。
            let model_payload = AgentModelPayload {
                messages: vec![
                    axon_agent_runtime::AgentModelMessage::text(
                        "system",
                        super::run_session_title::SESSION_TITLE_SYSTEM_PROMPT,
                    ),
                    axon_agent_runtime::AgentModelMessage::text("user", prompt.clone()),
                ],
                model_tools: Vec::new(),
                context_section_count: 0,
                agent_pane_included: false,
                injected_context_messages: Vec::new(),
            };
            (
                BuildRunModelPayloadOutput {
                    persona_warnings: Vec::new(),
                    model_payload,
                    skill_selection: Default::default(),
                    memory_recall: None,
                    memory_disclosure_policy: agent_identity.memory_disclosure_policy(),
                },
                Arc::new(RwLock::new(ToolRegistry::new())),
            )
        } else {
            // 快速子代理不装配主 turn 工具策略：使用按身份裁剪的稳定前缀。
            let stable_prefix = if agent_identity.is_primary() {
                &startup.prompt_context.stable_prefix
            } else {
                &startup.prompt_context.subagent_stable_prefix
            };
            let runtime_input = BuildRunModelPayloadInput {
                config_path,
                client_channel: options.client_channel,
                config,
                cwd: &cwd,
                command,
                startup: &startup,
                stable_prefix,
                prompt_for_model: &prompt,
                session_id: &session_id,
                model_history_json: model_history_json.as_deref(),
                attached_files: &attached_files,
                supports_vision: model.supports_vision,
                transport_context: options.transport_context.as_ref(),
                notification_chat_id: None,
                context_window: model.context_window,
                include_user_soul: agent_identity.includes_user_soul(),
                include_personal_memory: agent_identity.includes_personal_memory(),
                memory_disclosure_policy: agent_identity.memory_disclosure_policy(),
                performance: performance.as_deref(),
                workspace_snapshot_prewarm: options.workspace_snapshot_prewarm,
                // 只有主 turn 能创建子代理：选型事实随同一身份判定注入。
                include_delegation_catalog: agent_identity.is_primary(),
            };
            prepare_model_input_and_tools(&runtime_input)?
        };
        // 非主 turn 身份（快速子代理）与 spawn_agent 子代理共用同一套工具收口：
        // 主 turn 专属能力既不下发给模型，也不留在执行注册表里。两条子代理构建路径
        // 必须用同一判据，否则同一类子代理会拿到不同的 tools 字段，前缀缓存随之作废。
        let execution_tools = if session_title_turn || agent_identity.is_primary() {
            execution_tools
        } else {
            model_input
                .model_payload
                .model_tools
                .retain(|tool| subagent_tool_visible(&tool.qualified_name, &AgentPath::root()));
            restrict_subagent_execution_tools(execution_tools, &AgentPath::root())?
        };
        let workspace_files = Arc::new(WorkspaceFileSession::default());
        let subagents = run_subagent_execution_wiring(RunSubagentExecutionWiringInput {
            client_channel,
            config,
            config_path,
            session_id: &session_id,
            run_session_id: &run_session_id,
            cwd: &cwd,
            provider: &provider,
            model: &model,
            reasoning_effort: reasoning_effort.clone(),
            channel_chain: &channel_chain,
            routing_key: &routing_key,
            command,
            startup: &startup,
            cancel_token: cancel_token.clone(),
            workspace_files: Arc::clone(&workspace_files),
            subagent_event_bus,
            subagent_session_sinks,
        })?;
        Ok(assemble_run_request(RunRequestAssemblyInput {
            client_channel,
            config_path: config_path.to_path_buf(),
            session_id,
            run_session_id,
            // 入站事实标识由 daemon 的信封带进来；本地直跑与子代理没有入站事实时为空。
            interaction_id: options
                .transport_context
                .as_ref()
                .and_then(|value| value.get("interactionId"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            resumed_from: previous_session.map(|session| session.facts.thread_id.clone()),
            // 主 turn 没有父会话；父线程链接只用于恢复出来的子代理线程。
            parent_session_id: None,
            parent_thread_id: prepared.parent_thread_id,
            cwd,
            prompt,
            structured_output: None,
            model_input,
            startup,
            execution_tools,
            workspace_files,
            provider,
            model,
            reasoning_effort,
            channel_chain,
            routing_key,
            balancer: config.channel_balancer,
            timeout: provider_stream_idle_timeout(command.timeout),
            cancel_token,
            model_profile_id,
            permission_snapshot_id: CLI_RUN_DEFAULT_PERMISSION_SNAPSHOT_ID,
            current_agent_path: AgentPath::root(),
            agent_control: subagents.agent_control,
            agent_graph_store: subagents.agent_graph_store,
            subagent_sessions: subagents.subagent_sessions,
            subagent_executor: subagents.subagent_executor,
            subagent_cancel_tokens: subagents.subagent_cancel_tokens,
            steer_inbox: None,
            auto_compaction_threshold: config.agent.auto_compaction_threshold,
            post_turn_compact_threshold_percent: config.agent.post_turn_compact_threshold_percent,
            performance,
        }))
    }
}

pub(in crate::run_commands) fn resolved_request_channel(
    config: &AxonConfig,
    provider_name: &str,
    model_id: &str,
) -> Result<ChannelBalancedModel, String> {
    let model = config
        .models
        .iter()
        .find(|model| {
            config.model_is_enabled(model)
                && model.provider == provider_name
                && model.id == model_id
        })
        .cloned()
        .ok_or_else(|| "恢复的普通 Coding Provider/模型已不在当前启用配置中".to_owned())?;
    let provider = config
        .providers
        .iter()
        .find(|provider| provider.enabled && provider.name == provider_name)
        .cloned()
        .ok_or_else(|| "恢复的普通 Coding Provider 已被禁用或删除".to_owned())?;
    Ok(ChannelBalancedModel {
        routing_key: axon_agent_runtime::model_routing_key(&model).to_owned(),
        chain: vec![(model.clone(), provider.clone())],
        model,
        provider,
    })
}

fn select_request_channel(
    command: &RunCommand,
    config: &AxonConfig,
    session_id: &str,
    agent_identity: RunAgentIdentity,
) -> Result<ChannelBalancedModel, String> {
    let session_selector = hash_session_selector(session_id);
    if agent_identity.is_primary() {
        select_channel_balanced_model(command, config, session_id, session_selector, now_ms())
    } else {
        select_channel_balanced_model_for_agent_slot(
            config,
            &config.agent.fast_model,
            FAST_MODEL_SLOT_NAME,
            session_id,
            session_selector,
            now_ms(),
        )
    }
}
