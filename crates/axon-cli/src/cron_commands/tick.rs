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
#[path = "tick_tests.rs"]
mod tests;
