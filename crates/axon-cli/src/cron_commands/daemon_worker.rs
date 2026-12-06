//! Daemon 侧的 Cron 调度线程。
//!
//! 本模块只做两件事：按固定节拍领取到期任务并派发到执行池。任务体（脚本、清理、
//! Agent turn）时长不可控，绝不允许在 tick 线程里同步执行，否则一个永挂任务就会
//! 拖死整个调度循环。

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use super::{CronDaemonAdapter, CronExecutionAdapter, CronExecutionPool, dispatch_due_jobs};

/// Cron tick 间隔。
const CRON_TICK_INTERVAL_MS: u64 = 1_000;
/// 空转轮摘要的节流间隔：纯空转最多每 30 秒一条；有领取、顺延或在途任务时立即输出。
const CRON_TICK_LOG_INTERVAL: Duration = Duration::from_secs(30);

/// 启动 Cron 调度线程。`batch_limit` 与调度/监督批处理共用同一节奏。
pub(crate) fn start_cron_worker(
    cron_adapter: CronDaemonAdapter,
    running: Arc<AtomicBool>,
    batch_limit: usize,
) {
    let adapter: Arc<dyn CronExecutionAdapter> = Arc::new(cron_adapter);
    let pool = CronExecutionPool::start(Arc::clone(&adapter));
    thread::spawn(move || run_cron_loop(adapter, pool, running, batch_limit));
}

/// Cron tick 循环：只领取与派发，绝不在本线程里等任务体。
fn run_cron_loop(
    adapter: Arc<dyn CronExecutionAdapter>,
    pool: CronExecutionPool,
    running: Arc<AtomicBool>,
    batch_limit: usize,
) {
    // 停机期间错过的触发点不补跑：只有本进程在线期间到期的任务才会执行。
    let scheduler_alive_since_ms = axon_time::unix_now_ms();
    let mut last_idle_summary_at: Option<Instant> = None;
    while running.load(Ordering::Acquire) {
        match dispatch_due_jobs(
            adapter.as_ref(),
            &pool,
            batch_limit,
            scheduler_alive_since_ms,
        ) {
            Ok(report) => {
                let active = report.claimed > 0 || report.skipped > 0;
                let idle_due =
                    last_idle_summary_at.is_none_or(|at| at.elapsed() >= CRON_TICK_LOG_INTERVAL);
                if active || (report.running > 0 && idle_due) {
                    axon_logger::info(&format!("Cron tick: {}", report.summary()));
                    last_idle_summary_at = Some(Instant::now());
                }
            }
            Err(error) => axon_logger::warning(&format!(
                "Daemon 持久 Cron tick 失败，将在下一轮重试: {error}"
            )),
        }
        // 在途巡检：超过整体等待上限仍未收口的任务每例只警一次。
        // 这是「无终态」形态的兜底信号：卡死时必须能从日志看出卡在哪个 job、挂了多久。
        for (job_id, elapsed_seconds) in pool.stalled_runs() {
            axon_logger::warning(&format!(
                "Cron 任务在途超时未收口: job={job_id} 已运行 {elapsed_seconds}s（超过整体等待上限）"
            ));
        }
        thread::sleep(Duration::from_millis(CRON_TICK_INTERVAL_MS));
    }
}
