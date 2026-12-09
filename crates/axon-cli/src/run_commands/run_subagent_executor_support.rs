//! Provider 子代理执行器的纯支持逻辑。

use std::{
    path::Path,
    sync::{Arc, RwLock},
};

use axon_agent_runtime::{AgentModelMessage, AgentModelPayload, AgentPath, ToolRegistry};
use axon_config::{ModelConfig, ProviderConfig};
use axon_domain::DaemonSessionId;
use axon_session::{RuntimeStore, SubagentSessionRequest};

/// 内务记忆反思子代理的极简系统提示：仅按索引卡回查轨迹与搜索记忆，不挂载编码规则。
pub(super) const SELF_ITERATION_REFLECTION_SYSTEM_PROMPT: &str = "你是 AXON 的自我迭代记忆反思子代理。仅依据随附的反思索引卡按需调用 builtin.turn_trace 与 builtin.memory_search 核对原文与既有记忆，不延续父任务，严格按任务消息要求输出单个 JSON 对象。";

/// 解析这个子代理的会话：同一个根会话下的同一个代理路径恒定落到同一条会话。
///
/// 会话标识是服务端 ULID，不再由「父会话 + 分隔符 + 路径」拼出来：关系落在
/// `sessions.root_session_id` 与 `sessions.agent_path` 两列上，因此这里必须查登记表。
/// 查询与登记是同一个入口，并发派发也不会长出两条子会话。
///
/// 返回这条会话的两个标识：会话身份，以及它自己的运行窗口（Thread 线程标识）。
pub(crate) fn resolve_child_session(
    config_path: &Path,
    parent_session_id: &str,
    cwd: &str,
    task_path: &AgentPath,
) -> Result<super::RunIdentities, String> {
    let root_session_id = DaemonSessionId::new(parent_session_id.to_owned())
        .map_err(|error| format!("父会话标识非法：{error:?}"))?;
    let store = super::run_agent_store::shared_runtime_store(config_path)?;
    // 登记入口直接回整行会话：会话身份与运行窗口一次拿全，不必再回表。
    let record = store
        .resolve_subagent_session(&SubagentSessionRequest {
            root_session_id,
            agent_path: task_path.as_str().to_owned(),
            cwd: cwd.to_owned(),
            now_ms: axon_time::unix_now_ms(),
        })
        .map_err(|error| format!("子代理会话登记失败：{error:?}"))?;
    Ok(super::RunIdentities::new(
        record.session_id.as_str().to_owned(),
        record.current_run_id,
    ))
}

#[derive(Debug, Clone)]
pub(super) struct ChildModelSelection {
    pub(super) provider: ProviderConfig,
    pub(super) model: ModelConfig,
    pub(super) channel_chain: Vec<(ModelConfig, ProviderConfig)>,
    pub(super) routing_key: String,
    pub(super) reasoning_effort: Option<String>,
}

/// 该子代理请求是否按单次无状态评估运行（不重放同一子会话的既有历史）。
///
/// 固定角色（`system_prompt_override`）与运行侧内务子代理（自迭代反思、显著度评估）
/// 在同一根会话下恒定复用同一条子会话路径；重放历史会把历次评估无限累加，
/// 让输入随轮次膨胀直到撞上下文上限。
pub(crate) fn is_stateless_child_evaluation(
    input: &super::run_subagent_executor::RunSubagentExecutionInput,
) -> bool {
    input.system_prompt_override.is_some()
        || super::run_thread_children::is_internal_agent_path(input.task_path.as_str())
}

/// 为无状态单次评估子代理（固定系统提示或内务反思/显著度评估）构造极简载荷。
///
/// 跳过工作区快照、记忆召回、Skill 路由与编码提示，避免每轮内务评估携带上万 Token 无关上下文。
pub(super) fn build_stateless_evaluation_model_input(
    config_path: &Path,
    session_id: &str,
    startup: &super::RunStartupSnapshot,
    input: &super::run_subagent_executor::RunSubagentExecutionInput,
) -> (
    super::run_request_payload::BuildRunModelPayloadOutput,
    Arc<RwLock<ToolRegistry>>,
) {
    let internal = super::run_thread_children::is_internal_agent_path(input.task_path.as_str());
    let system_content = match input.system_prompt_override.as_deref() {
        Some(system_prompt) => {
            if input.structured_output.is_none() && !internal {
                let parent = input
                    .task_path
                    .parent()
                    .unwrap_or_else(|| input.task_path.clone());
                let instruction = super::run_subagent_executor::subagent_result_instruction(parent);
                format!("{system_prompt}\n\n{instruction}")
            } else {
                system_prompt.to_owned()
            }
        }
        None => SELF_ITERATION_REFLECTION_SYSTEM_PROMPT.to_owned(),
    };
    let (execution_tools, model_tools) = if input.tools_enabled {
        let execution_tools = startup.execution_tools_for_session(config_path, session_id);
        let model_tools = execution_tools
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .model_tools_for_provider();
        (execution_tools, model_tools)
    } else {
        (Arc::new(RwLock::new(ToolRegistry::new())), Vec::new())
    };
    let model_payload = AgentModelPayload {
        messages: vec![
            AgentModelMessage::text("system", system_content),
            AgentModelMessage::text("user", input.message.clone()),
        ],
        model_tools,
        context_section_count: 0,
        agent_pane_included: false,
        injected_context_messages: Vec::new(),
    };
    (
        super::run_request_payload::BuildRunModelPayloadOutput {
            persona_warnings: Vec::new(),
            model_payload,
            skill_selection: Default::default(),
            memory_recall: None,
            memory_disclosure_policy: input.memory_disclosure_policy(),
        },
        execution_tools,
    )
}
