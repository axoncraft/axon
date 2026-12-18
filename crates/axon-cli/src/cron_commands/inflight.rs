//! Cron Agent 在途回合的持久跟踪。
//!
//! 前台等待到期不等于执行失败：Daemon 里那一轮可能仍在跑。这里把「已提交、未收口」
//! 的事实落库，并由观察者接续到真实终态，避免两类错误：
//!
//! - 把仍在执行的一轮记成失败（运行历史说谎、告警噪音）；
//! - 租约到期后把同一触发点再执行一遍（重复副作用）。
//!
//! 观察者租约（`observer_until_ms`）保证同一时刻只有一个接续观察者；进程重启后租约
//! 过期，由下一个调度者收养。收口事务先删除在途行再写运行记录，天然幂等。

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::Duration,
};

use axon_domain::{CronJob, CronRunRecord, InteractionRecord, InteractionStatus};
use rusqlite::{OptionalExtension as _, TransactionBehavior, params};

use super::{
    daemon_adapter::CronDaemonAdapter,
    execution::{CRON_INTERRUPTED_REASON, CronAgentOutcome, finish_cron_job, next_job_after},
    repository::{CronClaim, CronRepository, decode_job_row, insert_run},
};
use crate::run_commands::{
    daemon_interaction_status, daemon_turn_wait_timed_out, interaction_status_in_flight,
    observe_daemon_interaction,
};

/// 在途期间保持认领的窗口：到点后重新领取只会再次看到在途行并再次保持。
pub(crate) const CRON_INFLIGHT_HOLD_MS: u64 = 60_000;
/// 观察者租约：必须大于单轮观察预算（10 分钟），否则同一回合会被并发收养。
const INFLIGHT_OBSERVER_LEASE_MS: u64 = 20 * 60 * 1_000;
/// 观察轮次之间的重试基数：连续失败按 2 倍退避，封顶见 [`INFLIGHT_RETRY_MAX`]。
const INFLIGHT_RETRY_BASE: Duration = Duration::from_secs(15);
/// 重试退避上限：daemon 长时段不可达时每分钟最多打一条告警。
const INFLIGHT_RETRY_MAX: Duration = Duration::from_secs(300);

/// 观察者令牌：pid 只能区分进程；同进程内线程长时间停顿后，必须靠令牌挡住重复接管。
static OBSERVER_SEQ: AtomicU64 = AtomicU64::new(0);

/// 一行在途事实：canonical Interaction、原任务快照与运行身份。
#[derive(Debug, Clone)]
pub(crate) struct CronInflight {
    pub(crate) job_id: String,
    pub(crate) run_id: String,
    pub(crate) job_revision: u64,
    pub(crate) job: CronJob,
    pub(crate) interaction: InteractionRecord,
    pub(crate) started_at_ms: u64,
    pub(crate) trigger_at_ms: u64,
    pub(crate) scheduled: bool,
}

impl CronRepository {
    /// 写入（或覆盖）一条在途事实；观察者租约由 `claim_inflight_observer` 单独取得。
    pub(crate) fn save_inflight(&self, pending: &CronInflight) -> Result<(), String> {
        let connection = self.connection()?;
        let job_payload = serde_json::to_string(&pending.job)
            .map_err(|error| format!("序列化在途 cron 任务失败：{error}"))?;
        let interaction_json = serde_json::to_string(&pending.interaction)
            .map_err(|error| format!("序列化在途 cron 交互失败：{error}"))?;
        connection
            .execute(
                "INSERT INTO cron_agent_inflight (
                    job_id, run_id, job_revision, job_payload_json, interaction_json, interaction_id,
                    started_at_ms, trigger_at_ms, scheduled, observer_pid, observer_until_ms,
                    created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, 0, ?10)
                 ON CONFLICT(job_id) DO UPDATE SET
                    run_id = excluded.run_id,
                    job_revision = excluded.job_revision,
                    job_payload_json = excluded.job_payload_json,
                    interaction_json = excluded.interaction_json,
                    interaction_id = excluded.interaction_id,
                    started_at_ms = excluded.started_at_ms,
                    trigger_at_ms = excluded.trigger_at_ms,
                    scheduled = excluded.scheduled",
                params![
                    pending.job_id,
                    pending.run_id,
                    i64::try_from(pending.job_revision).unwrap_or(i64::MAX),
                    job_payload,
                    interaction_json,
                    pending.interaction.interaction_id.as_str(),
                    i64::try_from(pending.started_at_ms).unwrap_or(i64::MAX),
                    i64::try_from(pending.trigger_at_ms).unwrap_or(i64::MAX),
                    if pending.scheduled { 1_i64 } else { 0 },
                    i64::try_from(axon_time::unix_now_ms()).unwrap_or(i64::MAX),
                ],
            )
            .map_err(|error| format!("写入在途 cron 回合失败：{error}"))?;
        Ok(())
    }

    pub(crate) fn inflight_for_job(&self, job_id: &str) -> Result<Option<CronInflight>, String> {
        let connection = self.connection()?;
        connection
            .query_row(
                "SELECT job_id, run_id, job_revision, job_payload_json, interaction_json,
                        started_at_ms, trigger_at_ms, scheduled
                   FROM cron_agent_inflight WHERE job_id = ?1",
                [job_id],
                decode_inflight_row,
            )
            .optional()
            .map_err(|error| format!("读取在途 cron 回合失败：{error}"))
    }

    pub(crate) fn list_inflight(&self) -> Result<Vec<CronInflight>, String> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT job_id, run_id, job_revision, job_payload_json, interaction_json,
                        started_at_ms, trigger_at_ms, scheduled
                   FROM cron_agent_inflight ORDER BY created_at_ms",
            )
            .map_err(|error| format!("准备读取在途 cron 回合失败：{error}"))?;
        let rows = statement
            .query_map([], decode_inflight_row)
            .map_err(|error| format!("读取在途 cron 回合失败：{error}"))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| format!("解析在途 cron 回合失败：{error}"))
    }
    /// 取得一条在途回合的观察权；租约未过期时返回 `false`（已有别的观察者）。
    pub(crate) fn claim_inflight_observer(
        &self,
        job_id: &str,
        pid: u32,
        token: &str,
        now_ms: u64,
    ) -> Result<bool, String> {
        let connection = self.connection()?;
        let changed = connection
            .execute(
                "UPDATE cron_agent_inflight
                    SET observer_pid = ?1, observer_token = ?2, observer_until_ms = ?3
                  WHERE job_id = ?4 AND observer_until_ms <= ?5",
                params![
                    i64::from(pid),
                    token,
                    i64::try_from(now_ms.saturating_add(INFLIGHT_OBSERVER_LEASE_MS))
                        .unwrap_or(i64::MAX),
                    job_id,
                    i64::try_from(now_ms).unwrap_or(i64::MAX),
                ],
            )
            .map_err(|error| format!("取得在途观察权失败：{error}"))?;
        Ok(changed == 1)
    }

    /// 续租观察权；返回 `false` 表示观察权已转移，本观察者必须停手。
    pub(crate) fn renew_inflight_observer(
        &self,
        job_id: &str,
        token: &str,
        now_ms: u64,
    ) -> Result<bool, String> {
        let connection = self.connection()?;
        let changed = connection
            .execute(
                "UPDATE cron_agent_inflight SET observer_until_ms = ?1
                  WHERE job_id = ?2 AND observer_token = ?3",
                params![
                    i64::try_from(now_ms.saturating_add(INFLIGHT_OBSERVER_LEASE_MS))
                        .unwrap_or(i64::MAX),
                    job_id,
                    token,
                ],
            )
            .map_err(|error| format!("续租在途观察权失败：{error}"))?;
        Ok(changed == 1)
    }

    /// 保持认领但不推进计划：只把租约续到 `until_ms`。
    ///
    /// 认领可能已经在收口事务里被清掉（观察者先一步收口），这时什么都不用做。
    pub(crate) fn hold_claim(&self, claim: &CronClaim, until_ms: u64) -> Result<(), String> {
        let connection = self.connection()?;
        connection
            .execute(
                "UPDATE cron_jobs SET claim_until_ms = ?1
                  WHERE job_id = ?2 AND claim_id = ?3",
                params![
                    i64::try_from(until_ms).unwrap_or(i64::MAX),
                    claim.job.job_id,
                    claim.claim_id,
                ],
            )
            .map_err(|error| format!("保持 cron 认领失败：{error}"))?;
        Ok(())
    }

    /// 用在途事实收口一次运行：先删除在途行判重，再写运行记录并推进计划。
    ///
    /// 返回 `false` 表示这一行已被别的观察者收口，本次不重复写运行记录、不重复投递。
    pub(crate) fn settle_inflight(
        &self,
        pending: &CronInflight,
        run: &CronRunRecord,
        next_job: &CronJob,
    ) -> Result<bool, String> {
        let mut connection = self.connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| format!("开始 cron 在途收口事务失败：{error}"))?;
        let removed = transaction
            .execute(
                "DELETE FROM cron_agent_inflight WHERE job_id = ?1 AND run_id = ?2",
                params![pending.job_id, pending.run_id],
            )
            .map_err(|error| format!("清除在途 cron 回合失败：{error}"))?;
        if removed == 0 {
            return Ok(false);
        }
        insert_run(&transaction, run)?;
        let current = transaction
            .query_row(
                "SELECT payload_json FROM cron_jobs WHERE job_id = ?1",
                [pending.job_id.as_str()],
                decode_job_row,
            )
            .optional()
            .map_err(|error| format!("读取收口时的 Cron 配置失败：{error}"))?;
        if let Some(current) = current {
            // 与 `settle_claim` 同一口径：执行期间允许暂停或编辑，只合并执行事实。
            let next_job = if current.revision == pending.job_revision {
                next_job.clone()
            } else {
                let mut latest = current;
                latest.last_run_at_ms = Some(run.finished_at_ms);
                latest.revision = latest.revision.saturating_add(1);
                latest.updated_at_ms = latest.updated_at_ms.max(next_job.updated_at_ms);
                latest
            };
            transaction
                .execute(
                    "UPDATE cron_jobs SET
                        payload_json = ?1, status = ?2, next_run_at_ms = ?3,
                        revision = ?4, updated_at_ms = ?5,
                        claim_id = NULL, claim_until_ms = NULL
                     WHERE job_id = ?6",
                    params![
                        serde_json::to_string(&next_job)
                            .map_err(|error| format!("序列化收口后的 Cron 任务失败：{error}"))?,
                        next_job.status.as_str(),
                        next_job
                            .next_run_at_ms
                            .map(|value| i64::try_from(value).unwrap_or(i64::MAX)),
                        i64::try_from(next_job.revision).unwrap_or(i64::MAX),
                        i64::try_from(next_job.updated_at_ms).unwrap_or(i64::MAX),
                        pending.job_id,
                    ],
                )
                .map_err(|error| format!("收口在途 cron 任务失败：{error}"))?;
        }
        transaction
            .commit()
            .map_err(|error| format!("提交 cron 在途收口事务失败：{error}"))?;
        Ok(true)
    }
}

/// 生成观察者令牌：pid + 毫秒 + 进程内序号，保证同进程两次接管绝不同号。
fn new_observer_token() -> String {
    format!(
        "{}-{}-{}",
        std::process::id(),
        axon_time::unix_now_ms(),
        OBSERVER_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// 连续失败时的等待：15s、30s、60s、120s、300s 封顶。
fn inflight_retry_pause(level: u32) -> Duration {
    let factor = 1_u32 << level.min(5);
    (INFLIGHT_RETRY_BASE * factor).min(INFLIGHT_RETRY_MAX)
}

fn decode_inflight_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CronInflight> {
    let job_payload = row.get::<_, String>(3)?;
    let interaction_json = row.get::<_, String>(4)?;
    let job = serde_json::from_str::<CronJob>(&job_payload).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let interaction =
        serde_json::from_str::<InteractionRecord>(&interaction_json).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                4,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
    Ok(CronInflight {
        job_id: row.get(0)?,
        run_id: row.get(1)?,
        job_revision: u64::try_from(row.get::<_, i64>(2)?).unwrap_or_default(),
        job,
        interaction,
        started_at_ms: u64::try_from(row.get::<_, i64>(5)?).unwrap_or_default(),
        trigger_at_ms: u64::try_from(row.get::<_, i64>(6)?).unwrap_or_default(),
        scheduled: row.get::<_, i64>(7)? != 0,
    })
}

/// 写在途事实并启动后台观察者。
pub(super) fn defer_watchdog(
    root: &Path,
    config: &Path,
    pending: CronInflight,
) -> Result<(), String> {
    let repository = CronRepository::open(root)?;
    repository.save_inflight(&pending)?;
    let token = new_observer_token();
    if !repository.claim_inflight_observer(
        &pending.job_id,
        std::process::id(),
        &token,
        axon_time::unix_now_ms(),
    )? {
        // 极端并发下已有观察者：不重复起线程，交给它收口。
        return Ok(());
    }
    spawn_watchdog(
        repository,
        root.to_path_buf(),
        config.to_path_buf(),
        pending,
        token,
    );
    Ok(())
}

/// 收养本机遗留的在途回合：观察权过期的行交给新的观察者接续。
pub(super) fn adopt_orphans(root: &Path, config: &Path) -> Result<usize, String> {
    let repository = CronRepository::open(root)?;
    let now_ms = axon_time::unix_now_ms();
    let mut adopted = 0;
    for pending in repository.list_inflight()? {
        let token = new_observer_token();
        if !repository.claim_inflight_observer(
            &pending.job_id,
            std::process::id(),
            &token,
            now_ms,
        )? {
            continue;
        }
        spawn_watchdog(
            repository.clone(),
            root.to_path_buf(),
            config.to_path_buf(),
            pending,
            token,
        );
        adopted += 1;
    }
    Ok(adopted)
}

fn spawn_watchdog(
    repository: CronRepository,
    root: PathBuf,
    config: PathBuf,
    pending: CronInflight,
    token: String,
) {
    let job_id = pending.job_id.clone();
    let spawned = thread::Builder::new()
        .name(format!("cron-inflight-{job_id}"))
        .spawn(move || watch_inflight(repository, root, config, pending, token));
    if let Err(error) = spawned {
        axon_logger::error(&format!(
            "cron 在途观察线程启动失败：job={job_id} 错误={error}"
        ));
    }
}

/// 观察一步的结果：已收口、仍在跑、或本轮暂不可用。
enum ObserveStep {
    Settled(CronAgentOutcome),
    StillRunning,
    Retry(String),
}

fn watch_inflight(
    repository: CronRepository,
    root: PathBuf,
    config: PathBuf,
    pending: CronInflight,
    token: String,
) {
    // 观察者不依赖调用方的 adapter：只用路径重建同一个 Daemon 适配器。
    let adapter = CronDaemonAdapter::new(root, config.clone());
    let config_path = Some(config.as_path());
    let mut retry_level: u32 = 0;
    loop {
        match repository.renew_inflight_observer(&pending.job_id, &token, axon_time::unix_now_ms())
        {
            Ok(true) => {}
            Ok(false) => {
                axon_logger::warning(&format!(
                    "cron 在途观察权已转移，停止本轮观察：job={}",
                    pending.job_id
                ));
                return;
            }
            Err(error) => axon_logger::warning(&format!(
                "cron 在途观察权续租失败，继续观察：job={} 错误={error}",
                pending.job_id
            )),
        }
        let outcome = match observe_step(&pending, config_path) {
            ObserveStep::Settled(outcome) => outcome,
            ObserveStep::StillRunning => {
                // 观察到「仍在跑」说明 daemon 可达，退避归零。
                retry_level = 0;
                continue;
            }
            ObserveStep::Retry(error) => {
                let pause = inflight_retry_pause(retry_level);
                axon_logger::warning(&format!(
                    "cron 在途回合暂不可观察，{} 秒后重试（第 {} 次）：job={} 错误={error}",
                    pause.as_secs(),
                    retry_level.saturating_add(1),
                    pending.job_id
                ));
                retry_level = retry_level.saturating_add(1);
                thread::sleep(pause);
                continue;
            }
        };
        // 收口前再确认一次观察权：转移说明另一个观察者会负责收口，这时投递唤醒会重复。
        if !matches!(
            repository.renew_inflight_observer(&pending.job_id, &token, axon_time::unix_now_ms(),),
            Ok(true) | Err(_)
        ) {
            axon_logger::warning(&format!(
                "cron 在途观察权已转移，放弃本次收口：job={}",
                pending.job_id
            ));
            return;
        }
        let run = finish_cron_job(&adapter, &pending.job, pending.started_at_ms, outcome);
        let next_job = next_job_after(
            &pending.job,
            pending.scheduled,
            pending.trigger_at_ms,
            run.finished_at_ms,
        )
        .unwrap_or_else(|error| {
            axon_logger::warning(&format!(
                "cron 在途收口无法推进计划，只记执行事实：job={} 错误={error}",
                pending.job_id
            ));
            pending
                .job
                .after_run(run.finished_at_ms, pending.job.next_run_at_ms, false)
        });
        match repository.settle_inflight(&pending, &run, &next_job) {
            Ok(true) => axon_logger::info(&format!(
                "cron 在途回合已按真实终态收口：job={} run={} success={}",
                pending.job_id, run.run_id, run.success
            )),
            Ok(false) => {}
            Err(error) => {
                // 收口失败保留在途行：观察权过期后由下一个调度者收养，不在这里死循环。
                axon_logger::error(&format!(
                    "cron 在途回合收口失败，保留跟踪等待收养：job={} 错误={error}",
                    pending.job_id
                ));
            }
        }
        return;
    }
}

fn observe_step(pending: &CronInflight, config_path: Option<&Path>) -> ObserveStep {
    let interaction_id = pending.interaction.interaction_id.as_str();
    match daemon_interaction_status(interaction_id, config_path) {
        Ok(status) => {
            if let Some(outcome) = terminal_outcome_from_status(status) {
                return ObserveStep::Settled(outcome);
            }
        }
        Err(error) => {
            return ObserveStep::Retry(format!("查询 Interaction 状态失败：{error}"));
        }
    }
    match observe_daemon_interaction(
        pending.interaction.clone(),
        config_path,
        crate::constants::DAEMON_TURN_WAIT_LIMIT,
        &|| false,
        None,
    ) {
        Ok(projection) => ObserveStep::Settled(CronAgentOutcome::Completed(projection.response)),
        Err(error) if daemon_turn_wait_timed_out(&error) => ObserveStep::StillRunning,
        Err(error) => match daemon_interaction_status(interaction_id, config_path) {
            Ok(Some(status)) if interaction_status_in_flight(status) => ObserveStep::StillRunning,
            Ok(Some(InteractionStatus::Interrupted)) => ObserveStep::Settled(
                CronAgentOutcome::Interrupted(CRON_INTERRUPTED_REASON.to_owned()),
            ),
            Ok(None) => ObserveStep::Settled(CronAgentOutcome::Failed(
                "Daemon 已找不到该 Interaction，无法接续观察".to_owned(),
            )),
            _ => ObserveStep::Retry(error),
        },
    }
}

/// 由 durable 状态直接构成的终态结论；`None` 表示回合仍在推进（Received/Processing）。
///
/// `Understood` 是终态：此时若交给 `observe_daemon_interaction` 等待订阅回放，
/// 新订阅只会从当前水位往后推事件，不会重放早已写完的 `turn_completed`，观察者
/// 会把一轮已成功的回合永远当作仍在运行，阻塞该任务的后续触发点。
fn terminal_outcome_from_status(status: Option<InteractionStatus>) -> Option<CronAgentOutcome> {
    match status {
        Some(InteractionStatus::Interrupted) => Some(CronAgentOutcome::Interrupted(
            CRON_INTERRUPTED_REASON.to_owned(),
        )),
        Some(InteractionStatus::Rejected) => Some(CronAgentOutcome::Failed(
            "Daemon Primary Turn 已拒绝本次 Interaction".to_owned(),
        )),
        Some(InteractionStatus::Understood) => Some(CronAgentOutcome::Completed(String::new())),
        None => Some(CronAgentOutcome::Failed(
            "Daemon 已找不到该 Interaction，无法接续观察".to_owned(),
        )),
        Some(InteractionStatus::Received | InteractionStatus::Processing) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understood_status_settles_completed_without_waiting_for_replay() {
        assert_eq!(
            terminal_outcome_from_status(Some(InteractionStatus::Understood)),
            Some(CronAgentOutcome::Completed(String::new()))
        );
    }

    #[test]
    fn live_statuses_keep_observing() {
        assert_eq!(
            terminal_outcome_from_status(Some(InteractionStatus::Received)),
            None
        );
        assert_eq!(
            terminal_outcome_from_status(Some(InteractionStatus::Processing)),
            None
        );
    }

    #[test]
    fn terminal_failure_statuses_map_to_their_outcomes() {
        assert!(matches!(
            terminal_outcome_from_status(Some(InteractionStatus::Interrupted)),
            Some(CronAgentOutcome::Interrupted(_))
        ));
        assert!(matches!(
            terminal_outcome_from_status(Some(InteractionStatus::Rejected)),
            Some(CronAgentOutcome::Failed(_))
        ));
        assert!(matches!(
            terminal_outcome_from_status(None),
            Some(CronAgentOutcome::Failed(_))
        ));
    }
}
