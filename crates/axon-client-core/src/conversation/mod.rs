//! 会话：主区域首屏、对话过程交互与右侧栏所消费的运行态事实。
//!
//! 与运行态的全部往来都走网关协议，桌面端不链接会话子系统、不直连数据库：
//!
//! - **提交**走网关 HTTP 的交互事件面（[`wire::EVENTS_PATH`]），
//!   `sourceChannel` 取 [`crate::identity::client_identity`]；
//! - **流式**走网关 WebSocket 订阅（[`wire::WS_PATH`]），文本增量、工具过程与
//!   运行指标都从同一条订阅流上取，不用轮询替代；
//! - **历史**走工作台扩展面按车道枚举 Interaction，再逐条订阅重放。
//!
//! 事实源唯一：对话流的事实源是订阅流，桌面端只做投影，不维护第二份可写副本。

/// 待决问答提交作答。
pub mod answer_question;
/// 输入区附件：落地与预览。
pub mod attachment;
/// 会话级上下文快照：头部占用与剩余量的唯一来源。
pub mod context_snapshot;
/// 按车道枚举历史 Interaction。
pub mod history;
/// 中断正在运行的主 turn，以及静默轮次的服务端收口。
pub mod interrupt;
/// 后台作业输出的尾随读取：按字节游标增量读归档。
pub mod job_output;
/// 用户手动停止后台作业。
pub mod job_stop;
/// 车道待决提问的对账查询与字段适配。
pub mod question_sync;
/// 车道活作业名册：作业行的对账依据。
pub mod session_jobs;
/// 会话运行态证据：在跑必须能指回带租约且未过期的行。
pub mod session_live;
/// 会话级读取：子代理清单与任意会话的逐字稿。
pub mod session_read;
/// 车道事件订阅：一条连接并行服务多路订阅，逐帧推送给前端。
pub mod stream;
/// 下行事件的攒批投递：把逐帧推送合并成按窗口下发的批量载荷。
pub mod stream_batch;
/// 向正在运行的子代理投递用户消息。
pub mod subagent_message;
/// 交互事件提交。
pub mod submit;
/// 用户手动终止单条工具调用（前台 shell / 检索）。
pub mod tool_cancel;
/// 网关协议载荷与常量。
pub mod wire;

pub use attachment::{StagedAttachment, attachment_preview, attachment_stage};
pub use context_snapshot::{ContextComposition, ContextSnapshot, SessionContextSnapshot};
pub use history::{
    InteractionSummary, SessionEffectiveModel, SessionInteractions, SessionUsageTotals,
};
pub use interrupt::{InterruptReceipt, SettleSilentTurnReceipt};
pub use job_stop::JobStopReceipt;
pub use question_sync::QuestionSnapshot;
pub use session_jobs::SessionJobsRoster;
pub use session_live::SessionLive;
pub use session_read::SessionSubagents;
pub use stream::{ConversationStream, SubscribeTarget};
pub use stream_batch::{StreamBatcher, StreamEventBatch};
pub use subagent_message::SubagentMessageReceipt;
pub use tool_cancel::ToolCancelReceipt;
pub use wire::SubmissionReceipt;
