//! `axon run` 模型 payload 构造。

use super::RunStartupSnapshot;
use super::run_startup_snapshot::RunStartupMcpCacheStatus;
use crate::{
    run_commands::run_workspace_identity::workspace_git_state,
    runtime_capability_routing::CapabilityRoutingFragment,
    runtime_prompt_fragments::assemble_cross_workspace_stable_context_messages,
    runtime_skill_context_fragments::SelectedSkillDeveloperFragment,
};
use axon_agent_runtime::{
    AgentMemoryRecallInput, AgentModelMessage, AgentModelPayload, AgentModelStablePrefix,
    AgentRuntimeNoteKind, ContextAssemblerConfig, ContextAssemblerInput, ContextAssemblerRuntime,
    LedgerContextProjection, MemoryHybridHit, ToolRegistry, model_context_snapshot_budgets,
};
use axon_domain::{AudienceContext, AudienceKind, DisclosurePolicy, PaneId};
use axon_session::WorkspaceSnapshot;

use super::run_environment_context::cli_environment_context;

#[path = "run_model_payload_dedupe.rs"]
pub(crate) mod dedupe;
use dedupe::context_message_already_replayed;

#[path = "run_model_payload_dynamic_text.rs"]
mod dynamic_text;
use dynamic_text::{anomaly_state_text, cli_pane_projection, cli_runtime_constraints};

const HOME_WITHOUT_WORKSPACE: &str = "未选择（当前目录位于 Home）";

fn cli_dynamic_prompt_fragments(
    skill_selection: &CliRunSkillSelection,
    relevant_skills: &str,
) -> Vec<Box<dyn axon_agent_runtime::PromptFragment>> {
    let mut fragments: Vec<Box<dyn axon_agent_runtime::PromptFragment>> = Vec::new();
    if let Some(fragment) = skill_selection
        .prompt
        .clone()
        .and_then(SelectedSkillDeveloperFragment::optional)
    {
        fragments.push(Box::new(fragment));
    }
    if let Some(fragment) = CapabilityRoutingFragment::from_runtime(relevant_skills) {
        fragments.push(Box::new(fragment));
    }
    fragments
}

fn model_history_messages(history_json: Option<&str>) -> Result<Vec<AgentModelMessage>, String> {
    history_json.map_or_else(
        || Ok(Vec::new()),
        |history_json| {
            serde_json::from_str(history_json).map_err(|error| format!("模型历史格式无效：{error}"))
        },
    )
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CliRunModelPayloadInput<'a> {
    pub(super) memory_hits: &'a [MemoryHybridHit],
    pub(super) soul_context_message: Option<&'a AgentModelMessage>,
    /// 本轮本机资源注入块；未命中触发词时为 `None`，不进缓存。
    pub(super) env_context_block: Option<&'a str>,
    /// 本轮线索与承诺动态段；无内容时为 `None`，不进缓存。
    pub(super) memory_thread_context: Option<&'a str>,
    /// 本轮人格状态动态段；不进缓存，计入动态尾部。
    pub(super) persona_state_message: Option<&'a AgentModelMessage>,
    pub(super) include_personal_memory: bool,
    pub(super) memory_disclosure_policy: DisclosurePolicy,
    pub(super) cwd: &'a str,
    pub(super) workspace_snapshot: Option<&'a WorkspaceSnapshot>,
    pub(super) startup: &'a RunStartupSnapshot,
    /// 本次请求使用的稳定前缀：主 turn 与子代理身份由调用方显式选择。
    pub(super) stable_prefix: &'a AgentModelStablePrefix,
    pub(super) context_window: u64,
    pub(super) max_subagent_threads: usize,
    pub(super) max_subagent_active_turns: usize,
    pub(super) model_history_json: Option<&'a str>,
    pub(super) ledger_context: Option<&'a LedgerContextProjection>,
    /// 本轮 Action 的运行时上下文；用于把会话车道标识并入动态环境上下文。
    pub(super) transport_context: Option<&'a serde_json::Value>,
    /// 本机全局通知远端会话；仅作提示值注入。
    pub(super) notification_chat_id: Option<&'a str>,
    /// 可供子代理选型的模型名；空表示本轮不注入选型事实（子代理身份）。
    pub(super) delegatable_models: &'a [String],
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct CliRunSkillSelection {
    pub(super) name: Option<String>,
    pub(super) source_ref: Option<String>,
    pub(super) prompt: Option<String>,
}

pub(super) struct CliRunSkillContext {
    pub(super) prompt: String,
    pub(super) selection: CliRunSkillSelection,
    pub(super) relevant_skills: String,
}

pub(super) fn prepare_cli_run_skill_context(
    startup: &RunStartupSnapshot,
    prompt: &str,
    context_window: u64,
) -> CliRunSkillContext {
    let skill_report = startup.skills.select_for_prompt(prompt);
    let selection = CliRunSkillSelection {
        name: skill_report.selected_skill_name().map(ToOwned::to_owned),
        source_ref: skill_report
            .selected
            .as_ref()
            .map(|record| record.source_ref.clone()),
        prompt: skill_report.selected_skill_prompt,
    };
    CliRunSkillContext {
        prompt: skill_report.user_prompt,
        selection,
        relevant_skills: startup.skills.render_relevant(prompt, context_window),
    }
}

pub(super) fn build_cli_run_model_payload(
    input: CliRunModelPayloadInput<'_>,
    skill_context: CliRunSkillContext,
    registry: &ToolRegistry,
) -> Result<(AgentModelPayload, CliRunSkillSelection), String> {
    let CliRunSkillContext {
        prompt,
        selection: skill_selection,
        relevant_skills,
    } = skill_context;
    let pane_id = PaneId(0);
    let (total_limit, reserved_for_tools) = model_context_snapshot_budgets(input.context_window)
        .map_err(|error| format!("模型上下文窗口无效：{error:?}"))?;
    let audience_kind = if input.memory_disclosure_policy == DisclosurePolicy::PrivateOnly {
        AudienceKind::Private
    } else {
        AudienceKind::Group
    };
    let audience = AudienceContext::new(audience_kind, input.memory_disclosure_policy);
    let history_messages = model_history_messages(input.model_history_json)?;
    let stable_context_messages = assemble_cross_workspace_stable_context_messages(
        input.soul_context_message,
        input.startup.personal_memory.as_ref(),
        input.include_personal_memory,
        input.startup.user_agents.as_ref(),
    );
    let workspace_stable_messages = input
        .startup
        .prompt_context
        .workspace_context_messages
        .clone();
    let visible_hits =
        axon_agent_runtime::filter_memory_hits_for_audience(input.memory_hits, &audience);
    let visible_hits = dedupe::dedupe_memory_hits_for_window(
        visible_hits,
        &stable_context_messages,
        &workspace_stable_messages,
        &history_messages,
    );
    let runtime_constraints = cli_runtime_constraints(
        skill_selection.name.as_deref(),
        input.startup.home_root.as_str(),
        input.startup.workspace_root.as_deref(),
        &input.startup.workspace_instructions,
        &visible_hits,
        input.max_subagent_threads,
        input.max_subagent_active_turns,
    );
    let prompt_fragments = dedupe::filter_replayed_fragments(
        &history_messages,
        cli_dynamic_prompt_fragments(&skill_selection, &relevant_skills),
    );
    let git_state = workspace_git_state(input.workspace_snapshot);
    let mut dynamic_context_messages = Vec::new();
    if let Some(persona) = input.persona_state_message {
        dynamic_context_messages.push(persona.clone());
    }
    if let Some(block) = input
        .env_context_block
        .map(str::trim)
        .filter(|block| !block.is_empty())
    {
        dynamic_context_messages.push(AgentModelMessage::injected_context(
            "developer",
            format!("<local-resources-context>\n{block}\n</local-resources-context>"),
        ));
    }
    if let Some(block) = input
        .memory_thread_context
        .map(str::trim)
        .filter(|block| !block.is_empty())
    {
        let message = AgentModelMessage::injected_context(
            "developer",
            format!("<memory-thread-context>\n{block}\n</memory-thread-context>"),
        );
        if !context_message_already_replayed(&history_messages, &message) {
            dynamic_context_messages.push(message);
        }
    }
    if axon_agent_runtime::anomaly::ANOMALY_ENABLED_DEFAULT
        && let Some(state) = anomaly_state_text(&prompt, &history_messages)
    {
        dynamic_context_messages.push(AgentModelMessage::injected_context(
            "developer",
            format!("<anomaly-state-context>\n{state}\n</anomaly-state-context>"),
        ));
    }
    if let Some(note) =
        mcp_degraded_runtime_note(&input.startup.timeline.mcp_schema_cache, &history_messages)
    {
        dynamic_context_messages.push(note);
    }
    if let Some(note) = frozen_prefix_runtime_note(&history_messages) {
        dynamic_context_messages.push(note);
    }
    let environment_context = cli_environment_context(
        input.transport_context,
        input.notification_chat_id,
        input.delegatable_models,
    );
    let payload = ContextAssemblerRuntime
        .assemble_input(ContextAssemblerInput {
            config: ContextAssemblerConfig {
                selected_skill_name: skill_selection.name.clone(),
                workspace_instruction_paths: input
                    .startup
                    .workspace_instructions
                    .iter()
                    .map(|instruction| instruction.path.clone())
                    .collect(),
            },
            snapshot_input: axon_agent_runtime::AgentContextSnapshotInput {
                pane_id,
                cwd: input.cwd.to_owned(),
                git_state: git_state.clone(),
                shell_history: Vec::new(),
                command_activity: None,
                apply_history: Vec::new(),
                chat_history: Vec::new(),
                total_limit,
                reserved_for_tools,
            },
            memory_recall_input: Some(AgentMemoryRecallInput {
                hits: visible_hits,
                code_symbol_hits: Vec::new(),
                audience,
            }),
            ledger_context: input.ledger_context.cloned(),
            stable_prefix: input.stable_prefix.clone(),
            stable_context_messages,
            workspace_stable_messages,
            dynamic_context_messages,
            environment_context: Some(environment_context),
            history_messages,
            repo_structure: None,
            user_prompt: prompt,
            runtime_constraints: Some(runtime_constraints),
            pane_projection: cli_pane_projection(pane_id, input.cwd, git_state),
            additional_fragments: prompt_fragments,
        })
        .map_err(|error| format!("模型请求 payload 构造失败：{error:?}"))?;
    let mut model_payload = payload.payload;
    dedupe::dedupe_payload_injected_context(&mut model_payload);
    model_payload.model_tools = registry.model_tools_for_provider();
    Ok((model_payload, skill_selection))
}

/// 熔断期沿用缓存目录的 MCP server：用尾部低权威 note 告知模型，而不是改写工具描述。
///
/// 工具描述属于静态前缀，随熔断状态抖动会把整段缓存打掉两次（熔断一次、恢复一次）；
/// 熔断只影响「这一轮能不能调通」，用 note 表达既保住前缀，又让模型知道工具为什么调不通。
/// 同一份提示已经在历史里就不再追加，避免每轮多一条消息。
fn mcp_degraded_runtime_note(
    statuses: &[RunStartupMcpCacheStatus],
    history: &[AgentModelMessage],
) -> Option<AgentModelMessage> {
    let degraded = statuses
        .iter()
        .filter(|status| status.disposition == axon_mcp_runtime::MCP_SCHEMA_DISPOSITION_DEGRADED)
        .map(|status| status.server_id.as_str())
        .collect::<Vec<_>>();
    if degraded.is_empty() {
        return None;
    }
    let note = AgentModelMessage::runtime_note(
        AgentRuntimeNoteKind::McpServerDegraded,
        format!(
            "以下 MCP server 的发现期探测失败，本轮沿用上次成功的工具目录：{}。这些工具的调用会被快速拒绝并返回熔断原因，稍后重试即可；不要据此判定该能力不存在。",
            degraded.join(", ")
        ),
    );
    let already_present = history
        .iter()
        .any(|message| message.kind == note.kind && message.content == note.content);
    (!already_present).then_some(note)
}

/// 静态前缀在会话窗口内保持稳定：把「改了为什么没生效」讲清楚。
///
/// 只在非首次请求时追加一次（历史非空即非首次），历史里已有同类 note 时不再重复。
/// 措辞按条件句写：命令行单次运行每轮都是新进程，快照会随进程重建、改动立刻生效；
/// 断言「本会话已冻结」在那种场景下是假话，会让模型误判新内容没被加载。
fn frozen_prefix_runtime_note(history: &[AgentModelMessage]) -> Option<AgentModelMessage> {
    if history.is_empty() {
        return None;
    }
    let note = AgentModelMessage::runtime_note(
        AgentRuntimeNoteKind::PrefixFrozen,
        "本会话的静态前缀（系统提示、AGENTS.md、记忆、技能目录、MCP 工具表）在同一上下文窗口内保持稳定。若发现它们与磁盘上的现状不一致，说明这些改动发生在当前窗口建立之后：会在新会话或换窗后生效；MCP 工具表可在 TUI `/mcp` 或网关重探后立即生效。不要据此判定某项能力不存在。",
    );
    let already_present = history.iter().any(|message| message.kind == note.kind);
    (!already_present).then_some(note)
}

#[cfg(test)]
#[path = "run_model_payload_cache_replay_tests.rs"]
mod cache_replay_tests;

#[cfg(test)]
#[path = "run_model_payload_tests.rs"]
mod tests;
