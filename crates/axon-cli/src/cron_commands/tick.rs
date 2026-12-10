//! 到期 Cron 的领取、触发点判定与结算。
//!
//! 调度器只执行「触发点仍然有效」的到期任务：服务停机期间错过的触发点不补跑，
//! 直接顺延到计划给出的下一次，避免长时间停机恢复后把历史触发点当成现在该跑。

use axon_domain::{CronJob, CronRunRecord};

use super::{
    execution::{
        CronAgentOutcome, CronExecutionAdapter, cron_source_key, finish_cron_job, next_job_after,
        run_cron_job, run_id,
    },
    inflight::{CRON_INFLIGHT_HOLD_MS, CronInflight},
    now_ms,
    repository::{CronClaim, CronRepository},
    schedule::{next_run_from, parse_schedule},
};

/// 到期触发点允许的迟到容忍窗口。
///
/// 调度器按秒推进，正常迟到只在秒级；窗口用于吸收「同一批任务里前一个跑得久」造成
/// 的排队延迟与短暂重启。超过该窗口的触发点视为已经错过：停机几小时后恢复时，
/// 昨天的触发点不得被当作现在该跑。
pub(super) const DUE_LATE_ALLOWANCE_MS: u64 = 5 * 60 * 1_000;

/// 一次 tick 的结算结果。
#[derive(Debug, Default)]
pub(super) struct CronTickBatch {
    /// 本轮真正执行的到期任务。
    pub(super) jobs: Vec<CronJob>,
    /// 与 `jobs` 一一对应的执行记录。
    pub(super) runs: Vec<CronRunRecord>,
    /// 本轮判定为已经错过、只顺延未执行的数量。
    pub(super) skipped: usize,
    /// 已转入在途跟踪、尚未收口的数量。
    pub(super) deferred: usize,
    /// 因已有在途回合而保持认领、本轮不执行的数量。
    pub(super) held: usize,
}

/// 一次 tick 的领取结果：只认领，不执行。
#[derive(Debug, Default)]
pub(super) struct CronClaimBatch {
    /// 需要执行的认领，顺序即计划顺序。
    pub(super) claims: Vec<CronClaim>,
    /// 本轮判定为已经错过、只顺延未执行的数量。
    pub(super) skipped: usize,
    /// 因已有在途回合而保持认领、本轮不执行的数量。
    pub(super) held: usize,
}

/// 本轮派发结果：tick 只回摘要，执行由执行侧继续推进。
#[derive(Debug, Default)]
pub(crate) struct CronTickDispatch {
    /// 本轮认领总数（含被顺延的触发点）。
    pub(crate) claimed: usize,
    /// 已投递执行侧的数量。
    pub(crate) dispatched: usize,
    /// 顺延未执行的数量。
    pub(crate) skipped: usize,
    /// 执行侧仍在途的任务数。
    pub(crate) running: usize,
}

impl CronTickDispatch {
    /// 固定字段顺序的结算摘要：日志与诊断都按这一行读。
    pub(crate) fn summary(&self) -> String {
        format!(
            "claimed={} dispatched={} skipped={} running={}",
            self.claimed, self.dispatched, self.skipped, self.running
        )
    }
}

/// 只领取到期任务：触发点判定与顺延都发生在这里，不执行任何任务体。
///
/// `scheduler_alive_since_ms` 是调度器本次连续在线的起点，判定规则见 [`should_fire`]。
/// 顺延同样计入 `limit`：一次 tick 的领取次数有上界，剩余事项由下一轮续跑。
/// `has_capacity` 在每一轮领取前检查：执行侧没有空闲槽位时必须停下，
/// 否则排队中的任务没有心跳，租约过期后会被下一轮重复领取执行。
/// 参数是「本轮已领取、尚未投递」的数量，必须计入容量：领取发生在投递之前。
fn claim_due_jobs(
    repository: &CronRepository,
    limit: usize,
    scheduler_alive_since_ms: u64,
    mut has_capacity: impl FnMut(usize) -> bool,
) -> Result<CronClaimBatch, String> {
    let mut batch = CronClaimBatch::default();
    while batch.claims.len() + batch.skipped + batch.held < limit {
        if !has_capacity(batch.claims.len()) {
            break;
        }
        let now = now_ms();
        let Some(claim) = repository.claim_due(now)? else {
            break;
        };
        let scheduled_at_ms = claim.job.next_run_at_ms.unwrap_or(now);
        if !should_fire(scheduled_at_ms, scheduler_alive_since_ms, now) {
            reschedule_missed(repository, &claim, now)?;
            batch.skipped += 1;
            continue;
        }
        // 同一触发点已经跑过（上一轮租约失守后重领）：只推进计划，不再执行一次。
        // 没有这一步时，任务体超过租约（120s）就会让同一次触发点被执行两遍。
        if repository.has_run_for_trigger(&claim.job.job_id, scheduled_at_ms)? {
            reschedule_missed(repository, &claim, now)?;
            batch.skipped += 1;
            continue;
        }
        // 已有在途回合（前台等待到期、Daemon 仍在执行）：在途期间还没有运行记录，
        // 只能按在途行判重。保持认领但不推进计划，等观察者按真实终态收口。
        if repository.inflight_for_job(&claim.job.job_id)?.is_some() {
            repository.hold_claim(&claim, now.saturating_add(CRON_INFLIGHT_HOLD_MS))?;
            batch.held += 1;
            continue;
        }
        batch.claims.push(claim);
    }
    Ok(batch)
}

/// 领取并同步结算本轮到期任务。
///
/// 这是手动触发与测试路径：调用方需要等结果。Daemon 调度必须走
/// [`dispatch_due_jobs`]，不得在 tick 线程里等任务体。
pub(super) fn execute_due_jobs(
    adapter: &dyn CronExecutionAdapter,
    limit: usize,
    scheduler_alive_since_ms: u64,
) -> Result<CronTickBatch, String> {
    let repository = CronRepository::open(adapter.axon_root())?;
    let claims = claim_due_jobs(&repository, limit, scheduler_alive_since_ms, |_| true)?;
    let mut batch = CronTickBatch {
        skipped: claims.skipped,
        held: claims.held,
        ..CronTickBatch::default()
    };
    for claim in claims.claims {
        match execute_and_persist(adapter, &repository, &claim, true)? {
            CronRunAttempt::Settled(run) => {
                batch.jobs.push(claim.job.clone());
                batch.runs.push(*run);
            }
            CronRunAttempt::Deferred => batch.deferred += 1,
        }
    }
    if batch.deferred > 0 || batch.held > 0 {
        axon_logger::info(&format!(
            "cron tick 在途回合：deferred={} held={}",
            batch.deferred, batch.held
        ));
    }
    Ok(batch)
}

/// 领取并派发本轮到期任务：tick 立刻返回摘要，执行由执行侧继续推进。
pub(crate) fn dispatch_due_jobs(
    adapter: &dyn CronExecutionAdapter,
    pool: &super::execution_pool::CronExecutionPool,
    limit: usize,
    scheduler_alive_since_ms: u64,
) -> Result<CronTickDispatch, String> {
    let repository = CronRepository::open(adapter.axon_root())?;
    // 进程重启后，上一个进程留下的在途回合必须先被收养：否则租约到期会把它当成
    // 「没跑过」再执行一遍。收养只起观察线程，不阻塞调度。
    match adapter.adopt_agent_runs() {
        Ok(adopted) if adopted > 0 => {
            axon_logger::info(&format!("cron 已收养 {adopted} 个在途回合，等待真实终态"))
        }
        Ok(_) => {}
        Err(error) => axon_logger::warning(&format!("cron 收养在途回合失败：{error}")),
    }
    let claims = claim_due_jobs(&repository, limit, scheduler_alive_since_ms, |reserved| {
        pool.has_capacity_with(reserved)
    })?;
    let mut report = CronTickDispatch {
        claimed: claims.claims.len() + claims.skipped,
        skipped: claims.skipped,
        ..CronTickDispatch::default()
    };
    for claim in claims.claims {
        pool.dispatch(claim, true)?;
        report.dispatched += 1;
    }
    report.running = pool.running();
    Ok(report)
}

/// 判断一个已到期的触发点现在是否仍然该执行。
///
/// **绝对上限优先**：逾期超过 [`DUE_LATE_ALLOWANCE_MS`] 的触发点一律视为已经错过。
/// 只按「是否晚于本次上线」判断会漏掉休眠与长时间卡顿：线程不重启，休眠期间的所有
/// 触发点都「晚于上线」，于是 `@daily` 会在下午三点跑一次。
fn should_fire(scheduled_at_ms: u64, _scheduler_alive_since_ms: u64, now_ms: u64) -> bool {
    if scheduled_at_ms > now_ms {
        return false;
    }
    now_ms.saturating_sub(scheduled_at_ms) <= DUE_LATE_ALLOWANCE_MS
}

/// 错过的触发点不执行：只推进计划，不写执行事实。
fn reschedule_missed(
    repository: &CronRepository,
    claim: &CronClaim,
    now_ms: u64,
) -> Result<(), String> {
    let schedule = parse_schedule(&claim.job.schedule)?;
    let scheduled_at_ms = claim.job.next_run_at_ms.unwrap_or(now_ms);
    let next_run_at_ms = next_run_from(&schedule, scheduled_at_ms, now_ms);
    let next_job = claim.job.after_missed_run(now_ms, next_run_at_ms);
    // 顺延既可能是停机导致的正常结果，也可能暴露计划写错，必须留下可回溯的证据。
    // 默认日志级别是 warn，这里用 warning 才能让运维真的看见「这个任务今天没跑」。
    axon_logger::warning(&format!(
        "Cron 任务跳过已错过的触发点：job={} schedule={} 触发点={:?} 顺延到={:?}",
        claim.job.job_id, claim.job.schedule, claim.job.next_run_at_ms, next_run_at_ms
    ));
    repository.reschedule_claim(claim, &next_job)
}

/// 执行一次认领并把结果与下一次计划落库。
///
/// `scheduled` 为真表示这是一次计划触发，需要推进 `next_run_at_ms`；手动执行只写
/// 执行事实，不消费一次性计划，也不推迟下一次定时执行。
/// 一次认领的执行结果：已收口，或已转入在途跟踪。
#[derive(Debug)]
pub(crate) enum CronRunAttempt {
    Settled(Box<CronRunRecord>),
    /// 前台等待到期、Daemon 仍在执行：在途事实已落库，没有运行记录。
    Deferred,
}

pub(crate) fn execute_and_persist(
    adapter: &dyn CronExecutionAdapter,
    repository: &CronRepository,
    claim: &CronClaim,
    scheduled: bool,
) -> Result<CronRunAttempt, String> {
    let started_at_ms = now_ms();
    let heartbeat = repository.start_heartbeat(claim.claim_id.clone());
    // 提交幂等键必须先于执行确定：进程在「提交成功、在途事实落库」之间崩溃时，
    // 重试必须命中同一回合，而不是把同一触发点再执行一遍。
    let source_key = cron_source_key(
        &claim.job.job_id,
        scheduled,
        claim.job.next_run_at_ms.unwrap_or(started_at_ms),
        started_at_ms,
    );
    let outcome = match run_cron_job(adapter, &claim.job, &source_key) {
        CronAgentOutcome::PendingRun(interaction) => {
            let pending = CronInflight {
                job_id: claim.job.job_id.clone(),
                run_id: run_id(&claim.job.job_id, started_at_ms),
                job_revision: claim.job.revision,
                job: claim.job.clone(),
                interaction,
                started_at_ms,
                trigger_at_ms: claim.job.next_run_at_ms.unwrap_or(started_at_ms),
                scheduled,
            };
            match adapter.defer_agent_run(pending) {
                Ok(()) => {
                    repo_hold(repository, claim)?;
                    heartbeat.finish()?;
                    return Ok(CronRunAttempt::Deferred);
                }
                // 跟踪不可用必须显式降级：宁可如实记一次失败，也不能假装它已经成功。
                Err(error) => CronAgentOutcome::Failed(format!(
                    "在途回合无法跟踪（{error}）；Daemon 中这一轮可能仍在执行"
                )),
            }
        }
        outcome => outcome,
    };
    let run = finish_cron_job(adapter, &claim.job, started_at_ms, outcome);
    let next_job = next_job_after(
        &claim.job,
        scheduled,
        claim.job.next_run_at_ms.unwrap_or(run.finished_at_ms),
        run.finished_at_ms,
    )?;
    heartbeat.finish()?;
    repository.complete_claim(claim, &run, &next_job)?;
    Ok(CronRunAttempt::Settled(Box::new(run)))
}

/// 保持认领但不推进计划：只把租约续到在途保持窗口。
fn repo_hold(repository: &CronRepository, claim: &CronClaim) -> Result<(), String> {
    repository.hold_claim(claim, now_ms().saturating_add(CRON_INFLIGHT_HOLD_MS))
}

#[cfg(test)]
mod tests {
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

        fn execute_agent(
            &self,
            _job: &CronJob,
            _prompt: &str,
            _source_key: &str,
        ) -> CronAgentOutcome {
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

        fn execute_agent(
            &self,
            job: &CronJob,
            _prompt: &str,
            _source_key: &str,
        ) -> CronAgentOutcome {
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

        fn execute_agent(
            &self,
            _job: &CronJob,
            _prompt: &str,
            _source_key: &str,
        ) -> CronAgentOutcome {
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
}
