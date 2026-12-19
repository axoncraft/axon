mod agent_config;
mod application;
pub(crate) use agent_config::{cron_agent_config, default_agent_config};
mod args;
mod daemon_adapter;
mod daemon_worker;
pub(crate) use daemon_adapter::{CronDaemonAdapter, load_cron_adapter};
pub(crate) use daemon_worker::start_cron_worker;
mod execution;
mod holiday_calendar;
mod holiday_commands;
pub(crate) mod holiday_sync;
mod inflight;
mod render;
pub(crate) mod repository;
mod runtime_cleanup;
mod runtime_cleanup_counts;
mod runtime_cleanup_families;
mod runtime_event_archive;
pub(crate) mod schedule;
mod script;
mod session_binding;
mod session_cleanup;
pub(crate) use session_binding::{
    bind_new_job_session, find_cron_session, resolve_session_bound_to,
};
mod tick;
mod wake;

pub use args::CronCommand;

pub(crate) use application::wake_text;
pub(crate) use application::{
    PricingSyncCronState, ensure_memory_consolidation_cron, ensure_session_cleanup_cron,
    ensure_usage_rollup_cron, pricing_sync_cron_state, run_cron, set_pricing_sync_cron_enabled,
};
pub(crate) use execution::{
    CRON_AGENT_CHANNEL, CRON_AGENT_CLIENT, CRON_AGENT_DESTINATION_PREFIX, CronAgentOutcome,
    CronExecutionAdapter, execute_local_cron_agent, local_cron_session_key,
};
pub(crate) use execution_pool::CronExecutionPool;
pub(crate) use tick::{dispatch_due_jobs, execute_and_persist};
pub(crate) use wake::{CRON_WAKE_SOURCE_PREFIX, parse_wake};

pub(crate) const MEMORY_CONSOLIDATION_CRON_JOB_ID: &str = "axon.system.memory-consolidation";
pub(crate) const MEMORY_CONSOLIDATION_CRON_NAME: &str = "Memory consolidation";
pub(crate) const MEMORY_CONSOLIDATION_CRON_SCRIPT: &str = "axon.internal.memory-consolidation";
/// 会话事件日志清单：治理任务与存量修复工具共用同一份枚举口径。
pub(crate) use session_cleanup::{
    run_session_cleanup, run_session_cleanup_once, session_log_files,
};
pub(crate) const SESSION_CLEANUP_CRON_SCRIPT: &str = session_cleanup::SESSION_CLEANUP_CRON_SCRIPT;
pub(crate) const SESSION_CLEANUP_CRON_JOB_ID: &str = "axon.system.brain-cleanup";
pub(crate) const SESSION_CLEANUP_CRON_NAME: &str = "Axon brain cleanup";
/// 清理任务调度间隔。按用户口径每小时回收一次过期文件、附件与运行态记录。
pub(crate) const SESSION_CLEANUP_INTERVAL_MS: u64 = 3_600_000;

pub(crate) fn is_system_job(job_id: &str) -> bool {
    matches!(
        job_id,
        MEMORY_CONSOLIDATION_CRON_JOB_ID
            | SESSION_CLEANUP_CRON_JOB_ID
            | crate::usage_statistics::USAGE_ROLLUP_CRON_JOB_ID
            | crate::usage_statistics::PRICING_SYNC_CRON_JOB_ID
    )
}

/// 当前 Unix 毫秒时间戳。
pub(super) fn now_ms() -> u64 {
    axon_time::unix_now_ms()
}
mod execution_pool;

#[cfg(test)]
#[path = "cron_perf_bench_tests.rs"]
mod cron_perf_bench_tests;
