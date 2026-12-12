//! 桌面端会话层：纯协议与状态机重导出自 `axon-client-core`，本地命令与文件选择器留在桌面壳。

pub mod attachment;
pub mod commands;

pub use attachment::{
    StagedAttachment, attachment_media_url, attachment_pick, attachment_preview, attachment_stage,
};
pub use axon_client_core::conversation::{
    ContextComposition, ContextSnapshot, ConversationStream, InteractionSummary, InterruptReceipt,
    JobStopReceipt, QuestionSnapshot, SessionContextSnapshot, SessionEffectiveModel,
    SessionInteractions, SessionJobsRoster, SessionLive, SessionSubagents, SessionUsageTotals,
    StreamBatcher, StreamEventBatch, SubagentMessageReceipt, SubmissionReceipt, SubscribeTarget,
    answer_question, context_snapshot, history, interrupt, job_output, job_stop, question_sync,
    session_jobs, session_live, session_read, stream, stream_batch, subagent_message, submit, wire,
};
pub use commands::{
    conversation_answer_question, conversation_context_snapshot, conversation_history,
    conversation_history_events, conversation_interrupt, conversation_job_output,
    conversation_send_subagent_message, conversation_session_jobs, conversation_session_live,
    conversation_session_questions, conversation_session_subagents,
    conversation_set_active_session, conversation_settle_silent_turn, conversation_stop_job,
    conversation_submit, conversation_unsubscribe, conversation_watch,
    conversation_watch_notifications, conversation_watch_turns,
};
