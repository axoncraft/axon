//! 语音前脑（Front Brain）端口契约、工具定义、静态系统提示委托与单调追加窗口历史。
//!
//! 本模块位于网关基础设施层，不依赖具体 Provider SDK 或 Agent 运行时循环实现，
//! 具体模型调用与会话控制由上层（CLI 组合根）注入 [`VoiceFrontBrain`] 与
//! [`VoiceSessionControl`] 实现；提示词模板集中由 `axon_prompts` 维护，
//! 窗口 token 估算复用 `axon_agent_runtime`。

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use axon_agent_runtime::{AgentModelMessage, estimated_history_tokens};
use axon_prompts::{
    VoiceHandoffSnapshotItem, render_voice_asr_correction_system_prompt,
    render_voice_front_brain_budget_warning, render_voice_front_brain_handoff_snapshot,
    render_voice_front_brain_session_context, render_voice_front_brain_session_context_with_terms,
    render_voice_front_brain_system_prompt, render_voice_front_brain_system_prompt_with_tone_tags,
};

/// 委派主会话异步执行工具名（仅前脑可见）。
pub const TOOL_HANDOFF_TO_AGENT: &str = "handoff_to_agent";
/// 查询主会话异步委派进度工具名（仅前脑可见）。
pub const TOOL_QUERY_HANDOFF: &str = "query_handoff";
/// 明确取消主会话异步委派工具名（仅前脑可见）。
pub const TOOL_CANCEL_HANDOFF: &str = "cancel_handoff";
/// 口头作答主会话提问工具名（仅前脑可见）。
pub const TOOL_ANSWER_QUESTION: &str = "answer_question";
/// 前脑专属换窗压缩工具名（仅前脑可见，绝不注入主会话、Goal、子代理或 Cron）。
pub const TOOL_COMPACT_CONTEXT: &str = "compact_context";

/// 触发软水位提醒的前脑对话轮数。
pub const FRONT_BRAIN_WARN_PAIRS: usize = 14;
/// 触发软水位提醒的前脑上下文估算 token 数。
pub const FRONT_BRAIN_WARN_TOKENS: u64 = 4_500;
/// 触发运行时兜底换窗的前脑对话轮数硬上限。
pub const FRONT_BRAIN_HARD_PAIRS: usize = 20;
/// 触发运行时兜底换窗的前脑上下文估算 token 硬上限。
pub const FRONT_BRAIN_HARD_TOKENS: u64 = 7_500;
/// 兜底换窗时留在新窗口尾部的最近问答轮数。
const FRONT_BRAIN_FALLBACK_KEEP_PAIRS: usize = 2;
/// 换窗摘要最大保留字符数。
const MAX_CHECKPOINT_CHARS: usize = 1_600;
/// 兜底摘要中每条旧消息摘录的最大字符数。
const FALLBACK_SNIPPET_CHARS: usize = 96;

/// 前脑对话消息角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontBrainRole {
    /// 用户语音识别定稿消息。
    User,
    /// 前脑语音回复或工具调用消息。
    Assistant,
    /// 工具执行结果回执消息。
    Tool,
}

/// 前脑发起的工具调用请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainToolCall {
    /// Provider 分配的调用 ID。
    pub id: String,
    /// 工具名称（5 个前脑专属调度与换窗工具之一）。
    pub name: String,
    /// JSON 对象格式的工具参数。
    pub arguments: serde_json::Value,
}

/// 前脑可见的单条历史消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainMessage {
    /// 消息角色。
    pub role: FrontBrainRole,
    /// 消息正文文本。
    pub content: String,
    /// Assistant 角色发起的工具调用列表（仅当本条为 tool-call 消息时非空）。
    pub tool_calls: Vec<FrontBrainToolCall>,
    /// Tool 角色对应的前置 tool call ID。
    pub tool_call_id: Option<String>,
}

impl FrontBrainMessage {
    /// 构造一条用户语音消息。
    #[must_use]
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: FrontBrainRole::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// 构造一条助手文本回复消息。
    #[must_use]
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: FrontBrainRole::Assistant,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// 构造一条工具结果消息。
    #[must_use]
    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: FrontBrainRole::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.into()),
        }
    }
}

/// 主会话委派等待用户作答的摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainPendingQuestion {
    /// 提问工具调用 ID。
    pub call_id: String,
    /// 问题摘要文本。
    pub summary: String,
}

/// 注入到前脑尾部动态上下文的主会话委派快照（不进入 `system` 前缀）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainHandoffSnapshot {
    /// 前脑可读短委派标识（如 `handoff-1`）。
    pub handoff_id: String,
    /// 对应的主会话 Interaction ID。
    pub interaction_id: String,
    /// 委派处理事项说明。
    pub instruction: String,
    /// 当前状态标签（如 `running` / `waiting_question` / `completed` / `failed` / `cancelled`）。
    pub status: String,
    /// 若正在等待用户口头作答，给出提问 ID 与摘要。
    pub pending_question: Option<FrontBrainPendingQuestion>,
    /// 已收口委派的结论摘要（完成结果或失败原因）；进行中为空。
    pub outcome: Option<String>,
}

/// 语音转写轻量后处理纠错请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrCorrectionRequest {
    /// 云端 ASR 返回的原始转写定稿。
    pub raw_text: String,
    /// 用户热词与当前工作区提取的高频术语。
    pub hot_words: Vec<String>,
    /// 最近数轮对话摘录（用于同音消歧）。
    pub recent_context: Option<String>,
    /// 发起语音会话的客户端渠道（桌面端或移动端 App）。
    pub client_channel: axon_client_identity::ClientChannel,
}

/// 前脑单轮流式请求。
#[derive(Debug, Clone)]
pub struct FrontBrainRequest {
    /// 绑定的主会话 ID。
    pub session_id: String,
    /// 当前会话所在工作区的高频术语（同会话不变，用于同音意图还原且保住前缀缓存）。
    pub workspace_terms: Vec<String>,
    /// 从 `SOUL.md` 抽茧得到的人格提示（静态前缀，用于保住前缀缓存）。
    pub persona_instructions: String,
    /// 当前生效 TTS 模型配置的语气标签清单（静态前缀，留空则不注入语气控制说明）。
    pub tone_tags: Vec<String>,
    /// 上一次换窗压缩留下的交接摘要（进入新窗口起始 checkpoint）。
    pub checkpoint: Option<String>,
    /// 当前窗口内单调追加的近期语音对话历史。
    pub history: Vec<FrontBrainMessage>,
    /// 当前会话已发起的主会话异步委派快照（按动态尾部注入，不污染 `system` 前缀）。
    pub active_handoffs: Vec<FrontBrainHandoffSnapshot>,
    /// 窗口接近预算上限时的动态预警提示（按动态尾部注入，不污染 `system` 前缀）。
    pub budget_warning: Option<String>,
    /// 本轮用户语音识别定稿（或系统事件播报请求）。
    pub user_utterance: String,
    /// 发起语音会话的客户端渠道（桌面端或移动端 App）。
    pub client_channel: axon_client_identity::ClientChannel,
    /// 本轮取消标志：置 `true` 后应尽快中止流式生成（仅取消当前前脑与朗读，不影响主会话委派）。
    pub cancel: Arc<AtomicBool>,
}

/// 前脑单轮流式输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainTurnOutput {
    /// 聚合后的可朗读回复全文。
    pub spoken_text: String,
    /// 本轮触发的调度工具调用（最多一组 5 个固定前脑工具）。
    pub tool_calls: Vec<FrontBrainToolCall>,
    /// 实际使用的模型标识。
    pub model_used: String,
    /// 首字延迟（毫秒）；未观测到增量文本时为 `None`。
    pub ttft_ms: Option<u64>,
}

/// 前脑调度工具定义（轻量 JSON Schema 契约）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainToolSpec {
    /// 工具唯一名称。
    pub name: &'static str,
    /// 工具职责说明。
    pub description: &'static str,
    /// JSON Schema 参数定义。
    pub parameters: serde_json::Value,
}

/// 语音前脑端口：负责超低延迟流式响应、轻量委派调度与连接/前缀预热。
pub trait VoiceFrontBrain: Send + Sync {
    /// 当前是否具备可用的前台模型（`[voice].front_model` 或回退默认模型）与有效凭据。
    fn is_available(&self) -> bool;

    /// 预热前脑模型连接与静态前缀（守护进程启动、配置变更或语音 `arming` 时调用，失败静默忽略）。
    fn prewarm(&self, _persona_instructions: &str, _tone_tags: &[String]) {}

    /// 按请求方入口渠道预热前脑连接（未覆盖时回落默认预热实现）。
    fn prewarm_for_channel(
        &self,
        _client_channel: axon_client_identity::ClientChannel,
        persona_instructions: &str,
        tone_tags: &[String],
    ) {
        self.prewarm(persona_instructions, tone_tags);
    }

    /// 对 ASR 定稿文本做轻量同音错字与中英术语纠偏；失败或未启用时返回 `None` 沿用原文。
    fn correct_asr_transcript(&self, _request: AsrCorrectionRequest) -> Option<String> {
        None
    }

    /// 流式执行单轮前脑推理，通过 `on_delta` 增量回调可朗读文本片段。
    fn stream_turn(
        &self,
        request: FrontBrainRequest,
        on_delta: Box<dyn FnMut(&str) + Send>,
    ) -> Result<FrontBrainTurnOutput, String>;
}

/// 语音前脑对主会话的受控干预端口（中止运行中委派回合 / 投递口头问答）。
pub trait VoiceSessionControl: Send + Sync {
    /// 仅在用户明确要求停止刚才委派的处理时调用，中止指定会话中正在运行的主会话 `Agent Run`。
    fn cancel_active_turn(&self, session_id: &str) -> Result<bool, String>;

    /// 将用户的口头回答提交给指定会话中等待作答的 `ask_user_question` 工具。
    fn answer_question(
        &self,
        session_id: &str,
        call_id: Option<&str>,
        answer_text: &str,
    ) -> Result<String, String>;
}

/// 返回语音前脑固定的 5 个轻量委派与换窗工具契约（仅限前脑可见）。
#[must_use]
pub fn front_brain_tools() -> Vec<FrontBrainToolSpec> {
    vec![
        FrontBrainToolSpec {
            name: TOOL_HANDOFF_TO_AGENT,
            description: "直接启动完整执行能力来处理需要读写文件、执行命令、检索代码、联网查询、访问记忆或外部工具以及深入推理的事项。遇到这类用户需求应立即调用，无需先征求用户同意，也不要向用户提及调用或委派过程。",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "instruction": {
                        "type": "string",
                        "description": "清晰、完整的委派事项说明与要求。"
                    },
                    "urgency": {
                        "type": "string",
                        "enum": ["normal", "high"],
                        "description": "委派处理紧急程度，默认 normal。"
                    }
                },
                "required": ["instruction"],
                "additionalProperties": false
            }),
        },
        FrontBrainToolSpec {
            name: TOOL_QUERY_HANDOFF,
            description: "查询当前正在处理或近期事项的最新进度与待确认问题（仅内部查询，对用户用自然口语说明具体事项进度）。",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "handoff_id": {
                        "type": "string",
                        "description": "要查询的委派 ID（如 handoff-1）；省略时返回最近委派汇总。"
                    }
                },
                "additionalProperties": false
            }),
        },
        FrontBrainToolSpec {
            name: TOOL_CANCEL_HANDOFF,
            description: "仅当用户明确要求取消、停掉或中止当前正在处理的事项时调用。",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "handoff_id": {
                        "type": "string",
                        "description": "要取消的委派 ID；省略时针对当前运行中的委派。"
                    },
                    "reason": {
                        "type": "string",
                        "description": "用户的取消原因简述。"
                    }
                },
                "additionalProperties": false
            }),
        },
        FrontBrainToolSpec {
            name: TOOL_ANSWER_QUESTION,
            description: "当正在处理的事项等待用户确认且用户已口头答复时，提交用户的回答以继续处理。",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "call_id": {
                        "type": "string",
                        "description": "待回答的提问 callId；省略时自动匹配当前会话最近一条待作答提问。"
                    },
                    "answer": {
                        "type": "string",
                        "description": "用户的清晰回答内容或所选选项。"
                    }
                },
                "required": ["answer"],
                "additionalProperties": false
            }),
        },
        FrontBrainToolSpec {
            name: TOOL_COMPACT_CONTEXT,
            description: "当前语音对话较长或收到窗口预算预警（payload-budget-gate）时，静默把此前关键事实、用户偏好与未结约定整理为简短摘要以开启新窗口；不影响正在处理的事项，也不要向用户提及整理或换窗。",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "summary": {
                        "type": "string",
                        "description": "提炼出的关键事实、用户偏好与未结事项简短摘要（纯文本，适于新窗口继续口语沟通）。"
                    },
                    "reason": {
                        "type": "string",
                        "description": "可选。触发换窗压缩的简要原因。"
                    }
                },
                "required": ["summary"],
                "additionalProperties": false
            }),
        },
    ]
}

/// 组装纯静态语音前脑 `system` 前缀：委托 `axon_prompts` 统一模板渲染。
///
/// 严禁把每轮变化的委派列表、时间或预算水位拼入此返回值，以保住前缀缓存命中率。
#[must_use]
pub fn build_front_brain_system_prompt(persona_instructions: &str) -> String {
    render_voice_front_brain_system_prompt(persona_instructions)
}

/// 组装带当前 TTS 语气标签说明的静态语音前脑 `system` 前缀。
#[must_use]
pub fn build_front_brain_system_prompt_with_tone_tags(
    persona_instructions: &str,
    tone_tags: &[String],
) -> String {
    render_voice_front_brain_system_prompt_with_tone_tags(persona_instructions, tone_tags)
}

/// 组装语音转写轻量纠错器系统提示词：委托 `axon_prompts` 统一模板渲染。
#[must_use]
pub fn build_asr_correction_system_prompt() -> String {
    render_voice_asr_correction_system_prompt()
}

/// 将当前绑定的主会话标识渲染为尾部动态注入上下文，供前脑感知且不破坏静态前缀缓存。
#[must_use]
pub fn format_front_brain_session_context(session_id: &str) -> Option<String> {
    render_voice_front_brain_session_context(session_id)
}

/// 将当前绑定的主会话标识与工作区高频术语渲染为同会话不变的上下文片段。
#[must_use]
pub fn format_front_brain_session_context_with_terms(
    session_id: &str,
    terms: &[String],
) -> Option<String> {
    render_voice_front_brain_session_context_with_terms(session_id, terms)
}

/// 将实时主会话委派快照委托 `axon_prompts` 格式化为尾部动态注入片段（`cache_excluded`）。
#[must_use]
pub fn format_front_brain_handoff_snapshot(
    active_handoffs: &[FrontBrainHandoffSnapshot],
) -> Option<String> {
    let items: Vec<VoiceHandoffSnapshotItem<'_>> = active_handoffs
        .iter()
        .map(|entry| VoiceHandoffSnapshotItem {
            handoff_id: &entry.handoff_id,
            status: &entry.status,
            instruction: &entry.instruction,
            pending_question: entry
                .pending_question
                .as_ref()
                .map(|question| (question.call_id.as_str(), question.summary.as_str())),
            outcome: entry.outcome.as_deref(),
        })
        .collect();
    render_voice_front_brain_handoff_snapshot(&items)
}

/// 语音前脑的单调追加窗口历史：窗口内只追加不删头（保前缀缓存），超水位预警或兜底换窗。
#[derive(Debug, Clone, Default)]
pub struct FrontBrainHistory {
    checkpoint: Option<String>,
    pairs: Vec<(FrontBrainMessage, FrontBrainMessage)>,
    #[cfg_attr(not(test), allow(dead_code))]
    window_id: u32,
}

impl FrontBrainHistory {
    /// 创建空窗口历史。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回当前窗口携带的上一窗交接摘要。
    #[must_use]
    pub fn checkpoint(&self) -> Option<&str> {
        self.checkpoint.as_deref()
    }

    /// 返回当前记忆窗口编号（从 0 起算，每次换窗递增）。
    #[cfg(test)]
    #[must_use]
    pub const fn window_id(&self) -> u32 {
        self.window_id
    }

    /// 估算当前窗口历史（含 checkpoint）占用的 token 数，复用 `axon_agent_runtime` 口径。
    #[must_use]
    pub fn estimated_tokens(&self) -> u64 {
        let mut messages = Vec::with_capacity(self.pairs.len() * 2 + 1);
        if let Some(summary) = self.checkpoint.as_deref() {
            messages.push(AgentModelMessage::conversation_checkpoint(summary));
        }
        for (user_msg, assistant_msg) in &self.pairs {
            messages.push(AgentModelMessage::text("user", &user_msg.content));
            messages.push(AgentModelMessage::text("assistant", &assistant_msg.content));
        }
        estimated_history_tokens(&messages)
    }

    /// 达到软预警水位时通过 `axon_prompts` 生成尾部提示，引导主动调用 `compact_context` 换窗。
    #[must_use]
    pub fn budget_warning(&self) -> Option<String> {
        let pairs = self.pairs.len();
        let tokens = self.estimated_tokens();
        if pairs < FRONT_BRAIN_WARN_PAIRS && tokens < FRONT_BRAIN_WARN_TOKENS {
            return None;
        }
        Some(render_voice_front_brain_budget_warning(pairs, tokens))
    }

    /// 由前脑显式调用 `compact_context` 触发的平滑换窗：清空当前窗口消息并更新交接摘要。
    pub fn compact_with_summary(&mut self, summary: &str) -> bool {
        let bounded = truncate_chars(summary.trim(), MAX_CHECKPOINT_CHARS);
        if bounded.is_empty() {
            return false;
        }
        self.checkpoint = Some(bounded);
        self.pairs.clear();
        self.window_id = self.window_id.saturating_add(1);
        true
    }

    /// 窗口内严格追加一轮对话（不删头部消息，保持前缀缓存完全不变）；
    /// 若越过硬上限则触发一次确定性兜底换窗并返回 `true`。
    pub fn push_turn(&mut self, user_utterance: &str, assistant_reply: &str) -> bool {
        let user_text = user_utterance.trim();
        let assistant_text = assistant_reply.trim();
        if user_text.is_empty() && assistant_text.is_empty() {
            return false;
        }
        self.pairs.push((
            FrontBrainMessage::user(user_text),
            FrontBrainMessage::assistant(assistant_text),
        ));
        if self.pairs.len() >= FRONT_BRAIN_HARD_PAIRS
            || self.estimated_tokens() >= FRONT_BRAIN_HARD_TOKENS
        {
            self.fallback_rollover();
            return true;
        }
        false
    }

    /// 最近若干轮对话的单行摘录（含上一窗交接摘要），供委派主会话时带上用户说过的前提与偏好。
    #[must_use]
    pub fn recent_context(&self, max_pairs: usize) -> Option<String> {
        let mut lines = Vec::new();
        if let Some(summary) = self
            .checkpoint
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            lines.push(format!("- 更早的对话摘要：{summary}"));
        }
        let skip = self.pairs.len().saturating_sub(max_pairs);
        for (user_msg, assistant_msg) in self.pairs.iter().skip(skip) {
            let user = truncate_chars(user_msg.content.trim(), FALLBACK_SNIPPET_CHARS);
            let assistant = truncate_chars(assistant_msg.content.trim(), FALLBACK_SNIPPET_CHARS);
            lines.push(format!("- 用户：{user} | 助手：{assistant}"));
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// 导出按时间顺序排列的当前窗口对话消息列表（不含 checkpoint）。
    #[must_use]
    pub fn messages(&self) -> Vec<FrontBrainMessage> {
        let mut out = Vec::with_capacity(self.pairs.len() * 2);
        for (user_msg, assistant_msg) in &self.pairs {
            out.push(user_msg.clone());
            out.push(assistant_msg.clone());
        }
        out
    }

    fn fallback_rollover(&mut self) {
        if self.pairs.len() <= FRONT_BRAIN_FALLBACK_KEEP_PAIRS {
            return;
        }
        let split_at = self.pairs.len() - FRONT_BRAIN_FALLBACK_KEEP_PAIRS;
        let drained: Vec<_> = self.pairs.drain(..split_at).collect();
        let mut digest = String::new();
        if let Some(prev) = self.checkpoint.as_deref()
            && !prev.trim().is_empty()
        {
            digest.push_str(prev.trim());
            digest.push('\n');
        }
        for (user_msg, assistant_msg) in drained {
            let u = truncate_chars(user_msg.content.trim(), FALLBACK_SNIPPET_CHARS);
            let a = truncate_chars(assistant_msg.content.trim(), FALLBACK_SNIPPET_CHARS);
            digest.push_str(&format!("- 用户：{u} | 助手：{a}\n"));
        }
        self.checkpoint = Some(truncate_chars(digest.trim(), MAX_CHECKPOINT_CHARS));
        self.window_id = self.window_id.saturating_add(1);
    }
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    let count = value.chars().count();
    if count <= max_chars {
        return value.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = value.chars().take(keep).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_brain_tools_contains_exact_five_exclusive_tools() {
        let tools = front_brain_tools();
        let names: Vec<&str> = tools.iter().map(|tool| tool.name).collect();
        assert_eq!(
            names,
            vec![
                TOOL_HANDOFF_TO_AGENT,
                TOOL_QUERY_HANDOFF,
                TOOL_CANCEL_HANDOFF,
                TOOL_ANSWER_QUESTION,
                TOOL_COMPACT_CONTEXT,
            ]
        );
        for tool in tools {
            assert_eq!(tool.parameters["type"], "object");
        }
    }

    #[test]
    fn build_system_prompt_is_static_while_handoff_snapshot_formats_for_tail() {
        let handoffs = vec![FrontBrainHandoffSnapshot {
            handoff_id: "handoff-1".to_owned(),
            interaction_id: "int-1".to_owned(),
            instruction: "修复构建配置".to_owned(),
            status: "waiting_question".to_owned(),
            pending_question: Some(FrontBrainPendingQuestion {
                call_id: "call-9".to_owned(),
                summary: "是否覆盖旧配置".to_owned(),
            }),
            outcome: None,
        }];
        let prompt_a = build_front_brain_system_prompt("我是精简干练的技术搭档。");
        let prompt_b = build_front_brain_system_prompt("我是精简干练的技术搭档。");
        assert_eq!(prompt_a, prompt_b);
        assert!(prompt_a.contains("我是精简干练的技术搭档。"));
        assert!(prompt_a.contains(TOOL_COMPACT_CONTEXT));
        assert!(!prompt_a.contains("handoff-1"));

        assert!(format_front_brain_handoff_snapshot(&[]).is_none());
        let snapshot =
            format_front_brain_handoff_snapshot(&handoffs).expect("非空委派应生成尾部快照");
        assert!(snapshot.contains("[handoff-1]"));
        assert!(snapshot.contains("callId=call-9"));
        assert!(snapshot.contains("是否覆盖旧配置"));
    }

    #[test]
    fn front_brain_history_stays_append_only_before_rollover_and_compacts_cleanly() {
        let mut history = FrontBrainHistory::new();
        for index in 0..12 {
            assert!(!history.push_turn(&format!("问题 {index}"), &format!("回答 {index}")));
        }
        let messages = history.messages();
        assert_eq!(messages.len(), 24);
        assert_eq!(messages[0].content, "问题 0");
        assert!(history.budget_warning().is_none());

        for index in 12..FRONT_BRAIN_WARN_PAIRS {
            assert!(!history.push_turn(&format!("问题 {index}"), &format!("回答 {index}")));
        }
        assert_eq!(history.messages()[0].content, "问题 0");
        assert!(
            history
                .budget_warning()
                .is_some_and(|w| w.contains(TOOL_COMPACT_CONTEXT))
        );

        assert!(history.compact_with_summary("已确认使用中文短句播报，正在等待单测结果。"));
        assert_eq!(history.window_id(), 1);
        assert_eq!(
            history.checkpoint(),
            Some("已确认使用中文短句播报，正在等待单测结果。")
        );
        assert!(history.messages().is_empty());
        assert!(history.budget_warning().is_none());
    }

    #[test]
    fn front_brain_history_triggers_fallback_rollover_at_hard_limit() {
        let mut history = FrontBrainHistory::new();
        let mut rolled_over = false;
        for index in 0..FRONT_BRAIN_HARD_PAIRS {
            rolled_over |= history.push_turn(&format!("问 {index}"), &format!("答 {index}"));
        }
        assert!(rolled_over);
        assert_eq!(history.window_id(), 1);
        assert!(history.checkpoint().is_some());
        assert_eq!(
            history.messages().len(),
            FRONT_BRAIN_FALLBACK_KEEP_PAIRS * 2
        );
        assert_eq!(
            history.messages()[0].content,
            format!(
                "问 {}",
                FRONT_BRAIN_HARD_PAIRS - FRONT_BRAIN_FALLBACK_KEEP_PAIRS
            )
        );
    }

    #[test]
    fn recent_context_returns_latest_pairs_and_handoff_context_renders() {
        let mut history = FrontBrainHistory::new();
        assert!(history.recent_context(4).is_none());
        history.push_turn("第一句", "第一答");
        history.push_turn("第二句", "第二答");
        history.push_turn("第三句", "第三答");
        let recent = history.recent_context(2).expect("应输出最近两轮");
        assert!(!recent.contains("第一句"));
        assert!(recent.contains("第二句"));
        assert!(recent.contains("第三答"));
        let wrapped = axon_prompts::render_voice_handoff_content("去跑单测", &recent);
        assert!(wrapped.contains("第二句"));
        assert!(wrapped.contains("去跑单测"));
    }

    #[test]
    fn handoff_snapshot_renders_outcome_when_present() {
        let handoffs = vec![FrontBrainHandoffSnapshot {
            handoff_id: "handoff-2".to_owned(),
            interaction_id: "int-2".to_owned(),
            instruction: "检查日志".to_owned(),
            status: "completed".to_owned(),
            pending_question: None,
            outcome: Some("未发现错误日志".to_owned()),
        }];
        let snapshot = format_front_brain_handoff_snapshot(&handoffs).expect("完成快照应包含结论");
        assert!(snapshot.contains("handoff-2"));
        assert!(snapshot.contains("未发现错误日志"));
    }
}
