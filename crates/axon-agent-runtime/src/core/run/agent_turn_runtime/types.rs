//! 统一 turn runtime 公共数据结构与轻量辅助函数。

use axon_domain::TurnId;

use super::events::AgentTurnEvent;
use crate::{
    AgentModelMessage, AgentTurnSteerInput, ProviderStreamingTransportReport, TokenUsageTelemetry,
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
pub(super) fn pre_final_guard_note(pending_jobs: usize) -> String {
    format!(
        "当前仍有 {pending_jobs} 个后台作业正在运行，无需在此阻塞等待：\
         它们跑完会自动通知（结果会作为一条新消息送到你这里）。\
         如果还有不依赖它们的工作请继续推进；不再需要的作业可用 builtin.job_kill 终止；\
         若当前阶段已可向用户汇报进展，可直接给出最终答复。"
    )
}

pub(super) fn provider_generated_prefix_len(messages: &[AgentModelMessage]) -> usize {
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
