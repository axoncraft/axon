//! Session 基础设施实现。

use std::path::{Path, PathBuf};

mod jsonl_store;
/// 独立租约库：进程存活证明的真值，与业务库故障域分离。
mod lease_store;
/// 租约的进程内投影：事件写路径上的 fence 判定只读这里。
mod lease_watch;
mod session_event_body_archive;
mod sqlite_runtime_store;

pub use lease_store::{
    ActiveHostLease, LEASE_DATABASE_FILE_NAME, lease_database_path, read_active_host_lease,
};

#[cfg(test)]
#[path = "sqlite_runtime_store_activity_tests.rs"]
mod sqlite_runtime_store_activity_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_agent_continuation_tests.rs"]
mod sqlite_runtime_store_agent_continuation_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_agent_mailbox_tests.rs"]
mod sqlite_runtime_store_agent_mailbox_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_channel_origin_tests.rs"]
mod sqlite_runtime_store_channel_origin_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_dispatch_tests.rs"]
mod sqlite_runtime_store_dispatch_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_event_body_tests.rs"]
mod sqlite_runtime_store_event_body_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_execution_lease_tests.rs"]
mod sqlite_runtime_store_execution_lease_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_execution_session_tests.rs"]
mod sqlite_runtime_store_execution_session_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_goal_activity_tests.rs"]
mod sqlite_runtime_store_goal_activity_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_goal_less_tests.rs"]
mod sqlite_runtime_store_goal_less_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_health_tests.rs"]
mod sqlite_runtime_store_health_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_interaction_dispatch_tests.rs"]
mod sqlite_runtime_store_interaction_dispatch_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_interaction_fixtures.rs"]
pub(super) mod sqlite_runtime_store_interaction_fixtures;
#[cfg(test)]
#[path = "sqlite_runtime_store_interaction_idempotency_tests.rs"]
mod sqlite_runtime_store_interaction_idempotency_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_interaction_status_tests.rs"]
mod sqlite_runtime_store_interaction_status_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_interaction_tail_tests.rs"]
mod sqlite_runtime_store_interaction_tail_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_interaction_tests.rs"]
mod sqlite_runtime_store_interaction_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_notification_tests.rs"]
mod sqlite_runtime_store_notification_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_recovering_tests.rs"]
mod sqlite_runtime_store_recovering_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_requeue_tests.rs"]
mod sqlite_runtime_store_requeue_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_result_tests.rs"]
mod sqlite_runtime_store_result_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_schema_tests.rs"]
mod sqlite_runtime_store_schema_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_session_model_tests.rs"]
mod sqlite_runtime_store_session_model_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_session_resolution_tests.rs"]
mod sqlite_runtime_store_session_resolution_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_session_tests.rs"]
mod sqlite_runtime_store_session_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_tests.rs"]
mod sqlite_runtime_store_tests;
#[cfg(test)]
#[path = "sqlite_runtime_store_user_question_tests.rs"]
mod sqlite_runtime_store_user_question_tests;

/// Axon 运行数据目录名。
pub const AXON_RUNTIME_DATA_DIR: &str = "data";
/// Session 持久化目录名。
pub const SESSION_STORE_DIR: &str = "sessions";

/// 解析 Axon 根目录下统一的 Session 持久化目录。
#[must_use]
pub fn session_store_path(root: &Path) -> PathBuf {
    root.join(AXON_RUNTIME_DATA_DIR).join(SESSION_STORE_DIR)
}

mod thread_event_body;
#[cfg(test)]
pub(crate) use thread_event_body::THREAD_EVENT_INLINE_BODY_LIMIT_BYTES;
mod thread_index;
mod thread_tail;
pub use jsonl_store::{
    JsonlThreadEventStore, THREAD_EVENTS_FILE, ThreadEventReadIssue, ThreadEventScan,
};
pub use session_event_body_archive::{
    SESSION_EVENT_BODY_ARCHIVED_TYPE, body_archive_path, body_archive_ref, read_body_archive,
};
pub use sqlite_runtime_store::{
    CONTROL_DATABASE_FILE_NAME, EventBodyTieringPlan, EventBodyTieringReport, EventLogRepackReport,
    SESSION_EVENT_ARCHIVE_SUBDIR, SESSION_EVENT_INLINE_PAYLOAD_LIMIT_BYTES,
    SESSION_EVENT_MISSING_ARCHIVE_TYPE, SqliteRuntimeStore, ThreadTurnFacts, TurnActivity,
    WalCheckpoint, conclusive_work_items_without_terminal_kind_sql, control_write_generation,
    message_is_transient_busy, pending_write_batches, record_write_batch, reset_write_batches,
};
pub use sqlite_runtime_store::{
    action_repository::ActionRepository, lease_repository::LeaseRepository,
    runtime_repository::RuntimeRepository, schedule_repository::ScheduleRepository,
    transaction::TransactionBoundary,
};
pub use thread_index::{THREAD_INDEX_FILE, ThreadIndexEntry, ThreadIndexSnapshot};
pub use thread_tail::ThreadTailRead;
#[cfg(test)]
#[path = "thread_index_tests.rs"]
mod thread_index_tests;
pub use sqlite_runtime_store::session_facts_projection::{
    SessionJobFact, SessionPlanFact, SessionPlanStepFact, plan_fact_of,
};
pub use sqlite_runtime_store::session_facts_repository::SessionFactsSnapshot;
