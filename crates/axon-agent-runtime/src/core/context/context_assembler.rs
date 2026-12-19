//! 统一上下文装配器：把快照采集、Memory 召回注入、预算规划和 payload 构造收敛到单次调用。

use crate::agent_context::{AgentContextRuntime, AgentContextSnapshot, AgentContextSnapshotInput};
use crate::agent_model_payload::{
    AgentModelPayload, AgentModelPayloadInput, AgentModelPayloadRuntime, AgentModelStablePrefix,
};
use crate::agent_pane::AgentPaneProjection;
use crate::environment_context::{EnvironmentClockFragment, EnvironmentContext};
use crate::focus_resolver::{FocusResolutionInput, FocusResolverRuntime};
use crate::{AgentPromptContext, RepoStructureQueryReport};
use axon_context_fragments::PromptFragment;

use crate::AgentMemoryRecallInput;
use axon_domain::{AxonResult, TokenBudget};

const MINIMUM_CONTEXT_RESERVE_TOKENS: u64 = 1;

/// 上下文装配器配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextAssemblerConfig {
    /// 当前选中的 skill 名称。
    pub selected_skill_name: Option<String>,
    /// 已命中的 workspace instruction 路径。
    pub workspace_instruction_paths: Vec<String>,
}

/// 上下文装配产出。
#[derive(Debug, Clone, PartialEq)]
pub struct ContextAssemblyResult {
    /// 最终模型 payload。
    pub payload: AgentModelPayload,
    /// 上下文快照（含 budget plan，可用于审计）。
    pub snapshot: AgentContextSnapshot,
    /// Repo Structure Model 查询结果。
    pub repo_structure: Option<RepoStructureQueryReport>,
}

/// 上下文装配输入。
pub struct ContextAssemblerInput {
    /// 上下文装配配置。
    pub config: ContextAssemblerConfig,
    /// Snapshot 采集输入。
    pub snapshot_input: AgentContextSnapshotInput,
    /// Memory 召回输入。
    pub memory_recall_input: Option<AgentMemoryRecallInput>,
    /// 当前作用域的 Work Ledger 投影。
    pub ledger_context: Option<crate::LedgerContextProjection>,
    /// 首屏预编译的稳定 system/developer prefix。
    pub stable_prefix: AgentModelStablePrefix,
    /// 跨 Workspace 保持完整且顺序固定的稳定白名单上下文。
    pub stable_context_messages: Vec<crate::AgentModelMessage>,
    /// 同一工作区内恒定可缓存的上下文（项目 AGENTS.md 与全量可用 Skill 目录）。
    pub workspace_stable_messages: Vec<crate::AgentModelMessage>,
    /// 必须放在历史后的动态上下文消息。
    pub dynamic_context_messages: Vec<crate::AgentModelMessage>,
    /// 当前 turn 的环境补充；不得重复 CWD、Workspace、Git 或运行约束。
    pub environment_context: Option<EnvironmentContext>,
    /// 当前用户输入之前的 Provider 可见会话历史。
    pub history_messages: Vec<crate::AgentModelMessage>,
    /// 提交后并行准备的 Repo Structure 查询结果。
    pub repo_structure: Option<RepoStructureQueryReport>,
    /// 用户原始 prompt。
    pub user_prompt: String,
    /// 运行时约束。
    pub runtime_constraints: Option<String>,
    /// Agent Pane 投影。
    pub pane_projection: AgentPaneProjection,
    /// 调用方提供的动态 prompt fragments。
    pub additional_fragments: Vec<Box<dyn PromptFragment>>,
}

/// 按真实模型窗口构造 Snapshot 预算。
///
/// Snapshot 只预算动态上下文片段；模型输出由自动换窗统一治理，工具 schema
/// 由 provider 请求层治理，因此这里只保留工具预算所需的最小非零占位。
pub fn model_context_snapshot_budgets(
    context_window: u64,
) -> AxonResult<(TokenBudget, TokenBudget)> {
    Ok((
        TokenBudget::new(context_window)?,
        TokenBudget::new(MINIMUM_CONTEXT_RESERVE_TOKENS)?,
    ))
}

/// 统一 Context Assembler runtime：单次调用完成从原始输入到 AgentModelPayload 的全链路装配。
#[derive(Debug, Default, Clone, Copy)]
pub struct ContextAssemblerRuntime;

impl ContextAssemblerRuntime {
    /// 装配完整 payload。
    pub fn assemble_input(
        &self,
        input: ContextAssemblerInput,
    ) -> AxonResult<ContextAssemblyResult> {
        let context_runtime = AgentContextRuntime;
        let mut snapshot = context_runtime.snapshot(input.snapshot_input);

        if let Some(ledger_context) = input.ledger_context.as_ref() {
            let focus = FocusResolverRuntime.resolve(FocusResolutionInput {
                interaction_content: &input.user_prompt,
                scope: &ledger_context.scope,
                active_goals: &ledger_context.active_goals,
            });
            let mut focused_ledger = ledger_context.clone();
            focused_ledger.active_goals = focus
                .goal_id
                .as_ref()
                .into_iter()
                .flat_map(|goal_id| {
                    ledger_context
                        .active_goals
                        .iter()
                        .filter(move |task| task.goal_id == *goal_id)
                        .cloned()
                })
                .collect();
            snapshot = context_runtime.inject_ledger_context(snapshot, &focused_ledger);
        }

        if let Some(recall_input) = input.memory_recall_input.as_ref() {
            snapshot = context_runtime.inject_memory_recall(snapshot, recall_input);
        }
        let repo_structure = input.repo_structure;
        if let Some(report) = repo_structure.as_ref() {
            snapshot = context_runtime.inject_repo_structure_summary(snapshot, report);
        }

        let mut dynamic_context_messages = input.dynamic_context_messages;
        let clock_fragment = input
            .environment_context
            .as_ref()
            .and_then(EnvironmentClockFragment::from_context);
        if let Some(environment_context) = input.environment_context {
            dynamic_context_messages.push(environment_context.to_message());
        }

        let payload_input = AgentModelPayloadInput {
            user_prompt: input.user_prompt,
            stable_prefix: input.stable_prefix,
            stable_context_messages: input.stable_context_messages,
            workspace_stable_messages: input.workspace_stable_messages,
            dynamic_context_messages,
            history_messages: input.history_messages,
            prompt_context: AgentPromptContext {
                selected_skill_name: input.config.selected_skill_name.clone(),
                workspace_instruction_paths: input.config.workspace_instruction_paths.clone(),
            },
            runtime_constraints: input.runtime_constraints.clone(),
            pane_projection: input.pane_projection,
            context_snapshot: snapshot.clone(),
        };

        // 构造 fragments 并注入到 payload
        let fragment_builder = crate::context::FragmentBuilder;
        let mut fragments =
            fragment_builder.build_fragments(&crate::context::FragmentBuilderConfig {
                context_snapshot: &snapshot,
                prompt_context: &payload_input.prompt_context,
                runtime_constraints: payload_input.runtime_constraints.as_deref(),
                user_prompt: Some(&payload_input.user_prompt),
                document_symbol_provider: None,
            });
        fragments.extend(input.additional_fragments);
        // 时刻块永远排在注入上下文最后一条：它每轮必变，只有放到末尾，
        // 变化的代价才收敛成一个块，而不是把它后面的全部注入块一起作废。
        if let Some(clock_fragment) = clock_fragment {
            fragments.push(Box::new(clock_fragment));
        }

        let mut payload =
            AgentModelPayloadRuntime.build_with_fragments_owned(payload_input, fragments)?;
        dedupe_injected_context(&mut payload);

        Ok(ContextAssemblyResult {
            payload,
            snapshot,
            repo_structure,
        })
    }
}

const CLOCK_CONTEXT_MARKER: &str = "<clock-context>";

/// 跨轮注入块内容级去重：与历史里最后一份同标记块逐字节一致的动态上下文不再重复注入，
/// 只保留每轮刷新的 `<clock-context>`。这一步下沉到统一装配器，确保所有调用方
/// （主 turn、子代理、压测与桌面端）共享同一份低冗余、可缓存前缀的载荷。
fn dedupe_injected_context(payload: &mut AgentModelPayload) {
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

    let prefix = &payload.messages[..injected_start];
    let kept = payload
        .injected_context_messages
        .iter()
        .filter(|message| {
            context_block_marker(&message.content) == CLOCK_CONTEXT_MARKER
                || !context_block_matches(
                    prefix,
                    context_block_marker(&message.content),
                    &message.content,
                )
        })
        .cloned()
        .collect::<Vec<_>>();
    if kept.len() == injected_count {
        return;
    }
    payload.injected_context_messages = kept.clone();
    payload.messages.splice(injected_start..injected_end, kept);
}

fn context_block_marker(content: &str) -> &str {
    let trimmed = content.trim_start();
    if trimmed.starts_with(crate::WORKSPACE_INSTRUCTIONS_START_MARKER) {
        return crate::WORKSPACE_INSTRUCTIONS_START_MARKER;
    }
    trimmed.split('\n').next().unwrap_or_default().trim()
}

fn context_block_matches(
    history: &[crate::AgentModelMessage],
    marker: &str,
    candidate: &str,
) -> bool {
    if marker.is_empty() {
        return false;
    }
    history
        .iter()
        .rev()
        .find(|message| is_context_dedupe_candidate(message) && message.content.contains(marker))
        .is_some_and(|message| message.content.trim() == candidate.trim())
}

fn is_context_dedupe_candidate(message: &crate::AgentModelMessage) -> bool {
    message.kind == crate::AgentModelMessageKind::InjectedContext
        || (matches!(message.role.as_str(), "developer" | "system")
            && message.source == crate::AgentModelMessageSource::Context)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn injected(content: &str) -> crate::AgentModelMessage {
        crate::AgentModelMessage::injected_context("developer", content)
    }

    fn payload(
        history: Vec<crate::AgentModelMessage>,
        injected: Vec<crate::AgentModelMessage>,
    ) -> AgentModelPayload {
        let mut messages = history;
        messages.extend(injected.iter().cloned());
        messages.push(crate::AgentModelMessage::text("user", "本轮提问"));
        AgentModelPayload {
            messages,
            model_tools: Vec::new(),
            context_section_count: 0,
            agent_pane_included: true,
            injected_context_messages: injected,
        }
    }

    #[test]
    fn dedupe_keeps_information_in_history_and_always_keeps_clock() {
        let snapshot = "<agent-context-snapshot>\ngit=master dirty\n</agent-context-snapshot>";
        let clock = "<clock-context>\n2026-12-19T12:00:00+08:00\n</clock-context>";
        let mut payload = payload(
            vec![
                injected(snapshot),
                crate::AgentModelMessage::text("user", "上一轮"),
            ],
            vec![injected(snapshot), injected(clock)],
        );
        dedupe_injected_context(&mut payload);
        assert_eq!(payload.injected_context_messages, vec![injected(clock)]);
        assert!(
            payload.messages.iter().any(|m| m.content == snapshot),
            "重复块仍完整保留在 provider 可见历史里，不能失忆"
        );
        assert!(payload.messages.iter().any(|m| m.content == clock));
    }

    #[test]
    fn dedupe_reinjects_when_context_changes_or_history_compacted() {
        let old = "<agent-context-snapshot>\ngit=master clean\n</agent-context-snapshot>";
        let new = "<agent-context-snapshot>\ngit=master dirty\n</agent-context-snapshot>";
        let mut changed = payload(vec![injected(old)], vec![injected(new)]);
        dedupe_injected_context(&mut changed);
        assert_eq!(changed.injected_context_messages, vec![injected(new)]);

        let mut compacted = payload(Vec::new(), vec![injected(new)]);
        dedupe_injected_context(&mut compacted);
        assert_eq!(
            compacted.injected_context_messages,
            vec![injected(new)],
            "历史被压缩后不得依赖历史块而跳过注入"
        );
    }
}
