//! Agent 模型请求 payload 构造。

use axon_context_fragments::{PromptFragment, PromptFragmentMetadata};
use axon_domain::{AxonError, AxonResult, MemorySourceOrigin};
use axon_memory::MemoryHybridHit;
use axon_prompts::{AgentRuntimeConstraintsTemplateInput, render_agent_runtime_constraints};
use serde::Serialize;

use crate::agent_context::AgentContextSnapshot;
use crate::agent_runtime_note::{
    AgentRuntimeNoteKind, conversation_checkpoint_content, runtime_note_content,
};
use crate::agent_session_stable_context::{
    validate_session_stable_context_messages, validate_workspace_stable_messages,
};
use crate::{
    AgentModelMessage, AgentModelMessageKind, AgentPaneProjection, AgentPromptContext,
    AgentPromptEngineeringRuntime, AgentToolRegistryRuntime, ModelToolDefinition, ToolRegistry,
    context::{
        PromptFragmentPipeline,
        fragments::{
            AgentContextSnapshotFragment, AgentContextWindowGuidanceFragment,
            AgentDelegationPolicyFragment, AgentPaneContextFragment, AgentPromptContextFragment,
            AgentRuntimeConstraintsFragment, AgentSystemPromptFragment, AgentToolPolicyFragment,
            AgentToolUsageGuidanceFragment,
        },
    },
};

/// Agent 模型请求输入。
#[derive(Debug, Clone, PartialEq)]
pub struct AgentModelPayloadInput {
    /// 用户原始 prompt。
    pub user_prompt: String,
    /// 首屏预编译的稳定 system/developer prefix。
    pub stable_prefix: AgentModelStablePrefix,
    /// 跨 Workspace 保持完整且顺序固定的稳定上下文消息。
    pub stable_context_messages: Vec<AgentModelMessage>,
    /// 同一工作区内恒定可缓存的上下文消息（项目 AGENTS.md 与全量可用 Skill 目录）。
    pub workspace_stable_messages: Vec<AgentModelMessage>,
    /// 随当前轮次或环境变化的动态上下文消息。
    pub dynamic_context_messages: Vec<AgentModelMessage>,
    /// 当前用户输入之前的 Provider 可见会话历史。
    pub history_messages: Vec<AgentModelMessage>,
    /// 当前 prompt 工程上下文。
    pub prompt_context: AgentPromptContext,
    /// 当前 turn 运行时约束摘要。
    pub runtime_constraints: Option<String>,
    /// Agent Pane 结构化投影。
    pub pane_projection: AgentPaneProjection,
    /// Agent 上下文快照。
    pub context_snapshot: AgentContextSnapshot,
}

/// 预编译的稳定模型消息前缀。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentModelStablePrefix {
    messages: Vec<AgentModelMessage>,
}

impl AgentModelStablePrefix {
    /// Consumes the prefix and returns the messages produced by the shared fragment pipeline.
    #[must_use]
    pub fn into_messages(self) -> Vec<AgentModelMessage> {
        self.messages
    }
}

impl AgentModelMessage {
    /// 构造低权威运行时 note。
    #[must_use]
    pub fn runtime_note(kind: AgentRuntimeNoteKind, content: impl AsRef<str>) -> Self {
        let mut message =
            Self::cache_excluded("user", runtime_note_content(kind, content.as_ref()));
        message.retention_class = crate::RetentionClass::P3Derivable;
        message.kind = AgentModelMessageKind::RuntimeNote(kind);
        message
    }

    /// 构造历史压缩 checkpoint。
    #[must_use]
    pub fn conversation_checkpoint(summary: impl AsRef<str>) -> Self {
        let mut message =
            Self::cache_excluded("user", conversation_checkpoint_content(summary.as_ref()));
        message.retention_class = crate::RetentionClass::P1State;
        message.kind = AgentModelMessageKind::ConversationCheckpoint;
        message
    }
}

/// Agent 模型请求 payload。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentModelPayload {
    /// OpenAI-compatible messages。
    pub messages: Vec<AgentModelMessage>,
    /// 模型可见工具定义。
    pub model_tools: Vec<ModelToolDefinition>,
    /// 使用到的上下文 section 数量。
    pub context_section_count: usize,
    /// 是否包含 Agent Pane 投影。
    pub agent_pane_included: bool,
    /// 本轮注入的非会话上下文（Workspace、Skills、环境、上下文快照等）。
    ///
    /// 按 Provider 可见顺序逐条保存：它随 turn 一起持久化，并在后续轮次按原位置回放。
    /// Provider 前缀缓存只有在会话内消息列表「只追加」时才可能跨轮命中，因此这份清单
    /// 既不能在下一轮重新推导，也不能随工作区或环境变化而改写。
    #[serde(skip)]
    pub injected_context_messages: Vec<AgentModelMessage>,
}

/// Memory 命中对模型可见运行约束的投影。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentModelMemoryGuidanceProjection {
    /// provider 可见的工具使用建议。
    pub tool_guidance: Vec<String>,
    /// provider 可见的 verify 策略约束。
    pub verify_constraint: Option<&'static str>,
}

/// Input for projecting provider-visible runtime constraints.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentModelRuntimeConstraintsInput<'a> {
    /// Surface name.
    pub surface: &'a str,
    /// Selected skill name.
    pub selected_skill_name: Option<&'a str>,
    /// 用户级 Home 的实际目录。
    pub home_root: &'a str,
    /// 当前 Workspace 的实际工作目录投影。
    pub workspace_root: &'a str,
    /// Workspace instruction paths already selected by the caller.
    pub workspace_instruction_paths: Vec<String>,
    /// Surface capability lines supplied by the caller.
    pub capability_lines: Vec<String>,
    /// Memory hits injected into the model context.
    pub memory_hits: &'a [MemoryHybridHit],
}

/// Agent 模型请求 payload runtime。
#[derive(Debug, Default, Clone, Copy)]
pub struct AgentModelPayloadRuntime;

impl AgentModelPayloadRuntime {
    /// 预编译主 turn 唯一稳定的 Agent system/developer prefix。
    ///
    /// 前缀依次是通用 system prompt、子代理委托策略与主 turn 工具策略；
    /// 子代理身份使用 [`Self::compile_subagent_stable_prefix`]。
    #[must_use]
    pub fn compile_stable_prefix(&self) -> AgentModelStablePrefix {
        self.compile_stable_prefix_with_tool_policy(true)
    }

    /// 预编译子代理稳定前缀。
    ///
    /// 子代理不装配主 turn 工具策略，因此看不到 `builtin.delegate_to_fast` 与
    /// `builtin.goal_create` 的使用说明；该前缀逐字节等于主 turn 前缀的真前缀，
    /// 两类请求仍能共享 provider 前缀缓存。
    #[must_use]
    pub fn compile_subagent_stable_prefix(&self) -> AgentModelStablePrefix {
        self.compile_stable_prefix_with_tool_policy(false)
    }

    fn compile_stable_prefix_with_tool_policy(
        &self,
        include_tool_policy: bool,
    ) -> AgentModelStablePrefix {
        let runtime = AgentPromptEngineeringRuntime;
        let system = AgentSystemPromptFragment::new(runtime.system_prompt());
        let delegation = AgentDelegationPolicyFragment::new();
        let context_window_guidance = AgentContextWindowGuidanceFragment::new();
        let tool_usage_guidance = AgentToolUsageGuidanceFragment::new();
        let mut fragments = vec![
            (system.metadata(), system.render()),
            (delegation.metadata(), delegation.render()),
            (
                context_window_guidance.metadata(),
                context_window_guidance.render(),
            ),
            (tool_usage_guidance.metadata(), tool_usage_guidance.render()),
        ];
        if include_tool_policy {
            let tool_policy = AgentToolPolicyFragment::new();
            fragments.push((tool_policy.metadata(), tool_policy.render()));
        }
        self.compile_stable_prefix_with_fragments(fragments)
    }

    /// Compiles a stable prefix through the fragment pipeline.
    #[must_use]
    pub fn compile_stable_prefix_with_fragments(
        &self,
        fragments: Vec<(PromptFragmentMetadata, String)>,
    ) -> AgentModelStablePrefix {
        let mut pipeline = PromptFragmentPipeline::new();
        for (metadata, content) in fragments {
            pipeline.push_text(metadata, content);
        }
        AgentModelStablePrefix {
            messages: pipeline.into_messages(),
        }
    }

    /// 构造模型请求 payload。
    pub fn build(&self, input: &AgentModelPayloadInput) -> AxonResult<AgentModelPayload> {
        self.build_with_fragments(input, Vec::new())
    }

    /// 构造模型请求 payload，并注入额外的 context fragments。
    pub fn build_with_fragments(
        &self,
        input: &AgentModelPayloadInput,
        additional_fragments: Vec<Box<dyn axon_context_fragments::PromptFragment>>,
    ) -> AxonResult<AgentModelPayload> {
        self.build_with_fragments_owned(input.clone(), additional_fragments)
    }

    /// 消费输入并直接移动稳定前缀、历史与注入块构造 payload，省去每轮全量深拷贝。
    pub fn build_with_fragments_owned(
        &self,
        input: AgentModelPayloadInput,
        additional_fragments: Vec<Box<dyn axon_context_fragments::PromptFragment>>,
    ) -> AxonResult<AgentModelPayload> {
        let user_prompt = input.user_prompt.trim();
        if user_prompt.is_empty() {
            return Err(AxonError::EmptyInput);
        }

        let prompt_runtime = AgentPromptEngineeringRuntime;
        // 这里下发的是完整内置工具表，不按身份裁剪：裁剪点只允许存在一处（子代理执行器），
        // 否则同一身份在不同路径上会拿到不同的 tools 字段，前缀缓存随之作废。
        let model_tools = builtin_model_tools()?;
        validate_session_stable_context_messages(&input.stable_context_messages)?;
        validate_workspace_stable_messages(&input.workspace_stable_messages)?;

        let mut fragments = prompt_control_fragments(
            prompt_runtime,
            &input.prompt_context,
            input.runtime_constraints.as_deref(),
        );
        let snapshot_fragment =
            AgentContextSnapshotFragment::try_from_snapshot(&input.context_snapshot)?;
        let context_section_count = snapshot_fragment.section_count();
        if context_section_count > 0 {
            fragments.push(Box::new(snapshot_fragment));
        }
        fragments.push(Box::new(AgentPaneContextFragment::new(
            input.pane_projection.explain(),
        )));
        fragments.extend(additional_fragments);
        let mut pipeline = PromptFragmentPipeline::new();
        pipeline.extend_fragments(fragments);

        let mut dynamic_context_messages = input.dynamic_context_messages;
        for message in &mut dynamic_context_messages {
            message.cache_excluded = true;
        }
        let mut injected_context_messages = dynamic_context_messages;
        injected_context_messages.extend(pipeline.into_messages());

        let mut messages = input.stable_prefix.messages;
        messages.extend(input.stable_context_messages);
        messages.extend(input.workspace_stable_messages);
        messages.extend(input.history_messages);
        let injected_tail = injected_context_messages.clone();
        messages.extend(injected_context_messages);

        messages.push(AgentModelMessage::text("user", user_prompt));

        Ok(AgentModelPayload {
            messages,
            model_tools,
            context_section_count,
            agent_pane_included: true,
            injected_context_messages: injected_tail,
        })
    }
}

fn prompt_control_fragments(
    runtime: AgentPromptEngineeringRuntime,
    prompt_context: &AgentPromptContext,
    runtime_constraints: Option<&str>,
) -> Vec<Box<dyn axon_context_fragments::PromptFragment>> {
    let mut fragments: Vec<Box<dyn axon_context_fragments::PromptFragment>> = vec![Box::new(
        AgentPromptContextFragment::new(runtime.prompt_context_block(prompt_context)),
    )];
    if let Some(runtime_constraints) = runtime.runtime_constraints_block(runtime_constraints) {
        fragments.push(Box::new(AgentRuntimeConstraintsFragment::new(
            runtime_constraints,
        )));
    }
    fragments
}

/// 内置工具全表进程内只读缓存：工具注册表与 JSON schema 在启动时不变，
/// 每轮重建会让上下文装配反复支付注册与序列化成本，并给缓存前缀埋下漂移风险。
static BUILTIN_MODEL_TOOLS: std::sync::OnceLock<Vec<ModelToolDefinition>> =
    std::sync::OnceLock::new();

/// 内置工具全表（未按身份裁剪）。
///
/// 主 turn 专属能力（计划、Goal、委派、提问）**不得**出现在子代理可见的工具表里，
/// 但裁剪点必须是唯一的：子代理执行器按 `MAIN_TURN_ONLY_TOOL_QUALIFIED_NAMES`
/// 一次性收敛，保证所有子代理拿到逐字节相同的 `tools` 字段，彼此之间可共享前缀缓存。
fn builtin_model_tools() -> AxonResult<Vec<ModelToolDefinition>> {
    if let Some(tools) = BUILTIN_MODEL_TOOLS.get() {
        return Ok(tools.clone());
    }
    let mut registry = ToolRegistry::new();
    AgentToolRegistryRuntime::register_builtin_tools(&mut registry)?;
    let tools = registry.model_tools();
    let _ = BUILTIN_MODEL_TOOLS.set(tools.clone());
    Ok(tools)
}

/// 将 Memory 命中投影为 provider 可见的模型约束。
#[must_use]
pub fn agent_model_memory_guidance_projection(
    hits: &[MemoryHybridHit],
) -> AgentModelMemoryGuidanceProjection {
    AgentModelMemoryGuidanceProjection {
        tool_guidance: agent_model_memory_tool_guidance(hits),
        verify_constraint: agent_model_memory_verify_constraint(hits),
    }
}

/// Project CLI/runtime facts into provider-visible runtime constraints.
#[must_use]
pub fn agent_model_runtime_constraints(input: AgentModelRuntimeConstraintsInput<'_>) -> String {
    let selected_skill_name = input.selected_skill_name.unwrap_or("none");
    let workspace_instruction_paths = if input.workspace_instruction_paths.is_empty() {
        "none".to_owned()
    } else {
        input.workspace_instruction_paths.join(", ")
    };
    let memory_projection = agent_model_memory_guidance_projection(input.memory_hits);
    render_agent_runtime_constraints(&AgentRuntimeConstraintsTemplateInput {
        surface: input.surface.to_owned(),
        selected_skill: selected_skill_name.to_owned(),
        home_root: input.home_root.to_owned(),
        workspace_root: input.workspace_root.to_owned(),
        workspace_instructions: workspace_instruction_paths,
        capability_lines: input.capability_lines,
        memory_tool_guidance: (!memory_projection.tool_guidance.is_empty())
            .then(|| memory_projection.tool_guidance.join(" | ")),
        memory_verify_candidate: memory_projection.verify_constraint.map(ToOwned::to_owned),
        memory_citation_protocol: memory_citation_protocol(input.memory_hits),
    })
}

/// 返回子代理 turn 的非递归委托指导。
#[must_use]
pub fn agent_subagent_runtime_guidance(
    max_subagent_threads: usize,
    active_subagent_threads: usize,
    max_active_turns: usize,
    active_turns: usize,
) -> String {
    let available_threads = max_subagent_threads.saturating_sub(active_subagent_threads);
    let available_turns = max_active_turns.saturating_sub(active_turns);
    format!(
        "[Axon Subagent Runtime]\ndelegation_policy=shared_control\nsubagent_spawn_tools=available\nsubagent_rule=Fast 子代理禁止继续派生；普通子代理可按任务需要继续派生，并可派生 Fast；所有后代共享线程与活跃 turn 配额\nsubagent_threads={active_subagent_threads}/{max_subagent_threads}; available={available_threads}\nactive_turns={active_turns}/{max_active_turns}; available={available_turns}"
    )
}

/// 返回每个 turn 都注入的主动委托与容量指导。
///
/// 该指导是 cache-excluded 的动态事实，故不会改变 stable prompt cache 锚点。
#[must_use]
pub fn agent_delegation_runtime_guidance(
    max_subagent_threads: usize,
    active_subagent_threads: usize,
    max_active_turns: usize,
    active_turns: usize,
) -> String {
    let available_threads = max_subagent_threads.saturating_sub(active_subagent_threads);
    let available_turns = max_active_turns.saturating_sub(active_turns);
    format!(
        "[Axon Delegation Runtime]\n\
delegation_policy=proactive\n\
delegate_to_fast=高频用于独立只读检索、局部摘要、测试归因和低风险核验\n\
complex_analysis=跨模块架构、复杂根因、安全与正确性约束由主 Agent 直接完成\n\
parallel_rule=独立只读任务同轮并发；共享写入、审批、用户交互和顺序依赖保持前台串行\n\
subagent_threads={active_subagent_threads}/{max_subagent_threads}; available={available_threads}\n\
active_turns={active_turns}/{max_active_turns}; available={available_turns}\n\
capacity_rule=spawn 容量与 active turn 执行容量分开计算；满载时继续父 Agent 的非依赖工作",
    )
}

fn memory_citation_protocol(hits: &[MemoryHybridHit]) -> Option<String> {
    let ids = hits
        .iter()
        .filter(|hit| {
            hit.record
                .record
                .content_ref
                .as_deref()
                .is_some_and(|content_ref| !content_ref.trim().is_empty())
        })
        .map(|hit| hit.record.record.id.0.to_string())
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return None;
    }
    Some(format!(
        "memory_citation_required=true\nmemory_citation_allowed_ids={}\nmemory_citation_format=<oai-mem-citation><citation_entries>memory:<id>|note=[short reason]</citation_entries></oai-mem-citation>\nmemory_citation_rule=仅当回答实际采用已注入 Memory 时引用 allowed IDs；不要引用未列出的 Memory ID。",
        ids.join(",")
    ))
}

/// 单条 Memory 来源对应的 provider 可见工具建议。
#[must_use]
pub fn agent_model_memory_guidance_for_origin(origin: MemorySourceOrigin) -> Option<&'static str> {
    match origin {
        MemorySourceOrigin::AgentProcedure => Some(
            "memory-guidance: apply the recalled procedure when relevant and verify it against current state",
        ),
        _ => None,
    }
}

fn agent_model_memory_tool_guidance(hits: &[MemoryHybridHit]) -> Vec<String> {
    let mut guidance = hits
        .iter()
        .filter_map(|hit| {
            guidance_for_content_ref(hit.record.record.content_ref.as_deref()).or_else(|| {
                hit.record.record.source_trace.as_ref().and_then(|trace| {
                    agent_model_memory_guidance_for_origin(trace.origin).map(ToOwned::to_owned)
                })
            })
        })
        .collect::<Vec<_>>();
    guidance.sort();
    guidance.dedup();
    guidance
}

fn guidance_for_content_ref(content_ref: Option<&str>) -> Option<String> {
    content_ref?
        .strip_prefix("memory-ref:tool-guidance:")
        .map(|rule| format!("memory-guidance: {rule}"))
}

fn agent_model_memory_verify_constraint(_hits: &[MemoryHybridHit]) -> Option<&'static str> {
    None
}

#[cfg(test)]
#[path = "agent_model_payload_tests.rs"]
mod tests;
