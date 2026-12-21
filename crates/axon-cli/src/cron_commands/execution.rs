use std::{path::Path, time::Duration};

use axon_crypto::sha256_hex_prefix;
use axon_domain::{CronJob, InteractionStatus};

use super::{
    MEMORY_CONSOLIDATION_CRON_SCRIPT, SESSION_CLEANUP_CRON_SCRIPT,
    schedule::{next_run_from, parse_schedule},
    session_binding::resolve_cron_session,
    session_cleanup::SESSION_CLEANUP_DRY_RUN_CRON_SCRIPT,
    wake::dispatch_wake,
};
use crate::{
    cron_commands::{run_session_cleanup, run_session_cleanup_once},
    run_commands::{
        daemon_interaction_status, daemon_turn_wait_timed_out, interaction_ended_interrupted,
        interaction_status_in_flight, observe_daemon_interaction,
        prepare_background_interaction_with_source, submit_daemon_interaction,
    },
    runtime_memory_consolidation::run_memory_consolidation_once,
    usage_statistics::{
        PRICING_SYNC_CRON_SCRIPT, USAGE_ROLLUP_CRON_SCRIPT, run_pricing_sync_once,
        run_usage_rollup_once,
    },
};

pub(crate) const CRON_AGENT_DESTINATION_PREFIX: &str = axon_domain::CRON_SESSION_DESTINATION_PREFIX;
pub(crate) const CRON_AGENT_CHANNEL: &str = axon_domain::desktop_session_channel();
/// Cron 按下发送的一端：车道仍走桌面车道，逐轮来源标注为 `cron`。
pub(crate) const CRON_AGENT_CLIENT: &str = axon_session_runtime::ORIGIN_CHANNEL_CRON;

const CRON_AGENT_POLICY: &str = "这是用户级 Agent Cron 定时任务。必须遵守：不得创建、修改、暂停、恢复或删除任何 cron 任务；不得请求交互式澄清；配置、凭证或投递目标缺失时必须失败闭环并说明原因。";

/// 被中断那一轮的运行记录摘要：与唤醒通知同一句话。
pub(crate) const CRON_INTERRUPTED_REASON: &str = "已按用户请求停止";

/// 一次 Agent 型 Cron 执行的结论。
///
/// 三种结论必须分开：中断没有可交付结果，失败有原因。把中断记成成功会让运行历史说谎，
/// 记成失败又会把一次手工停止写成故障。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CronAgentOutcome {
    /// 执行完成，正文即可投递内容。
    Completed(String),
    /// 本轮被中断（用户主动停止，或后台进程中断），没有可投递结果。
    Interrupted(String),
    /// 执行失败。
    Failed(String),
    /// 前台等待到期但 Daemon 仍在推进：这一轮既没失败也没完成。
    ///
    /// 带上 canonical Interaction，调用方必须持久化并接续观察。把这种情况记成失败
    /// 会让运行历史说谎，也会让同一触发点在下一次调度被误判成没跑过。
    PendingRun(axon_domain::InteractionRecord),
}

/// 一次运行的结论：成功、已中断或失败。
///
/// 唤醒文案与运行记录都读这一份，避免一处说「已停止」、另一处说「失败」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CronRunConclusion {
    /// 执行完成。
    Succeeded,
    /// 本轮被中断；附一句可读原因。
    Interrupted(String),
    /// 执行失败；附有界错误摘要。
    Failed(String),
}

impl CronRunConclusion {
    /// 本次运行是否算成功；中断与失败都不算。
    pub(crate) const fn success(&self) -> bool {
        matches!(self, Self::Succeeded)
    }

    /// 本次运行是否以中断收口。
    pub(crate) const fn interrupted(&self) -> bool {
        matches!(self, Self::Interrupted(_))
    }

    /// 写进运行记录的原因摘要；成功时为 `None`。
    pub(crate) fn summary(&self) -> Option<String> {
        match self {
            Self::Succeeded => None,
            Self::Interrupted(reason) | Self::Failed(reason) => Some(reason.clone()),
        }
    }
}

/// Cron 执行所需的外部能力。
///
/// 结果投递不是 adapter 的职责：执行层只产出正文，由 [`dispatch_wake`] 按任务的显式
/// 唤醒目标选择原语。这样新增目标类型时不需要改动每一个 adapter。
pub(crate) trait CronExecutionAdapter: Send + Sync {
    fn axon_root(&self) -> &Path;

    fn config_path(&self) -> &Path;

    /// 执行 Agent 任务并返回本次运行的结论。
    ///
    /// 结论而不是 `Result`：中断既不是成功也不是失败，必须能被调用方单独认出来。
    fn execute_agent(&self, job: &CronJob, prompt: &str, source_key: &str) -> CronAgentOutcome;

    /// 向目标会话提交一次主 turn 注入。
    fn wake_session(
        &self,
        job: &CronJob,
        session_id: &str,
        body: &str,
        now_ms: u64,
    ) -> Result<String, String>;

    /// 把「仍在 Daemon 中执行」的回合交给在途跟踪。
    ///
    /// 默认不支持：测试替身不会产生在途态；返回错误让调用方按「无法跟踪」显式降级，
    /// 而不是把一轮真实执行静默丢掉。
    fn defer_agent_run(&self, _pending: super::inflight::CronInflight) -> Result<(), String> {
        Err("当前 Cron 执行适配器不支持在途回合跟踪".to_owned())
    }

    /// 收养本机遗留的在途回合（进程重启后由下一个调度者接续）。
    fn adopt_agent_runs(&self) -> Result<usize, String> {
        Ok(0)
    }
}

pub(crate) fn local_cron_session_key(job: &CronJob) -> String {
    format!("{CRON_AGENT_DESTINATION_PREFIX}{}", job.job_id)
}

pub(crate) fn execute_local_cron_agent(
    config_path: &Path,
    axon_root: &Path,
    job: &CronJob,
    prompt: &str,
    source_key: &str,
) -> CronAgentOutcome {
    // 任务自己的一轮落进它自己的 cron 会话：绝不落到该 Workspace 最近活跃的 primary
    // 会话（那是用户的对话）。会话标识按 `job_id` 稳定解析，重复运行复用同一条。
    let session = match resolve_cron_session(config_path, job, axon_root, axon_time::unix_now_ms())
    {
        Ok(session) => session,
        Err(error) => return CronAgentOutcome::Failed(error),
    };
    let cwd = job.workdir.as_deref().map(Path::new).unwrap_or(axon_root);
    let interaction = match prepare_background_interaction_with_source(
        &session,
        cwd,
        Some(config_path),
        CRON_AGENT_CHANNEL,
        &local_cron_session_key(job),
        prompt,
        axon_time::unix_now_ms(),
        Some(CRON_AGENT_CLIENT),
        Some(source_key.to_owned()),
    ) {
        Ok(prepared) => prepared.interaction,
        Err(error) => return CronAgentOutcome::Failed(error),
    };
    // 必须按 Daemon 回执的 canonical 标识观察：幂等命中既有行时，提交时的局部标识与
    // 服务端 durable 事件的 `interactionId` 不是同一个值。
    let (_, canonical_id) = match submit_daemon_interaction(&interaction, cwd, Some(config_path)) {
        Ok(receipt) => receipt,
        Err(error) => return CronAgentOutcome::Failed(error),
    };
    let observed = axon_domain::InteractionRecord {
        interaction_id: canonical_id.clone(),
        ..interaction
    };
    let pending_interaction = observed.clone();
    let output = observe_daemon_interaction(
        observed,
        Some(config_path),
        crate::constants::DAEMON_TURN_WAIT_LIMIT,
        &|| false,
        None,
    );
    /*
     * 中断以服务端终态为准。
     *
     * 被停下的一轮同样会落 `turn_completed`，订阅回执里带着一句收口正文；只看 `Ok`/`Err`
     * 会把一次没有结果的运行记成成功。终态查询读不到时按未中断处理，沿用既有成败口径。
     */
    if interaction_ended_interrupted(canonical_id.as_str(), Some(config_path)) {
        return CronAgentOutcome::Interrupted(CRON_INTERRUPTED_REASON.to_owned());
    }
    match output {
        Ok(projection) => CronAgentOutcome::Completed(projection.response),
        Err(error) => {
            /*
             * 前台等待到期不等于执行失败。
             *
             * 服务端 durable 状态仍在推进时，这一轮只是还没收口：把它记成失败会让运行
             * 历史说谎，也可能让同一触发点在下一次调度被当成没跑过。交给在途跟踪。
             */
            if daemon_turn_wait_timed_out(&error) {
                match daemon_interaction_status(canonical_id.as_str(), Some(config_path)) {
                    // Understood 是终态，不是「仍在跑」：用短预算无游标重建订阅回补
                    // durable `turn_completed` 正文，不能让已成功的回合再挂满 600s 或
                    // 被误记成失败。回补仍失败时按空正文成功收口，与在途观察口径一致。
                    Ok(Some(InteractionStatus::Understood)) => {
                        return match observe_daemon_interaction(
                            pending_interaction,
                            Some(config_path),
                            Duration::from_secs(10),
                            &|| false,
                            None,
                        ) {
                            Ok(projection) => CronAgentOutcome::Completed(projection.response),
                            Err(_) => CronAgentOutcome::Completed(String::new()),
                        };
                    }
                    Ok(Some(status)) if interaction_status_in_flight(status) => {
                        return CronAgentOutcome::PendingRun(pending_interaction);
                    }
                    _ => {}
                }
            }
            CronAgentOutcome::Failed(error)
        }
    }
}

/// 只执行任务体、不落账：脚本任务没有 provider 轮，也就没有「中断」这一种收口。
pub(crate) fn run_cron_job(
    adapter: &dyn CronExecutionAdapter,
    job: &CronJob,
    source_key: &str,
) -> CronAgentOutcome {
    if job.no_agent {
        execute_no_agent_job(adapter, job)
            .map_or_else(CronAgentOutcome::Failed, CronAgentOutcome::Completed)
    } else {
        adapter.execute_agent(job, &cron_agent_prompt(job), source_key)
    }
}

/// 提交幂等键：计划触发按「任务 + 触发点」稳定，崩溃重试命中同一回合；
/// 手动触发每次唯一，避免两次手动运行串到同一回合。
pub(super) fn cron_source_key(
    job_id: &str,
    scheduled: bool,
    trigger_at_ms: u64,
    started_at_ms: u64,
) -> String {
    if scheduled {
        format!("cron-run:{job_id}:{trigger_at_ms}")
    } else {
        format!("cron-manual:{job_id}:{started_at_ms}")
    }
}

/// 把执行结论变成运行记录并按唤醒目标投递。
///
/// 在途结论不在这里落账：调用方必须先持久化在途事实，否则重启后无法接续观察。
pub(crate) fn finish_cron_job(
    adapter: &dyn CronExecutionAdapter,
    job: &CronJob,
    started_at_ms: u64,
    outcome: CronAgentOutcome,
) -> axon_domain::CronRunRecord {
    let finished_at_ms = axon_time::unix_now_ms().max(started_at_ms);
    let run_id = run_id(&job.job_id, started_at_ms);
    let (body, conclusion) = match outcome {
        CronAgentOutcome::Completed(body) => (body, CronRunConclusion::Succeeded),
        CronAgentOutcome::Interrupted(reason) => {
            (String::new(), CronRunConclusion::Interrupted(reason))
        }
        CronAgentOutcome::Failed(error) => (String::new(), CronRunConclusion::Failed(error)),
        // 兜底：调用方本该先转在途跟踪；真走到这里也不能把「还在跑」写成成功。
        CronAgentOutcome::PendingRun(_) => (
            String::new(),
            CronRunConclusion::Failed("Daemon 回合仍在执行，尚未落终态".to_owned()),
        ),
    };
    let dispatch = dispatch_wake(adapter, job, &run_id, &body, &conclusion, finished_at_ms);
    let mut dispatch_id = None;
    let dispatch_error = match dispatch {
        Ok(id) => {
            dispatch_id = id;
            None
        }
        Err(error) => Some(error),
    };
    let (success, error_summary) = combine_run_conclusion(&conclusion, dispatch_error);
    axon_domain::CronRunRecord {
        schema_version: job.schema_version,
        run_id,
        job_id: job.job_id.clone(),
        job_revision: job.revision,
        started_at_ms,
        finished_at_ms,
        success,
        interrupted: conclusion.interrupted(),
        agent_executed: !job.no_agent,
        delivery_enqueued: dispatch_id.is_some(),
        stdout_empty: body.trim().is_empty(),
        dispatch_id,
        error_summary,
    }
}

/// 结算后的下一次计划：计划触发推进 `next_run_at_ms`，手动触发只记执行事实。
pub(super) fn next_job_after(
    job: &CronJob,
    scheduled: bool,
    trigger_at_ms: u64,
    finished_at_ms: u64,
) -> Result<CronJob, String> {
    if !scheduled {
        return Ok(job.after_run(finished_at_ms, job.next_run_at_ms, false));
    }
    let schedule = parse_schedule(&job.schedule)?;
    Ok(job.after_run(
        finished_at_ms,
        next_run_from(&schedule, trigger_at_ms, finished_at_ms),
        schedule.is_one_shot(),
    ))
}

/// 把执行结论与投递结果并成运行记录上的成败与摘要。
///
/// 两者同时出问题时必须都留下：只报执行错误会让运维以为失败告警已经发出去了。
fn combine_run_conclusion(
    conclusion: &CronRunConclusion,
    dispatch_error: Option<String>,
) -> (bool, Option<String>) {
    match (conclusion.summary(), dispatch_error) {
        (None, None) => (true, None),
        (None, Some(error)) => (false, Some(format!("唤醒派发失败：{error}"))),
        (Some(summary), None) => (conclusion.success(), Some(summary)),
        (Some(summary), Some(error)) => (false, Some(format!("{summary}\n唤醒派发失败：{error}"))),
    }
}

fn execute_no_agent_job(
    adapter: &dyn CronExecutionAdapter,
    job: &CronJob,
) -> Result<String, String> {
    let script = job
        .script
        .as_deref()
        .ok_or_else(|| "no-agent cron 缺少 script".to_owned())?;
    match script {
        MEMORY_CONSOLIDATION_CRON_SCRIPT => {
            run_memory_consolidation_once(adapter.config_path())?;
            Ok(String::new())
        }
        USAGE_ROLLUP_CRON_SCRIPT => {
            run_usage_rollup_once(adapter.config_path())?;
            Ok(String::new())
        }
        PRICING_SYNC_CRON_SCRIPT => {
            run_pricing_sync_once(adapter.config_path())?;
            Ok(String::new())
        }
        SESSION_CLEANUP_CRON_SCRIPT => {
            let report = run_session_cleanup_once(adapter.config_path())?;
            serde_json::to_string(&report)
                .map_err(|error| format!("序列化 Cleanup 报告失败：{error}"))
        }
        SESSION_CLEANUP_DRY_RUN_CRON_SCRIPT => {
            let report = run_session_cleanup(adapter.config_path(), true)?;
            serde_json::to_string(&report)
                .map_err(|error| format!("序列化 Cleanup 报告失败：{error}"))
        }
        _ => execute_shell_job(job, script),
    }
}

fn execute_shell_job(job: &CronJob, script: &str) -> Result<String, String> {
    // 有界执行：并发排空、双流字节上限与整棵进程树超时回收都在 script 模块内完成。
    let stdout = super::script::execute_script(script, job.workdir.as_deref().map(Path::new))?;
    Ok(stdout.trim().to_owned())
}

fn cron_agent_prompt(job: &CronJob) -> String {
    let skills = if job.skills.is_empty() {
        "无显式 skills".to_owned()
    } else {
        job.skills.join(", ")
    };
    format!(
        "{CRON_AGENT_POLICY}\n\n任务名称：{}\n任务 ID：{}\n计划表达式：{}\n显式 skills：{}\n\n任务正文：\n{}",
        job.name, job.job_id, job.schedule, skills, job.prompt
    )
}

pub(super) fn run_id(job_id: &str, started_at_ms: u64) -> String {
    let source = format!("{job_id}:{started_at_ms}");
    format!("cron-run-{}", sha256_hex_prefix(source.as_bytes(), 16))
}

#[cfg(test)]
mod tests {

    /// 计划触发的提交幂等键必须只由「任务 + 触发点」决定：进程在提交后、在途事实
    /// 落库前崩溃时，重试要命中同一回合，而不是把同一触发点再执行一遍。
    #[test]
    fn cron_source_key_is_stable_per_scheduled_trigger() {
        assert_eq!(
            cron_source_key("job-1", true, 100, 200),
            cron_source_key("job-1", true, 100, 999),
            "同一触发点的重试必须复用同一来源键"
        );
        assert_ne!(
            cron_source_key("job-1", false, 100, 200),
            cron_source_key("job-1", false, 100, 201),
            "手动触发每次唯一，两次手动运行不得串到同一回合"
        );
    }
    use std::sync::Mutex;

    use axon_domain::{CronJobInput, CronWakeTarget};

    use super::*;

    /// 执行一次 Cron 并按任务的显式唤醒目标派发结果（测试用便捷组合）。
    fn execute_cron_job(
        adapter: &dyn CronExecutionAdapter,
        job: &CronJob,
        started_at_ms: u64,
    ) -> axon_domain::CronRunRecord {
        let source_key = cron_source_key(
            &job.job_id,
            true,
            job.next_run_at_ms.unwrap_or(started_at_ms),
            started_at_ms,
        );
        let outcome = run_cron_job(adapter, job, &source_key);
        finish_cron_job(adapter, job, started_at_ms, outcome)
    }

    /// 记录派发动作的测试 adapter；不触达任何外部系统。
    struct RecordingAdapter {
        root: std::path::PathBuf,
        agent_outcome: CronAgentOutcome,
        turns: Mutex<Vec<(String, String)>>,
    }

    impl RecordingAdapter {
        fn new(agent_outcome: CronAgentOutcome) -> Self {
            Self {
                root: axon_test_support::test_temp_root(),
                agent_outcome,
                turns: Mutex::new(Vec::new()),
            }
        }
    }

    impl CronExecutionAdapter for RecordingAdapter {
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
            self.agent_outcome.clone()
        }

        fn wake_session(
            &self,
            _job: &CronJob,
            session_id: &str,
            body: &str,
            _now_ms: u64,
        ) -> Result<String, String> {
            self.turns
                .lock()
                .expect("回合锁应可用")
                .push((session_id.to_owned(), body.to_owned()));
            Ok("interaction-test".to_owned())
        }
    }

    #[test]
    fn agent_error_is_preserved_without_private_truncation() {
        const ERROR_CHARS: usize = 3_000;

        let adapter = RecordingAdapter::new(CronAgentOutcome::Failed("x".repeat(ERROR_CHARS)));
        let job = job_with_wake("cron-agent-error", None, false);

        let run = execute_cron_job(&adapter, &job, 2);

        assert!(!run.success);
        assert_eq!(
            run.error_summary.as_deref().map(str::len),
            Some(ERROR_CHARS)
        );
    }

    #[test]
    fn silent_job_never_dispatches_without_declared_wake() {
        let adapter = RecordingAdapter::new(CronAgentOutcome::Completed("维护完成".to_owned()));
        let job = job_with_wake("cron-silent", None, false);

        let run = execute_cron_job(&adapter, &job, 2);

        assert!(run.success);
        assert!(!run.interrupted);
        assert!(!run.delivery_enqueued);
        assert!(run.dispatch_id.is_none());
        assert!(adapter.turns.lock().expect("回合锁应可用").is_empty());
    }

    #[test]
    fn session_wake_injects_turn_into_declared_session() {
        let adapter = RecordingAdapter::new(CronAgentOutcome::Completed("已生成报告".to_owned()));
        let job = job_with_wake(
            "cron-session",
            Some(CronWakeTarget::Session {
                session_id: "session-01ARZ3NDEKTSV4RRFFQ69G5FAV".to_owned(),
            }),
            false,
        );

        let run = execute_cron_job(&adapter, &job, 2);

        assert!(run.success);
        assert_eq!(run.dispatch_id.as_deref(), Some("interaction-test"));
        let turns = adapter.turns.lock().expect("回合锁应可用");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].0, "session-01ARZ3NDEKTSV4RRFFQ69G5FAV");
        assert!(turns[0].1.contains("已执行完成"));
        assert!(turns[0].1.contains("结果摘要"));
    }

    #[test]
    fn failed_run_still_wakes_declared_target() {
        let adapter = RecordingAdapter::new(CronAgentOutcome::Failed("凭证缺失".to_owned()));
        let job = job_with_wake(
            "cron-failed-wake",
            Some(CronWakeTarget::Session {
                session_id: "session-01ARZ3NDEKTSV4RRFFQ69G5FAV".to_owned(),
            }),
            false,
        );

        let run = execute_cron_job(&adapter, &job, 2);

        assert!(!run.success);
        assert!(!run.interrupted, "普通失败不能被记成中断");
        assert_eq!(run.error_summary.as_deref(), Some("凭证缺失"));
        assert!(run.delivery_enqueued);
        assert_eq!(
            adapter.turns.lock().expect("回合锁应可用").len(),
            1,
            "失败也必须告知，否则用户无法判断任务是否触发"
        );
    }

    /// 被用户停下的这一次运行既不算成功也不算故障：记录标 interrupted，通知说人话。
    #[test]
    fn interrupted_run_is_recorded_as_interrupted_and_still_wakes_target() {
        let adapter = RecordingAdapter::new(CronAgentOutcome::Interrupted(
            CRON_INTERRUPTED_REASON.to_owned(),
        ));
        let job = job_with_wake(
            "cron-interrupted",
            Some(CronWakeTarget::Session {
                session_id: "session-01ARZ3NDEKTSV4RRFFQ69G5FAV".to_owned(),
            }),
            false,
        );

        let run = execute_cron_job(&adapter, &job, 2);

        assert!(!run.success, "中断不是成功");
        assert!(run.interrupted, "运行记录必须标出这是一次中断");
        assert_eq!(run.error_summary.as_deref(), Some("已按用户请求停止"));
        assert!(run.stdout_empty);
        assert!(
            run.delivery_enqueued,
            "中断同样要派发：用户需要知道这次运行被停过"
        );
        let turns = adapter.turns.lock().expect("回合锁应可用");
        assert_eq!(turns.len(), 1);
        assert!(
            turns[0]
                .1
                .contains("本次运行已按用户请求停止，未产生结果。")
        );
        assert!(
            !turns[0].1.contains("本次执行失败"),
            "中断不能写成失败：{}",
            turns[0].1
        );
    }

    fn job_with_wake(job_id: &str, wake: Option<CronWakeTarget>, no_agent: bool) -> CronJob {
        CronJob::new(
            CronJobInput {
                job_id: job_id.to_owned(),
                name: "测试".to_owned(),
                schedule: "interval:1h".to_owned(),
                prompt: if no_agent {
                    String::new()
                } else {
                    "执行任务".to_owned()
                },
                skills: Vec::new(),
                wake,
                workdir: None,
                no_agent,
                script: None,
            },
            1,
            Some(2),
        )
        .expect("任务应有效")
    }
}
