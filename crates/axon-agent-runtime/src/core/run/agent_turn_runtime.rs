//! 统一 Agent turn runtime。

use axon_domain::{AxonError, AxonResult, TurnId};

#[cfg(test)]
use crate::ModelToolDefinition;
use crate::runtime_limits::{MAX_IDLE_CONTINUE_ROUNDS, PRE_FINAL_GUARD_MAX_DELAY_ROUNDS};
use crate::{
    AgentModelHistorySnapshot, AgentModelMessage, AgentModelMessageKind, AgentRuntimeNoteKind,
    AgentTurnSteerInput, ProviderStreamingTransportInput, ProviderStreamingTransportOutcome,
    ProviderStreamingTransportReport, ProviderStreamingTransportRequest,
    ProviderStreamingTransportResult, ProviderStreamingTransportRuntime, TokenUsageTelemetry,
    insert_then_compress::{CompressionOutcome, WindowRolloverRuntime},
    project_steer_inputs, provider_streaming_prompt_cache_plan,
};

#[path = "agent_turn_runtime/provider_retry.rs"]
mod provider_retry;
#[path = "agent_turn_runtime/request_window.rs"]
mod request_window;
#[path = "agent_turn_runtime/tool_failure_loop_guard.rs"]
mod tool_failure_loop_guard;
#[path = "agent_turn_runtime/tool_fold_guard.rs"]
mod tool_fold_guard;

#[cfg(test)]
#[path = "agent_turn_runtime/agent_turn_runtime_test_support.rs"]
mod test_support;

use provider_retry::*;
use tool_failure_loop_guard::ToolLoopGuard;
use tool_fold_guard::InTurnToolFoldGuard;

mod turn_id_serde {
    use axon_domain::TurnId;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(value: &TurnId, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u64(value.0)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<TurnId, D::Error>
    where
        D: Deserializer<'de>,
    {
        u64::deserialize(deserializer).map(TurnId)
    }
}

#[path = "agent_turn_runtime/events.rs"]
mod events;
pub use events::{
    AgentTurnEvent, AgentTurnEventKind, agent_turn_event_part_id, agent_turn_provider_retry_part_id,
};

/// 单轮 provider turn 报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTurnIterationReport {
    /// 当前 turn ID。
    pub turn_id: TurnId,
    /// provider transport 报告。
    pub transport_report: ProviderStreamingTransportReport,
}

/// 单轮工具阶段决策。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentTurnToolDecision<TReceipt> {
    /// 工具已执行并生成下一轮消息。
    Continue {
        /// 当前轮工具回执。
        receipts: Vec<TReceipt>,
        /// 继续下一轮所需消息。
        next_messages: Vec<AgentModelMessage>,
    },
    /// 当前轮需要等待外部审批或外部动作。
    AwaitExternal {
        /// 当前轮已记录的工具回执。
        receipts: Vec<TReceipt>,
    },
}

/// 统一 turn runtime 最终报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTurnRuntimeReport<TReceipt> {
    /// 最终内容。
    pub content: String,
    /// HTTP 状态码。
    pub http_status: u16,
    /// token usage。
    pub token_usage: Option<TokenUsageTelemetry>,
    /// 工具回执。
    pub tool_receipts: Vec<TReceipt>,
    /// 按 turn 聚合的 provider 报告。
    pub turn_reports: Vec<AgentTurnIterationReport>,
    /// 统一 runtime 事件。
    pub turn_events: Vec<AgentTurnEvent>,
    /// 本轮任一 provider step 是否被输出 token 上限截断过。
    ///
    /// 一旦某一步被截断就**保持为真**（与 DSH 的粘性语义一致）：后一步即使正常
    /// 结束，也不能把「这一轮曾被预算掐断」这一事实抹掉，否则终态与退出原因
    /// 会随最后一步的运气而漂移。
    pub max_tokens_truncated: bool,
    /// 本轮内已被折叠成单行定位符的工具回执 `call_id` 列表。
    pub folded_tool_call_ids: Vec<String>,
}

/// 当前 turn 在安全边界吸收运行中用户输入的来源。
pub trait AgentTurnSteerSource {
    /// 取出当前已排队输入，保持后续输入通道开启。
    fn drain(&self) -> Vec<AgentTurnSteerInput>;

    /// 原子关闭输入通道并取出最后一批输入。
    fn close_and_drain(&self) -> Vec<AgentTurnSteerInput>;

    /// 当前 turn 需要继续请求 provider 时重新开放输入通道。
    fn reopen(&self);

    /// 最终答复前仍未终态的后台作业数量（合同 §5.1.6 的 pre-final 守卫判据）。
    ///
    /// 默认 0：不承载后台作业的执行面无需感知作业注册表。
    fn pending_background_jobs(&self) -> usize {
        0
    }
}

/// 守卫提醒正文：告知当前仍有后台作业在跑、无需阻塞等待，避免误导模型轮询。
fn pre_final_guard_note(pending_jobs: usize) -> String {
    format!(
        "当前仍有 {pending_jobs} 个后台作业正在运行，无需在此阻塞等待：\
         它们跑完会自动通知（结果会作为一条新消息送到你这里）。\
         如果还有不依赖它们的工作请继续推进；不再需要的作业可用 builtin.job_kill 终止；\
         若当前阶段已可向用户汇报进展，可直接给出最终答复。"
    )
}

/// 统一 Agent turn runtime。
#[derive(Debug, Default, Clone, Copy)]
pub struct AgentTurnRuntime;

fn provider_generated_prefix_len(messages: &[AgentModelMessage]) -> usize {
    messages
        .iter()
        .rposition(|message| {
            message
                .provider_metadata
                .as_ref()
                .and_then(|metadata| metadata.tool_calls.as_ref())
                .is_some()
        })
        .map_or(0, |index| index.saturating_add(1))
}

impl AgentTurnRuntime {
    /// 执行统一 provider turn loop，CLI/UI 只需提供 transport 与工具执行适配。
    ///
    /// `compression` 提供循环内 insert-then-compress 上下文压缩；`None` 表示禁用。
    /// `input.turn_id` 是本轮 loop 首个 turn 的序号（`TurnId(0)` 表示未指定，按 1 起编号）：
    /// failover 会在同一个 run 内重跑整个 loop，每次尝试必须分配到不重叠的起点，由 turn
    /// 序号派生的 part 身份（assistant/reasoning/lifecycle）才不会跨尝试碰撞。
    pub fn run<TTransport, TExecuteTools, TReceipt>(
        &self,
        input: &ProviderStreamingTransportInput,
        mut transport: TTransport,
        mut execute_tools: TExecuteTools,
        steer_source: Option<&dyn AgentTurnSteerSource>,
        mut compression: Option<WindowRolloverRuntime<'_>>,
    ) -> AxonResult<AgentTurnRuntimeReport<TReceipt>>
    where
        TTransport: FnMut(&ProviderStreamingTransportRequest) -> ProviderStreamingTransportOutcome,
        TExecuteTools: FnMut(
            &ProviderStreamingTransportReport,
            &AgentModelHistorySnapshot,
            TurnId,
        ) -> AxonResult<AgentTurnToolDecision<TReceipt>>,
    {
        let mut request_input = input.clone();
        let mut messages = request_input.messages.clone();
        let mut tool_receipts = Vec::new();
        let mut turn_reports = Vec::new();
        let mut turn_events = Vec::new();
        let mut token_usage_total = TokenUsageTelemetry::default();
        let mut current_context_tokens = None;
        let mut provider_accounted_message_count = None;
        let mut previous_cache_shape = None;
        let first_turn_id = input.turn_id.0.max(1);
        let mut turn_index = 0_u32;
        let mut tool_loop_guard = ToolLoopGuard::default();
        let mut history_window_id: Option<String> = None;
        let mut window_changed = false;
        // DSH 口径的溢出恢复（maxOverflowRetries = 1）：上游报上下文溢出时强制换窗，
        // 并且只在窗口真的被替换之后重试一次；替换没发生就放弃重试，直接失败。
        let mut force_rollover = false;
        let mut overflow_retries_used = 0_u32;
        // 溢出放弃重试时要把原始错误一并带出：只给一句「放弃重试」会丢掉上游给的
        // 上下文上限读数（现场排查全靠它）。
        let mut overflow_error_text: Option<String> = None;
        // 模型主动请求换窗（builtin.new_context）每个 turn 只兑现一次。
        // 请求以运行时提示的形式留在历史里，换窗后新窗口仍会看到它；不设上限时，
        // 模型每次迭代都会再次命中同一个请求，于是一轮 turn 内无限换窗（真机实测
        // 两分钟换了 42 个窗口）。第一次兑现后该标记置位，后续只走自动策略。
        let mut requested_rollover_honored = false;
        let mut tool_fold_guard = InTurnToolFoldGuard::default();
        // 估算比率在 turn 内累计样本：每轮用「请求体字节 + Provider 实测输入 token」校准一次，
        // 只用于把「实测锚点之后新增的尾部」折算准，不参与锚点本身的判定。
        let mut estimation_calibration = crate::token_estimator::EstimationCalibration::new();
        // 守卫的独立去重标记：与预算提醒的 `reminder_emitted` 无关，
        // 共享标记会让其中一方被另一方静默吞掉（设计 §6.3）。
        let mut pre_final_guard_emitted = false;
        // 连续空转轮计数：只有「既不收口也不产出动作」的轮次才累加，任何一次真正推进
        // （工具执行、运行中追加被注入）都归零，因此长任务不会因为轮数多而被误判。
        let mut idle_continue_rounds = 0_u32;
        loop {
            turn_index = turn_index
                .checked_add(1)
                .ok_or(AxonError::runtime_failure("AgentTurnRuntime turn 数过大"))?;
            let turn_id = TurnId(
                first_turn_id
                    .saturating_add(u64::from(turn_index))
                    .saturating_sub(1),
            );
            let turn_start_ms = now_ms();
            let mut window_replaced = false;
            let estimated_context_tokens = context_tokens_for_next_request(
                &messages,
                current_context_tokens,
                provider_accounted_message_count,
                &request_input,
                &estimation_calibration,
            );
            if let Some(active) = compression.as_mut() {
                let format = match request_input.protocol {
                    crate::ProviderStreamProtocol::OpenAiResponses => {
                        crate::PromptCacheProviderWireFormat::OpenAiResponses
                    }
                    crate::ProviderStreamProtocol::OpenAiCompatible => {
                        crate::PromptCacheProviderWireFormat::OpenAiCompatibleChat
                    }
                    crate::ProviderStreamProtocol::AnthropicMessages => {
                        crate::PromptCacheProviderWireFormat::AnthropicMessages
                    }
                };
                active.runtime.configure_provider_wire(
                    format,
                    &request_input.model_tools,
                    request_input.supports_vision,
                );
                active.runtime.refresh_rollover_markers(&messages);
                let explicit_rollover = force_rollover
                    || (!requested_rollover_honored
                        && messages.iter().any(|message| {
                            matches!(
                                message.kind,
                                AgentModelMessageKind::RuntimeNote(
                                    AgentRuntimeNoteKind::ContextRolloverRequest
                                )
                            )
                        }));
                /*
                 * 自动换窗以 Provider 实测为基准，只把「实测之后新增、还没被它覆盖」的那段
                 * 估算加回去；首迭代还没有实测时不做判断，先发一次请求拿读数。
                 *
                 * 全量估算按可见 item 的 UTF-8 字节 / 4 折算，与真实 tokenizer 可能相差
                 * 数倍：拿它拍板会在上下文还很宽裕时反复重建窗口（真机：Provider 实测
                 * 188K、触发线 800K，却按全量估算判成超线）。但也不能只看实测：provider
                 * 读数对应的是上一次请求，本轮新增的工具输出还没被它覆盖，漏掉这段会在
                 * 真正快溢出时不换窗，而 ContextOverflow 不会被重试或压缩，只会直接失败。
                 */
                // 判定以 Provider 实测为准：`estimated_context_tokens` 在拿到实测时是
                // 「实测 + 本轮尾部估算」，没有实测时才是本地全量估算。用 `.and()` 保证
                // 只在真有锚点时判定，避免仅凭估算误换窗（真机教训：实测 188K、触发线
                // 800K，却被全量估算判成超线，反复重建窗口）。
                // 锚点能一直存在，是因为折叠只按净节省量下调它、从不清空。
                let mut compression_reading =
                    current_context_tokens.and(estimated_context_tokens);
                if !explicit_rollover
                    && compression_reading
                        .is_some_and(|tokens| tokens >= active.runtime.policy.trigger_tokens / 2)
                    && !active
                        .runtime
                        .should_compress(&messages, compression_reading)
                    && let Some(saved_chars) = tool_fold_guard.maybe_fold(
                        &mut messages,
                        turn_index,
                        active.runtime.policy.trigger_tokens,
                    )
                {
                    request_input.server_conversation_state_ref = None;
                    // 折叠改写了前缀，服务端会话状态随之作废；但 Provider 的输入 token 读数
                    // 与缓存无关，折叠后仍是可靠上界。这里按净节省量下调锚点，而不是清空：
                    // 清空会让换窗闸门在折叠之后彻底失明（真机：显示 194K，实际发出 1.31M）。
                    // 每字符按 2 token 折算，宁可少减——少减只会提前换窗，不会漏判。
                    let saved_tokens = (saved_chars as u64).div_ceil(2);
                    current_context_tokens = current_context_tokens
                        .map(|tokens| tokens.saturating_sub(saved_tokens));
                    compression_reading = compression_reading
                        .map(|tokens| tokens.saturating_sub(saved_tokens));
                }
                let compression_outcome = if explicit_rollover {
                    active.maybe_compress_requested(
                        &mut messages,
                        compression_reading,
                        turn_id,
                        &mut turn_events,
                    )
                } else {
                    active.maybe_compress(
                        &mut messages,
                        compression_reading,
                        turn_id,
                        &mut turn_events,
                    )
                };
                match compression_outcome {
                    CompressionOutcome::Compressed => {
                        request_input.server_conversation_state_ref = None;
                        tool_fold_guard.reset_after_rollover();
                        window_changed = true;
                        window_replaced = true;
                        // 窗口已真的被替换：本轮的溢出重试已经兑现。
                        force_rollover = false;
                        if explicit_rollover {
                            requested_rollover_honored = true;
                        }
                    }
                    // fallback runtime note 已限制 agent 先写便签再调用 new_context；
                    // 这里必须继续发送该提示，不能把可恢复状态升级为进程错误。
                    CompressionOutcome::Prompted => {}
                    CompressionOutcome::Idle => {}
                }
                // 溢出后必须换窗才算恢复成功：窗口没换就重发只会再撞一次同样的上限。
                history_window_id = active.rollover.current_window_id();
                if window_changed && !window_replaced {
                    publish_active_window_best_effort(active, &mut messages);
                }
            }
            // 门禁放在压缩块之外：没有压缩运行时、或压缩没被兑现时同样拒绝重试。
            if force_rollover {
                let original = overflow_error_text.take().unwrap_or_default();
                return Err(AxonError::provider_transport(
                    format!(
                        "{original}；上下文超出后未能替换窗口，放弃重试（maxOverflowRetries=1）"
                    ),
                    None,
                ));
            }
            request_input.messages = messages
                .clone()
                .with_history_window_id(history_window_id.clone());
            request_input.turn_id = turn_id;
            refresh_prompt_cache_plan(&mut request_input)?;
            // 上下文构成随每次真实请求刷新：读数对应即将发出的这一份 payload，
            // 并随请求一起交给传输层，由该次请求的用量帧同步投影给客户端。
            // 成本已在估算器里实测（1.4MB 历史约 1.1ms，release），相对一次 Provider
            // 往返可忽略；这里刻意不做增量缓存，避免历史被压缩重写后读数失真。
            request_input.context_composition =
                Some(crate::token_estimator::estimate_context_composition(
                    &request_input.messages,
                    provider_wire_format(request_input.protocol),
                    &request_input.model_tools,
                    request_input.supports_vision,
                ));

            turn_events.push(
                AgentTurnEvent::new(
                    turn_id,
                    AgentTurnEventKind::TurnStarted,
                    format!("provider turn {} started", turn_id.0),
                )
                .with_phase("provider"),
            );

            let send_result = request_window::WindowRequest {
                input: &request_input,
            }
            .send(&mut transport);
            let ProviderStreamingTransportResult {
                report,
                final_messages,
            } = match send_result {
                Ok(result) => result,
                Err(error) => {
                    // DSH 的溢出恢复：仅当本轮还没用过重试且失败被标记为上下文溢出时，
                    // 强制换窗后重发一次；其余错误原样上抛。
                    let overflow_marked = format!("{error:?}").contains(
                        crate::provider_stream_transport::PROVIDER_CONTEXT_OVERFLOW_MARKER,
                    );
                    if overflow_marked && overflow_retries_used == 0 {
                        overflow_retries_used = overflow_retries_used.saturating_add(1);
                        overflow_error_text = Some(format!("{error:?}"));
                        force_rollover = true;
                        continue;
                    }
                    return Err(error);
                }
            };

            let turn_duration = now_ms().saturating_sub(turn_start_ms);
            append_provider_retry_events(
                &mut turn_events,
                turn_id,
                &report,
                &request_input.model_id,
            );
            current_context_tokens = report
                .runner_report
                .token_usage
                .map(|token_usage| token_usage.current_context_tokens)
                .filter(|tokens| *tokens > 0);
            if let Some(token_usage) = report.runner_report.token_usage {
                token_usage_total.add_assign(token_usage);
            }
            // 步均采样与预算提醒只吃 Provider 实测：本地估算（含尾部未计入消息）只用于
            // 触发判定，混进采样会让提醒和 builtin.get_context_remaining 给出两套步数。
            if let Some(active) = compression.as_mut() {
                active.observe_provider_measurement(current_context_tokens);
            }
            if let (Some(body_bytes), Some(usage)) = (
                report.request_body_bytes,
                report.runner_report.token_usage.as_ref(),
            ) {
                estimation_calibration.observe(body_bytes, usage.total_tokens());
            }
            if request_input
                .capabilities
                .supports_server_conversation_state
                && request_input.protocol == crate::ProviderStreamProtocol::OpenAiResponses
                && report.runner_report.server_conversation_state_ref.is_some()
            {
                request_input.server_conversation_state_ref =
                    report.runner_report.server_conversation_state_ref.clone();
            }

            let cache_shape_comparison = report.cache_shape.compare(previous_cache_shape.as_ref());
            let cache_shape_metadata = report
                .cache_shape
                .event_metadata(&cache_shape_comparison, window_replaced);
            previous_cache_shape = Some(report.cache_shape.clone());
            turn_events.push(
                AgentTurnEvent::new(
                    turn_id,
                    AgentTurnEventKind::ProviderCompleted,
                    format!(
                        "provider completed: http_status={} tool_calls={} end_turn={:?}",
                        report.runner_report.http_status,
                        report.runner_report.tool_calls.len(),
                        report.runner_report.end_turn,
                    ),
                )
                .with_duration_ms(turn_duration)
                .with_phase("provider")
                .with_metadata(cache_shape_metadata),
            );
            if report.runner_report.tool_calls.is_empty() {
                messages = final_messages;
                let steered_inputs = steer_source
                    .map(AgentTurnSteerSource::close_and_drain)
                    .unwrap_or_default();
                if !steered_inputs.is_empty() {
                    if !report.runner_report.content.trim().is_empty() {
                        messages.make_mut().push(AgentModelMessage::text(
                            "assistant",
                            report.runner_report.content.clone(),
                        ));
                    }
                    let provider_accounted_prefix = messages.len();
                    let steered_messages =
                        project_steer_inputs(steered_inputs, &messages, &request_input);
                    messages.make_mut().extend(steered_messages);
                    provider_accounted_message_count =
                        current_context_tokens.map(|_| provider_accounted_prefix);
                    if let Some(source) = steer_source {
                        source.reopen();
                    }
                    idle_continue_rounds = 0;
                    turn_reports.push(AgentTurnIterationReport {
                        turn_id,
                        transport_report: report,
                    });
                    continue;
                }
                let content = report.runner_report.content.clone();
                // 空转预算：provider 说「还没完」却既没给工具调用、边界处也没取到新的
                // 运行中追加，这一轮什么都没推进。预算用完就按最终答复收口，绝不无限重发。
                let idle_continue = report.runner_report.end_turn == Some(false);
                if idle_continue && idle_continue_rounds < MAX_IDLE_CONTINUE_ROUNDS {
                    idle_continue_rounds = idle_continue_rounds.saturating_add(1);
                    if !content.trim().is_empty() {
                        messages
                            .make_mut()
                            .push(AgentModelMessage::text("assistant", content));
                    }
                    provider_accounted_message_count =
                        current_context_tokens.map(|_| messages.len());
                    turn_reports.push(AgentTurnIterationReport {
                        turn_id,
                        transport_report: report,
                    });
                    // 本轮还没有收口：边界处关掉通道只是为了让「取走那一刻」是原子的，
                    // 既然还要继续跑，就必须重新开放。否则此后用户在本轮追加的输入
                    // 一律被拒，由调用方静默降级成下一轮；界面上那条消息则永远挂着
                    // 「等待注入」，直到本轮收口才被标成未送达。
                    if let Some(source) = steer_source {
                        source.reopen();
                    }
                    continue;
                }
                // pre-final 守卫（合同 §5.1.6）：存在未终态后台作业时先提醒一次，
                // 避免最终答复丢掉还没回收的结果。至多延迟一轮，不改变作业自身生命周期。
                let pending_jobs =
                    steer_source.map_or(0, AgentTurnSteerSource::pending_background_jobs);
                if pending_jobs > 0
                    && !pre_final_guard_emitted
                    && PRE_FINAL_GUARD_MAX_DELAY_ROUNDS > 0
                {
                    pre_final_guard_emitted = true;
                    if !content.trim().is_empty() {
                        messages
                            .make_mut()
                            .push(AgentModelMessage::text("assistant", content));
                    }
                    messages.make_mut().push(AgentModelMessage::runtime_note(
                        AgentRuntimeNoteKind::PreFinalGuard,
                        pre_final_guard_note(pending_jobs),
                    ));
                    provider_accounted_message_count =
                        current_context_tokens.map(|_| messages.len());
                    turn_events.push(
                        AgentTurnEvent::new(
                            turn_id,
                            AgentTurnEventKind::Completed,
                            "pre-final guard deferred the final answer",
                        )
                        .with_phase("guard"),
                    );
                    turn_reports.push(AgentTurnIterationReport {
                        turn_id,
                        transport_report: report,
                    });
                    // 守卫只是把最终答复推迟一轮，本轮仍在继续，通道同样必须重新开放。
                    if let Some(source) = steer_source {
                        source.reopen();
                    }
                    continue;
                }
                turn_events.push(
                    AgentTurnEvent::new(
                        turn_id,
                        AgentTurnEventKind::Completed,
                        "provider turn finished without additional tool calls",
                    )
                    .with_phase("completion"),
                );
                let http_status = report.runner_report.http_status;
                if window_changed && let Some(active) = compression.as_mut() {
                    let mut final_history = messages.clone();
                    final_history.push(AgentModelMessage::text("assistant", content.clone()));
                    publish_active_window_best_effort(active, &mut final_history);
                }

                // turn 已收口：按配置阈值提前换窗，让用户离开后的下一次开场就是小上下文。
                // 判据只用本轮 Provider 实测；换窗失败不影响已完成的 turn。
                if let Some(active) = compression.as_mut()
                    && active
                        .runtime
                        .post_turn_should_compact(current_context_tokens)
                {
                    let mut idle_history = messages.clone();
                    if !content.trim().is_empty() {
                        idle_history.push(AgentModelMessage::text("assistant", content.clone()));
                    }
                    if matches!(
                        active.maybe_compress_requested(
                            &mut idle_history,
                            current_context_tokens,
                            turn_id,
                            &mut turn_events,
                        ),
                        CompressionOutcome::Compressed
                    ) {
                        tool_fold_guard.reset_after_rollover();
                        publish_active_window_best_effort(active, &mut idle_history);
                    }
                }
                turn_reports.push(AgentTurnIterationReport {
                    turn_id,
                    transport_report: report,
                });
                let max_tokens_truncated = turn_reports.iter().any(|iteration| {
                    iteration
                        .transport_report
                        .runner_report
                        .max_tokens_truncated
                });
                return Ok(AgentTurnRuntimeReport {
                    content,
                    http_status,
                    token_usage: token_usage_option(token_usage_total),
                    tool_receipts,
                    turn_reports,
                    turn_events,
                    max_tokens_truncated,
                    folded_tool_call_ids: tool_fold_guard.into_folded_call_ids(),
                });
            }
            match execute_tools(&report, &final_messages, turn_id)? {
                AgentTurnToolDecision::Continue {
                    receipts,
                    next_messages,
                    ..
                } => {
                    let mut next_messages = next_messages;
                    if let Some(warning) = tool_loop_guard.observe(&next_messages)? {
                        next_messages.push(AgentModelMessage::runtime_note(
                            AgentRuntimeNoteKind::ToolFeedback,
                            warning,
                        ));
                    }
                    tool_receipts.extend(receipts);
                    turn_events.push(
                        AgentTurnEvent::new(
                            turn_id,
                            AgentTurnEventKind::ToolResultsRecorded,
                            format!("tool receipts recorded: {}", tool_receipts.len()),
                        )
                        .with_phase("tool"),
                    );
                    let provider_accounted_prefix = final_messages
                        .len()
                        .saturating_add(provider_generated_prefix_len(&next_messages));
                    messages = final_messages;
                    messages.make_mut().extend(next_messages);
                    provider_accounted_message_count =
                        current_context_tokens.map(|_| provider_accounted_prefix);
                    idle_continue_rounds = 0;
                    if let Some(source) = steer_source {
                        let inputs = source.drain();
                        let projected = project_steer_inputs(inputs, &messages, &request_input);
                        messages.make_mut().extend(projected);
                    }
                    turn_reports.push(AgentTurnIterationReport {
                        turn_id,
                        transport_report: report,
                    });
                }
                AgentTurnToolDecision::AwaitExternal { receipts } => {
                    if window_changed && let Some(active) = compression.as_mut() {
                        publish_active_window_best_effort(active, &mut messages);
                    }
                    tool_receipts.extend(receipts);
                    turn_events.push(
                        AgentTurnEvent::new(
                            turn_id,
                            AgentTurnEventKind::AwaitingExternal,
                            "turn runtime 已等待外部审批或外部动作",
                        )
                        .with_phase("external"),
                    );
                    let content = report.runner_report.content.clone();
                    let http_status = report.runner_report.http_status;
                    turn_reports.push(AgentTurnIterationReport {
                        turn_id,
                        transport_report: report,
                    });
                    let max_tokens_truncated = turn_reports.iter().any(|iteration| {
                        iteration
                            .transport_report
                            .runner_report
                            .max_tokens_truncated
                    });
                    return Ok(AgentTurnRuntimeReport {
                        content,
                        http_status,
                        token_usage: token_usage_option(token_usage_total),
                        tool_receipts,
                        turn_reports,
                        turn_events,
                        max_tokens_truncated,
                        folded_tool_call_ids: tool_fold_guard.into_folded_call_ids(),
                    });
                }
            }
        }
    }
}

fn publish_active_window_best_effort(
    active: &mut WindowRolloverRuntime<'_>,
    messages: &mut AgentModelHistorySnapshot,
) {
    if active.rollover.publish_active_window(messages).is_err() {
        active.runtime.emit_fallback(messages);
    }
}

#[cfg(test)]
#[path = "agent_turn_runtime/agent_turn_runtime_tests.rs"]
mod agent_turn_runtime_tests;

#[cfg(test)]
#[path = "agent_turn_runtime/agent_turn_runtime_verify_continue_tests.rs"]
mod agent_turn_runtime_verify_continue_tests;
