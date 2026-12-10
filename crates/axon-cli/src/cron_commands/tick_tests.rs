use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use axon_domain::{CronJobInput, CronJobStatus};
use chrono::{Local, TimeZone as _};

use super::super::execution::CronAgentOutcome;
use super::super::execution_pool::CronExecutionPool;
use super::*;

/// 只统计执行次数、不触达外部系统的 adapter。
struct CountingAdapter {
    root: PathBuf,
    executed: AtomicUsize,
}

impl CountingAdapter {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            executed: AtomicUsize::new(0),
        }
    }

    fn executed(&self) -> usize {
        self.executed.load(Ordering::SeqCst)
    }
}

impl CronExecutionAdapter for CountingAdapter {
    fn axon_root(&self) -> &Path {
        &self.root
    }

    fn config_path(&self) -> &Path {
        &self.root
    }

    fn execute_agent(&self, _job: &CronJob, _prompt: &str, _source_key: &str) -> CronAgentOutcome {
        self.executed.fetch_add(1, Ordering::SeqCst);
        CronAgentOutcome::Completed(String::new())
    }

    fn wake_session(
        &self,
        _job: &CronJob,
        _session_id: &str,
        _body: &str,
        _now_ms: u64,
    ) -> Result<String, String> {
        Ok("interaction-test".to_owned())
    }
}

/// 一个任务永久阻塞、其余任务照常完成的 adapter：用来验证 tick 不等待任务体。
struct BlockingAdapter {
    root: PathBuf,
    blocked_job_id: String,
    executed: Mutex<Vec<String>>,
    gate: Arc<(Mutex<bool>, Condvar)>,
}

impl BlockingAdapter {
    fn new(root: &Path, blocked_job_id: &str) -> Self {
        Self {
            root: root.to_path_buf(),
            blocked_job_id: blocked_job_id.to_owned(),
            executed: Mutex::new(Vec::new()),
            gate: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    fn executed(&self) -> Vec<String> {
        self.executed.lock().expect("执行记录锁").clone()
    }

    fn release(&self) {
        let (lock, condvar) = &*self.gate;
        *lock.lock().expect("闸门锁") = true;
        condvar.notify_all();
    }
}

impl CronExecutionAdapter for BlockingAdapter {
    fn axon_root(&self) -> &Path {
        &self.root
    }

    fn config_path(&self) -> &Path {
        &self.root
    }

    fn execute_agent(&self, job: &CronJob, _prompt: &str, _source_key: &str) -> CronAgentOutcome {
        self.executed
            .lock()
            .expect("执行记录锁")
            .push(job.job_id.clone());
        if job.job_id == self.blocked_job_id {
            let (lock, condvar) = &*self.gate;
            let mut released = lock.lock().expect("闸门锁");
            while !*released {
                released = condvar.wait(released).expect("闸门等待");
            }
        }
        CronAgentOutcome::Completed(String::new())
    }

    fn wake_session(
        &self,
        _job: &CronJob,
        _session_id: &str,
        _body: &str,
        _now_ms: u64,
    ) -> Result<String, String> {
        Ok("interaction-test".to_owned())
    }
}

fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("等待条件超时");
}

/// 一个任务永久阻塞时，tick 必须立刻返回，其余到期任务照常执行。
#[test]
fn dispatch_returns_immediately_while_one_job_is_stuck() {
    let root = axon_test_support::test_temp_dir();
    let repository = CronRepository::open(root.path()).expect("cron 仓库应可打开");
    let now = now_ms();
    let stuck = test_job_named("cron-stuck", now - 30_000);
    let fast = test_job_named("cron-fast", now - 20_000);
    repository.save_job(&stuck).expect("任务应可保存");
    repository.save_job(&fast).expect("任务应可保存");
    let adapter = Arc::new(BlockingAdapter::new(root.path(), "cron-stuck"));
    let pool = CronExecutionPool::start_with_workers(adapter.clone(), 2);

    let started = Instant::now();
    let report = dispatch_due_jobs(adapter.as_ref(), &pool, 10, now).expect("派发应成功");

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "tick 不得等待任务体，实际耗时 {:?}",
        started.elapsed()
    );
    assert_eq!(report.dispatched, 2, "两个到期任务都必须派发");
    wait_until(|| adapter.executed().len() == 2);

    // 阻塞任务仍在途、快任务已收口：本轮不得重领同一触发点。
    let second = dispatch_due_jobs(adapter.as_ref(), &pool, 10, now).expect("派发应成功");
    assert_eq!(second.dispatched, 0, "在途任务的触发点不得重复执行");

    adapter.release();
    wait_until(|| pool.running() == 0);
    assert_eq!(
        adapter
            .executed()
            .iter()
            .filter(|id| *id == "cron-stuck")
            .count(),
        1,
        "同一触发点只能执行一次"
    );
}

/// 执行槽位满时停止领取：排队任务没有心跳，领了不跑会被下一轮重复执行。
#[test]
fn dispatch_stops_claiming_when_execution_slots_are_full() {
    let root = axon_test_support::test_temp_dir();
    let repository = CronRepository::open(root.path()).expect("cron 仓库应可打开");
    let now = now_ms();
    let stuck = test_job_named("cron-stuck", now - 30_000);
    let later = test_job_named("cron-later", now - 20_000);
    repository.save_job(&stuck).expect("任务应可保存");
    repository.save_job(&later).expect("任务应可保存");
    let adapter = Arc::new(BlockingAdapter::new(root.path(), "cron-stuck"));
    let pool = CronExecutionPool::start_with_workers(adapter.clone(), 1);

    let first = dispatch_due_jobs(adapter.as_ref(), &pool, 10, now).expect("派发应成功");
    assert_eq!(first.dispatched, 1, "只有一个执行槽位，最多派发一个");
    let second = dispatch_due_jobs(adapter.as_ref(), &pool, 10, now).expect("派发应成功");
    assert_eq!(second.claimed, 0, "槽位已满时不得继续领取");
    assert_eq!(second.dispatched, 0);

    adapter.release();
    wait_until(|| pool.running() == 0);
    let third = dispatch_due_jobs(adapter.as_ref(), &pool, 10, now).expect("派发应成功");
    assert_eq!(third.dispatched, 1, "槽位释放后另一个到期任务应被领取");
    wait_until(|| adapter.executed().len() == 2);
    assert_eq!(
        adapter
            .executed()
            .iter()
            .filter(|id| *id == "cron-later")
            .count(),
        1
    );
}

/// 总是失败、但必须落执行事实的 adapter：验证失败同样收口成 run 记录。
struct FailingAdapter {
    root: PathBuf,
}

impl CronExecutionAdapter for FailingAdapter {
    fn axon_root(&self) -> &Path {
        &self.root
    }

    fn config_path(&self) -> &Path {
        &self.root
    }

    fn execute_agent(&self, _job: &CronJob, _prompt: &str, _source_key: &str) -> CronAgentOutcome {
        CronAgentOutcome::Failed(
            "整体等待超时：Daemon Primary Turn 在 10 分钟内未落终态".to_owned(),
        )
    }

    fn wake_session(
        &self,
        _job: &CronJob,
        _session_id: &str,
        _body: &str,
        _now_ms: u64,
    ) -> Result<String, String> {
        Ok("interaction-test".to_owned())
    }
}

/// 失败必须落成失败 run 记录并保留可归因摘要，不能只在内存里留一个错误。
#[test]
fn failed_job_persists_failed_run_with_reason() {
    let root = axon_test_support::test_temp_dir();
    let repository = CronRepository::open(root.path()).expect("cron 仓库应可打开");
    let now = now_ms();
    let job = test_job_named("cron-fail", now - 30_000);
    repository.save_job(&job).expect("任务应可保存");
    let adapter = FailingAdapter {
        root: root.path().to_path_buf(),
    };

    let batch = execute_due_jobs(&adapter, 10, now).expect("到期扫描应成功");

    assert_eq!(batch.runs.len(), 1, "失败也必须写一条执行记录");
    assert!(!batch.runs[0].success, "失败必须被记成失败");
    assert!(
        batch.runs[0]
            .error_summary
            .as_deref()
            .is_some_and(|summary| summary.contains("整体等待超时")),
        "失败原因必须可归因：{:?}",
        batch.runs[0].error_summary
    );
}

/// 失败 run 必须真的落库：重领时 `has_run_for_trigger` 要能挡住同一触发点。
#[test]
fn failed_run_still_counts_as_settled_trigger() {
    let root = axon_test_support::test_temp_dir();
    let repository = CronRepository::open(root.path()).expect("cron 仓库应可打开");
    let now = now_ms();
    let scheduled_at_ms = now - 30_000;
    let job = test_job_named("cron-fail", scheduled_at_ms);
    repository.save_job(&job).expect("任务应可保存");
    let adapter = FailingAdapter {
        root: root.path().to_path_buf(),
    };

    execute_due_jobs(&adapter, 10, now).expect("到期扫描应成功");

    assert!(
        repository
            .has_run_for_trigger(&job.job_id, scheduled_at_ms)
            .expect("查询执行事实应成功"),
        "失败也是已结算事实，重领时不得再执行一次"
    );
}

fn test_job_named(job_id: &str, next_run_at_ms: u64) -> CronJob {
    CronJob::new(
        CronJobInput {
            job_id: job_id.to_owned(),
            name: job_id.to_owned(),
            schedule: "interval:1h".to_owned(),
            prompt: "执行".to_owned(),
            skills: Vec::new(),
            wake: None,
            workdir: None,
            no_agent: false,
            script: None,
        },
        next_run_at_ms,
        Some(next_run_at_ms),
    )
    .expect("测试任务应有效")
}

#[test]
fn trigger_point_from_downtime_is_rescheduled_without_executing() {
    let root = axon_test_support::test_temp_dir();
    let repository = CronRepository::open(root.path()).expect("cron 仓库应可打开");
    let now = now_ms();
    let downtime = 8 * 60 * 60 * 1_000;
    let job = test_job("interval:1h", now - downtime);
    repository.save_job(&job).expect("任务应可保存");
    let adapter = CountingAdapter::new(root.path());

    let batch = execute_due_jobs(&adapter, 10, now).expect("到期扫描应成功");

    assert_eq!(batch.skipped, 1, "停机期间错过的触发点必须跳过");
    assert!(batch.runs.is_empty(), "跳过不得产生执行记录");
    assert_eq!(adapter.executed(), 0, "跳过不得真的执行任务");
    let reloaded = repository
        .find_job(&job.job_id)
        .expect("任务应可读取")
        .expect("任务应仍存在");
    assert!(
        reloaded.next_run_at_ms.expect("应顺延出下一次") > now,
        "跳过必须把计划推进到未来"
    );
    assert_eq!(
        reloaded.last_run_at_ms, None,
        "没有执行就不能写上次执行时间"
    );
    assert_eq!(reloaded.status, CronJobStatus::Active);
}

/// 同一触发点已经跑过（租约失守后重领）时不得再执行一次：任务体超过租约就会让脚本
/// 与 agent 副作用各来一遍。判据落在执行事实上。
#[test]
fn already_settled_trigger_point_is_not_executed_twice() {
    let root = axon_test_support::test_temp_dir();
    let repository = CronRepository::open(root.path()).expect("cron 仓库应可打开");
    let now = now_ms();
    let scheduled_at_ms = now - 30 * 1_000;
    let job = test_job("interval:1h", scheduled_at_ms);
    repository.save_job(&job).expect("任务应可保存");
    let adapter = CountingAdapter::new(root.path());

    let batch = execute_due_jobs(&adapter, 10, now).expect("到期扫描应成功");
    assert_eq!(batch.runs.len(), 1);

    assert!(
        repository
            .has_run_for_trigger(&job.job_id, scheduled_at_ms)
            .expect("查询执行事实应成功"),
        "同一触发点必须判成已执行，重领时只顺延"
    );
    assert!(
        !repository
            .has_run_for_trigger(&job.job_id, now + 60 * 60 * 1_000)
            .expect("查询执行事实应成功"),
        "未发生的触发点不得判成已执行"
    );
}

#[test]
fn trigger_point_overdue_beyond_allowance_is_skipped_even_when_scheduler_looks_alive() {
    let root = axon_test_support::test_temp_dir();
    let repository = CronRepository::open(root.path()).expect("cron 仓库应可打开");
    let now = now_ms();
    let job = test_job("interval:1h", now - 40 * 60 * 1_000);
    repository.save_job(&job).expect("任务应可保存");
    let adapter = CountingAdapter::new(root.path());

    let batch = execute_due_jobs(&adapter, 10, now - 60 * 60 * 1_000).expect("到期扫描应成功");

    assert_eq!(batch.skipped, 1, "逾期 40 分钟的触发点必须顺延");
    assert_eq!(adapter.executed(), 0);
}

#[test]
fn short_restart_inside_allowance_still_runs() {
    let root = axon_test_support::test_temp_dir();
    let repository = CronRepository::open(root.path()).expect("cron 仓库应可打开");
    let now = now_ms();
    let job = test_job("interval:1h", now - 30 * 1_000);
    repository.save_job(&job).expect("任务应可保存");
    let adapter = CountingAdapter::new(root.path());

    let batch = execute_due_jobs(&adapter, 10, now).expect("到期扫描应成功");

    assert_eq!(batch.skipped, 0, "容忍窗口内的迟到必须照常执行");
    assert_eq!(adapter.executed(), 1);
}

#[test]
fn missed_one_shot_completes_without_executing() {
    let root = axon_test_support::test_temp_dir();
    let repository = CronRepository::open(root.path()).expect("cron 仓库应可打开");
    let now = now_ms();
    let missed_at_ms = now - 2 * 60 * 60 * 1_000;
    let job = test_job(&once_schedule(missed_at_ms), missed_at_ms);
    repository.save_job(&job).expect("任务应可保存");
    let adapter = CountingAdapter::new(root.path());

    let batch = execute_due_jobs(&adapter, 10, now).expect("到期扫描应成功");

    assert_eq!(batch.skipped, 1);
    assert_eq!(adapter.executed(), 0);
    let reloaded = repository
        .find_job_any_status(&job.job_id)
        .expect("任务应可读取")
        .expect("任务应仍存在");
    assert_eq!(
        reloaded.status,
        CronJobStatus::Completed,
        "错过的一次性任务没有下一次，只能收口"
    );
    assert_eq!(reloaded.next_run_at_ms, None);
}

fn once_schedule(at_ms: u64) -> String {
    let local = Local
        .timestamp_millis_opt(i64::try_from(at_ms).expect("时间应在范围内"))
        .single()
        .expect("时间应有效");
    format!("once:{}", local.format("%Y-%m-%dT%H:%M:%S"))
}

fn test_job(schedule: &str, next_run_at_ms: u64) -> CronJob {
    CronJob::new(
        CronJobInput {
            job_id: "cron-due-window".to_owned(),
            name: "到期窗口".to_owned(),
            schedule: schedule.to_owned(),
            prompt: "执行".to_owned(),
            skills: Vec::new(),
            wake: None,
            workdir: None,
            no_agent: false,
            script: None,
        },
        next_run_at_ms,
        Some(next_run_at_ms),
    )
    .expect("测试任务应有效")
}
