//! CLI 侧语音前脑与会话控制适配器：实现 `axon_daemon` 定义的 [`VoiceFrontBrain`] 与 [`VoiceSessionControl`]。
//!
//! 模型解析遵循：优先 `[voice].front_model`，未配置时自动回退到 `agent.default_model`
//! （并注入静态人格前缀与无/低思考强度，只注入 5 个前脑专属工具），仍不可用时由网关回退 M3 直投。
//! 前脑请求严格遵守「静态 system 前缀 -> 可选换窗摘要 -> 单调追加对话历史 -> 尾部动态快照与预算预警」，
//! 同时复用 `axon_provider_transport::agent_run_prewarm_provider_transport` 完成连接/会话链预热。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axon_agent_runtime::{
    AgentModelMessage, AgentModelToolCallMetadata, AgentRunProviderTransportInput,
    AgentRuntimeNoteKind, ModelToolDefinition, ProviderStreamProtocol,
    ProviderStreamingHttpRequestInput, ProviderStreamingHttpRequestRuntime,
    ProviderStreamingTransportInput, ProviderStreamingTransportRuntime, ProviderToolCall,
    RunCancelToken, agent_run_provider_streaming_transport_input, model_routing_key,
    select_default_run_model_from_config,
};
use axon_client_identity::ClientChannel;
use axon_config::{AxonConfig, ConfigLoader, REASONING_EFFORT_NONE, ThinkingOffWire};
use axon_daemon::{
    AsrCorrectionRequest, FrontBrainHandoffSnapshot, FrontBrainMessage, FrontBrainRequest,
    FrontBrainRole, FrontBrainToolCall, FrontBrainToolSpec, FrontBrainTurnOutput, VoiceFrontBrain,
    VoiceSessionControl, build_front_brain_system_prompt_with_tone_tags,
    format_front_brain_handoff_snapshot, format_front_brain_session_context_with_terms,
    front_brain_tools,
};
use axon_domain::{ToolCallInput, ToolInputFormat, UserQuestionItem};
use axon_provider_transport::{
    AgentRunProviderPrewarmInput, AgentRunProviderRequestInput, AgentRunProviderTransportSession,
    agent_run_prewarm_provider_transport, agent_run_send_provider_request,
};
use axon_session::UserQuestionStore;
use sha2::{Digest, Sha256};

use crate::run_commands::run_model_routing::{
    ChannelBalancedModel, select_channel_balanced_model_by_name,
    select_channel_balanced_model_for_selection,
};
use crate::run_commands::run_steer::ActivePrimaryTurnRegistry;
use crate::user_question::UserQuestionAnswerService;

#[path = "voice_front_brain_correction.rs"]
mod correction;
#[path = "voice_front_brain_memory.rs"]
mod memory_recall;
#[path = "voice_front_brain_question.rs"]
mod question;
use question::{map_spoken_answer_to_items, resolve_target_question};

/// 前脑流式推理超时（仅处理轻对话与 5 个调度/换窗工具）。
const FRONT_BRAIN_TIMEOUT: Duration = Duration::from_secs(60);
/// 前脑连接与静态前缀预热超时上限。
const FRONT_BRAIN_PREWARM_TIMEOUT: Duration = Duration::from_secs(5);
/// 同一模型与静态前缀组合的预热冷却期，避免短时间内重复握手。
const FRONT_BRAIN_PREWARM_COOLDOWN: Duration = Duration::from_secs(25);
/// 取消令牌桥接轮询间隔。
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// 基于 Axon 多协议 Provider 运行时的语音前脑实现。
pub(crate) struct CliVoiceFrontBrain {
    config_path: PathBuf,
    config: RwLock<AxonConfig>,
    last_prewarm: Mutex<Option<(String, Instant)>>,
}

impl CliVoiceFrontBrain {
    /// 使用初始配置与配置文件路径创建前脑实例。
    #[must_use]
    pub(crate) fn new(config_path: PathBuf, initial_config: AxonConfig) -> Self {
        Self {
            config_path,
            config: RwLock::new(initial_config),
            last_prewarm: Mutex::new(None),
        }
    }

    /// 配置或凭据变更后重新加载内存配置快照，并清空预热冷却标记以便立刻重暖。
    pub(crate) fn reload(&self) {
        if let Ok(loaded) = ConfigLoader::load_from_path(&self.config_path) {
            *self
                .config
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = loaded.config;
            *self
                .last_prewarm
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
    }

    fn current_config(&self) -> AxonConfig {
        self.config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl VoiceFrontBrain for CliVoiceFrontBrain {
    fn is_available(&self) -> bool {
        let config = self.current_config();
        let Ok(balanced) = resolve_front_model(&config, "voice-probe", unix_now_ms()) else {
            return false;
        };
        ProviderStreamProtocol::from_code(&balanced.provider.protocol).is_ok()
            && provider_has_front_brain_credential(&balanced.provider)
    }

    fn correct_asr_transcript(&self, request: AsrCorrectionRequest) -> Option<String> {
        let config = self.current_config();
        correction::run_asr_correction(&config, request)
    }

    fn prewarm(&self, persona_instructions: &str, tone_tags: &[String]) {
        self.prewarm_for_channel(ClientChannel::Desktop, persona_instructions, tone_tags);
    }

    fn prewarm_for_channel(
        &self,
        client_channel: ClientChannel,
        persona_instructions: &str,
        tone_tags: &[String],
    ) {
        let config = self.current_config();
        let Ok(balanced) = resolve_front_model(&config, "voice-prewarm", unix_now_ms()) else {
            return;
        };
        let static_system =
            build_front_brain_system_prompt_with_tone_tags(persona_instructions, tone_tags);
        let static_messages = vec![AgentModelMessage::context("system", static_system)];
        let Ok(transport_input) =
            build_front_brain_transport_input(&balanced, static_messages, client_channel)
        else {
            return;
        };

        let prewarm_key = format!(
            "{}|{}|{:?}|{}",
            balanced.provider.name,
            balanced.model.id,
            transport_input.wire_transport,
            transport_input.prompt_cache_plan.stable_prefix_hash
        );
        {
            let guard = self
                .last_prewarm
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((last_key, at)) = guard.as_ref()
                && *last_key == prewarm_key
                && at.elapsed() < FRONT_BRAIN_PREWARM_COOLDOWN
            {
                return;
            }
        }

        let request_input = ProviderStreamingHttpRequestInput {
            provider_name: transport_input.provider_name.clone(),
            capabilities: transport_input.capabilities,
            supports_vision: transport_input.supports_vision,
            protocol: transport_input.protocol,
            base_url: transport_input.base_url.clone(),
            model_id: transport_input.model_id.clone(),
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
        };
        let Ok(request_plan) =
            ProviderStreamingHttpRequestRuntime.plan_with_channel(request_input, client_channel)
        else {
            return;
        };

        let started_at = Instant::now();
        match agent_run_prewarm_provider_transport(AgentRunProviderPrewarmInput {
            protocol: transport_input.protocol,
            wire_transport: transport_input.wire_transport,
            request_plan,
            websocket_url: transport_input.websocket_url,
            enable_request_compression: transport_input.enable_request_compression,
            timeout: FRONT_BRAIN_PREWARM_TIMEOUT,
        }) {
            Ok(effective) => {
                *self
                    .last_prewarm
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some((prewarm_key, Instant::now()));
                axon_logger::debug(&format!(
                    "voice_front_brain_prewarm ok provider={} model={} transport={effective:?} elapsed_ms={}",
                    balanced.provider.name,
                    balanced.model.id,
                    started_at.elapsed().as_millis()
                ));
            }
            Err(error) => axon_logger::debug(&format!(
                "voice_front_brain_prewarm skipped_or_failed provider={} model={} error={error:?}",
                balanced.provider.name, balanced.model.id
            )),
        }
    }

    fn stream_turn(
        &self,
        request: FrontBrainRequest,
        mut on_delta: Box<dyn FnMut(&str) + Send>,
    ) -> Result<FrontBrainTurnOutput, String> {
        if request.cancel.load(Ordering::Acquire) {
            return Err("语音前脑轮次已取消".to_owned());
        }
        let config = self.current_config();
        let now_ms = unix_now_ms();
        let balanced = resolve_front_model(&config, &request.session_id, now_ms)?;
        let model_used = model_routing_key(&balanced.model).to_owned();

        let static_system = build_front_brain_system_prompt_with_tone_tags(
            &request.persona_instructions,
            &request.tone_tags,
        );
        let recalled_memory = memory_recall::recall_for_voice_turn(
            &self.config_path,
            &config,
            &request.user_utterance,
        );
        let mut messages = build_model_messages(
            &static_system,
            &request.session_id,
            &request.workspace_terms,
            request.checkpoint.as_deref(),
            &request.history,
            &request.user_utterance,
            &request.active_handoffs,
            request.budget_warning.as_deref(),
        );
        if let Some(mem) = recalled_memory {
            messages.push(AgentModelMessage::injected_context(
                "user",
                format!("[长期记忆提示]\n{mem}"),
            ));
        }
        let transport_input =
            build_front_brain_transport_input(&balanced, messages, request.client_channel)?;

        let endpoint = transport_input.base_url.clone();
        let wire_transport = transport_input.wire_transport;
        let websocket_url = transport_input.websocket_url.clone();
        let enable_request_compression = transport_input.enable_request_compression;
        let provider_name = balanced.provider.name.clone();
        let logical_session = format!("voice-front:{}", request.session_id);
        let transport_session = AgentRunProviderTransportSession::new(
            &provider_name,
            &logical_session,
            &endpoint,
            wire_transport,
        );

        let cancel_token = RunCancelToken::default();
        let _cancel_guard =
            CancelBridgeGuard::spawn(Arc::clone(&request.cancel), cancel_token.clone());

        let started_at = Instant::now();
        let mut ttft_ms: Option<u64> = None;
        let mut aggregated = String::new();

        let result = ProviderStreamingTransportRuntime
            .run_with_transport(&transport_input, |transport_request| {
                aggregated.clear();
                let mut emitted_visible_delta = false;
                let mut projection = |frame: axon_provider_transport::AgentRunStreamFrame<'_>| {
                    for delta in frame.content_deltas {
                        if delta.content_delta.is_empty() {
                            continue;
                        }
                        if ttft_ms.is_none() {
                            ttft_ms = Some(
                                u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
                            );
                        }
                        emitted_visible_delta = true;
                        aggregated.push_str(&delta.content_delta);
                        on_delta(&delta.content_delta);
                    }
                };
                let outcome = agent_run_send_provider_request(AgentRunProviderRequestInput {
                    wire_transport,
                    logical_session: &logical_session,
                    session: &transport_session,
                    websocket_url: websocket_url.as_deref(),
                    enable_request_compression,
                    transport_request,
                    timeout: FRONT_BRAIN_TIMEOUT,
                    stream_frame_callback: None,
                    stream_progress_callback: None,
                    stream_projection_callback: Some(&mut projection),
                    cancel_token: Some(&cancel_token),
                })
                .outcome;
                if emitted_visible_delta {
                    outcome.with_visible_output()
                } else {
                    outcome
                }
            })
            .map_err(|error| format!("前脑模型请求失败：{error:?}"))?;

        if request.cancel.load(Ordering::Acquire) {
            return Err("语音前脑轮次已取消".to_owned());
        }

        let report = result.report.runner_report;
        emit_missing_stream_tail(&mut aggregated, &report.content, &mut *on_delta);
        let spoken_text = select_front_spoken_text(aggregated, report.content);
        let tool_calls = report
            .tool_calls
            .into_iter()
            .map(convert_tool_call)
            .collect();

        Ok(FrontBrainTurnOutput {
            spoken_text,
            tool_calls,
            model_used,
            ttft_ms,
        })
    }
}

/// provider 的完成报告是整轮可见文本的权威聚合；流式增量只用于边收边播。
/// 若只依赖增量，末段未进入 delta 或增量只覆盖不可朗读片段时，时间线有字却没有可播正文。
fn select_front_spoken_text(aggregated: String, report_content: String) -> String {
    if report_content.trim().is_empty() {
        aggregated
    } else {
        report_content
    }
}

/// 完成报告多出流式增量未覆盖的末段时，把末段补发回增量通道。
///
/// 这样时间线与 TTS 都按正常增量路径收口，避免文字已完整显示、末段却始终没有声音。
fn emit_missing_stream_tail(
    aggregated: &mut String,
    report_content: &str,
    on_delta: &mut dyn FnMut(&str),
) {
    if let Some(tail) = report_content
        .strip_prefix(aggregated.as_str())
        .filter(|tail| !tail.trim().is_empty())
    {
        aggregated.push_str(tail);
        on_delta(tail);
    }
}

/// 预热与真实轮次共用同一套传输与 `prompt_cache_plan` 装配，保证前缀锚点、工具表与思考强度一致。
pub(crate) fn build_front_brain_transport_input(
    balanced: &ChannelBalancedModel,
    messages: Vec<AgentModelMessage>,
    client_channel: ClientChannel,
) -> Result<ProviderStreamingTransportInput, String> {
    let protocol = ProviderStreamProtocol::from_code(&balanced.provider.protocol)
        .map_err(|error| format!("前脑模型协议不受支持：{error:?}"))?;
    let model_tools = build_model_tools(&front_brain_tools());
    let reasoning_effort = front_brain_reasoning_effort(protocol, balanced.model.thinking_off_wire);
    let mut transport_input =
        agent_run_provider_streaming_transport_input::<()>(AgentRunProviderTransportInput {
            client_channel,
            model: &balanced.model,
            provider: &balanced.provider,
            messages,
            model_tools,
            context_section_count: 1,
            reasoning_effort,
            structured_output: None,
        })
        .map_err(|error| format!("构建前脑传输输入失败：{}", error.message))?;
    transport_input.reasoning_summary = None;
    Ok(transport_input)
}

/// CLI 侧语音会话控制实现：衔接主 turn 取消注册表与用户问答服务。
pub(crate) struct CliVoiceSessionControl {
    active_primary_turns: ActivePrimaryTurnRegistry,
    question_store: Arc<dyn UserQuestionStore>,
    answer_service: UserQuestionAnswerService,
}

impl CliVoiceSessionControl {
    /// 使用共享注册表与问答服务构建控制器。
    #[must_use]
    pub(crate) fn new(
        active_primary_turns: ActivePrimaryTurnRegistry,
        question_store: Arc<dyn UserQuestionStore>,
        answer_service: UserQuestionAnswerService,
    ) -> Self {
        Self {
            active_primary_turns,
            question_store,
            answer_service,
        }
    }
}

impl VoiceSessionControl for CliVoiceSessionControl {
    fn cancel_active_turn(&self, session_id: &str) -> Result<bool, String> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Err("会话标识不能为空".to_owned());
        }
        let affinity_key = ActivePrimaryTurnRegistry::affinity_key(session_id);
        let interrupted = self
            .active_primary_turns
            .interrupt_for_user(&affinity_key)?;
        Ok(interrupted.is_some())
    }

    fn answer_question(
        &self,
        session_id: &str,
        call_id: Option<&str>,
        answer_text: &str,
    ) -> Result<String, String> {
        let session_id = session_id.trim();
        let answer_text = answer_text.trim();
        if session_id.is_empty() {
            return Err("会话标识不能为空".to_owned());
        }
        if answer_text.is_empty() {
            return Err("口头作答内容不能为空".to_owned());
        }
        let record = resolve_target_question(&*self.question_store, session_id, call_id)?;
        let questions: Vec<UserQuestionItem> = serde_json::from_str(&record.questions_json)
            .map_err(|error| format!("解析待作答问题失败：{error}"))?;
        let answers = map_spoken_answer_to_items(&questions, answer_text)?;
        let settled = self
            .answer_service
            .submit_answer(session_id, &record.tool_call_id, answers, "voice")
            .map_err(|error| error.to_string())?;
        Ok(settled.tool_call_id)
    }
}

/// 解析前脑模型：`[voice].front_model` 优先，未配置时回退到 `agent.default_model`。
pub(crate) fn resolve_front_model(
    config: &AxonConfig,
    session_id: &str,
    now_ms: u64,
) -> Result<ChannelBalancedModel, String> {
    if let Some(front) = config.voice.normalized_front_model() {
        return select_channel_balanced_model_by_name(config, front, session_id, 0, now_ms);
    }
    let default_name = config.agent.default_model.trim();
    if !default_name.is_empty() {
        return select_channel_balanced_model_by_name(config, default_name, session_id, 0, now_ms);
    }
    let selection = select_default_run_model_from_config(config)?;
    let selected = config
        .models
        .get(selection.config_index)
        .filter(|model| !model.supports_embedding)
        .ok_or_else(|| "默认模型不可用于语音前脑".to_owned())?;
    select_channel_balanced_model_for_selection(config, selected, session_id, 0, now_ms)
}

/// 按协议与关闭思考写法给出前脑思考强度：`thinking_type` 或 OpenAI 家族统一请求 `"none"`。
pub(crate) fn front_brain_reasoning_effort(
    protocol: ProviderStreamProtocol,
    thinking_off: ThinkingOffWire,
) -> Option<String> {
    if thinking_off == ThinkingOffWire::ThinkingType {
        return Some(REASONING_EFFORT_NONE.to_owned());
    }
    match protocol {
        ProviderStreamProtocol::OpenAiResponses | ProviderStreamProtocol::OpenAiCompatible => {
            Some(REASONING_EFFORT_NONE.to_owned())
        }
        ProviderStreamProtocol::AnthropicMessages => None,
    }
}

/// 按前缀缓存友好顺序组装前脑模型消息：
/// 1. 纯静态 `system`（人格 + 固定规则）；
/// 2. 当前绑定会话上下文（紧跟 `system`，不进 `system` 且同会话多轮前缀单调不变，供 Responses WS `strip_prefix` 增量续链）；
/// 3. 可选 `ConversationCheckpoint`（换窗后的窗口接续摘要）；
/// 4. 当前窗口单调追加的对话历史；
/// 5. 本轮用户语音输入；
/// 6. 尾部 `cache_excluded` 动态主会话异步委派快照；
/// 7. 尾部 `cache_excluded` 窗口预算预警注记。
pub(crate) fn build_model_messages(
    static_system_prompt: &str,
    session_id: &str,
    workspace_terms: &[String],
    checkpoint: Option<&str>,
    history: &[FrontBrainMessage],
    user_utterance: &str,
    active_handoffs: &[FrontBrainHandoffSnapshot],
    budget_warning: Option<&str>,
) -> Vec<AgentModelMessage> {
    let mut messages = Vec::with_capacity(history.len() + 6);
    messages.push(AgentModelMessage::context("system", static_system_prompt));
    if let Some(session_ctx) =
        format_front_brain_session_context_with_terms(session_id, workspace_terms)
    {
        messages.push(AgentModelMessage::injected_context("user", session_ctx));
    }
    if let Some(summary) = checkpoint.map(str::trim).filter(|value| !value.is_empty()) {
        messages.push(AgentModelMessage::conversation_checkpoint(summary));
    }
    for item in history {
        match item.role {
            FrontBrainRole::User => messages.push(AgentModelMessage::text("user", &item.content)),
            FrontBrainRole::Assistant => {
                let mut msg = AgentModelMessage::text("assistant", &item.content);
                if !item.tool_calls.is_empty() {
                    let calls = item
                        .tool_calls
                        .iter()
                        .map(|call| AgentModelToolCallMetadata {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            input: ToolCallInput::Json(call.arguments.clone()),
                        })
                        .collect();
                    msg = msg.with_tool_calls(calls);
                }
                messages.push(msg);
            }
            FrontBrainRole::Tool => {
                let call_id = item.tool_call_id.as_deref().unwrap_or("call-unknown");
                messages.push(AgentModelMessage::tool_result(call_id, &item.content, true));
            }
        }
    }
    messages.push(AgentModelMessage::text("user", user_utterance));
    if let Some(snapshot) = format_front_brain_handoff_snapshot(active_handoffs) {
        messages.push(AgentModelMessage::injected_context("user", snapshot));
    }
    if let Some(warning) = budget_warning
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        messages.push(AgentModelMessage::runtime_note(
            AgentRuntimeNoteKind::PayloadBudgetGate,
            warning,
        ));
    }
    messages
}

fn build_model_tools(specs: &[FrontBrainToolSpec]) -> Vec<ModelToolDefinition> {
    specs
        .iter()
        .map(|spec| {
            let mut hasher = Sha256::new();
            hasher.update(spec.name.as_bytes());
            hasher.update(spec.parameters.to_string().as_bytes());
            let schema_hash = hex::encode(hasher.finalize());
            ModelToolDefinition {
                qualified_name: spec.name.to_owned(),
                description: spec.description.to_owned(),
                schema_hash,
                input_schema: spec.parameters.clone(),
                input_format: ToolInputFormat::JsonSchema,
            }
        })
        .collect()
}

fn convert_tool_call(call: ProviderToolCall) -> FrontBrainToolCall {
    let arguments = match call.input {
        ToolCallInput::Json(value) => value,
        ToolCallInput::Text(raw) => {
            serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({ "raw": raw }))
        }
    };
    FrontBrainToolCall {
        id: call.id,
        name: call.name,
        arguments,
    }
}

fn provider_has_front_brain_credential(provider: &axon_config::ProviderConfig) -> bool {
    if provider
        .api_key
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        return true;
    }
    if let Some(env_name) = provider
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        return axon_config::provider_credential(env_name)
            .is_some_and(|value| !value.trim().is_empty());
    }
    is_loopback_base_url(&provider.base_url)
}

fn is_loopback_base_url(base_url: &str) -> bool {
    let trimmed = base_url.trim();
    let Some((_, rest)) = trimmed.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(stripped) = host_port.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

/// 把协作取消原子布尔桥接到 `RunCancelToken`，随作用域退出即时唤醒并回收监视线程。
struct CancelBridgeGuard {
    wake: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl CancelBridgeGuard {
    fn spawn(cancel_flag: Arc<AtomicBool>, token: RunCancelToken) -> Self {
        let wake = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let worker_wake = Arc::clone(&wake);
        std::thread::spawn(move || {
            let (lock, cvar) = &*worker_wake;
            let mut finished = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !*finished {
                if cancel_flag.load(Ordering::Acquire) {
                    token.cancel();
                    break;
                }
                let (next, _) = cvar
                    .wait_timeout(finished, CANCEL_POLL_INTERVAL)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                finished = next;
            }
        });
        Self { wake }
    }
}

impl Drop for CancelBridgeGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.wake;
        let mut finished = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *finished = true;
        cvar.notify_all();
    }
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "voice_front_brain_adapter_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "voice_front_brain_adapter_runtime_tests.rs"]
mod runtime_tests;
