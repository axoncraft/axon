//! Cron 命令的公共结果视图：JSON 字段模型与 `report` 投影。

use axon_domain::{CronJob, CronRunRecord, CronWakeTarget};
use serde::Serialize;

use super::execution::CronExecutionAdapter;
use super::repository::CronRepository;

pub(super) const CRON_DEFAULT_LIMIT: usize = 20;
pub(super) const CRON_MAX_LIMIT: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CronReport {
    pub(super) status: &'static str,
    pub(super) store_path: String,
    pub(super) total_jobs: usize,
    pub(super) listed_jobs: usize,
    pub(super) executed_jobs: usize,
    /// 到期但已错过触发点、只顺延未执行的任务数。
    pub(super) skipped_jobs: usize,
    /// 已提交、Daemon 仍在执行、尚未落运行记录的任务数。
    pub(super) deferred_runs: usize,
    pub(super) success_runs: usize,
    pub(super) failed_runs: usize,
    pub(super) delivery_executed: bool,
    pub(super) jobs: Vec<CronJobView>,
    pub(super) runs: Vec<CronRunRecord>,
}

/// 任务配置与生命周期的完整视图；`list`、`create`、`update` 等命令共用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CronJobView {
    pub(super) job_id: String,
    pub(super) name: String,
    pub(super) schedule: String,
    pub(super) status: String,
    pub(super) no_agent: bool,
    pub(super) next_run_at_ms: Option<u64>,
    pub(super) last_run_at_ms: Option<u64>,
    pub(super) revision: u64,
    /// 唤醒目标展示文本；未声明目标时为 `None`。
    pub(super) wake: Option<String>,
    /// 系统内置任务；系统任务不能删除。
    pub(super) system: bool,
    /// Agent 型任务提示词；脚本型任务通常为空。
    pub(super) prompt: String,
    /// 显式加载的 Skill 名称。
    pub(super) skills: Vec<String>,
    pub(super) workdir: Option<String>,
    /// 脚本正文；Agent 型任务为 `None`。
    pub(super) script: Option<String>,
    pub(super) created_at_ms: u64,
    pub(super) updated_at_ms: u64,
}

pub(super) fn report(
    adapter: &dyn CronExecutionAdapter,
    status: &'static str,
    jobs: &[CronJob],
    runs: Vec<CronRunRecord>,
    skipped_jobs: usize,
    deferred_runs: usize,
    delivery_executed: bool,
) -> Result<CronReport, String> {
    let repository = CronRepository::open(adapter.axon_root())?;
    let success_runs = runs.iter().filter(|run| run.success).count();
    let failed_runs = runs.iter().filter(|run| !run.success).count();
    Ok(CronReport {
        status,
        store_path: axon_display::display_path(repository.path()),
        total_jobs: repository.jobs(false)?.len(),
        listed_jobs: jobs.len(),
        executed_jobs: runs.len(),
        skipped_jobs,
        deferred_runs,
        success_runs,
        failed_runs,
        delivery_executed,
        jobs: jobs.iter().map(job_view).collect(),
        runs,
    })
}

pub(super) fn job_view(job: &CronJob) -> CronJobView {
    CronJobView {
        job_id: job.job_id.clone(),
        name: job.name.clone(),
        schedule: job.schedule.clone(),
        status: job.status.as_str().to_owned(),
        no_agent: job.no_agent,
        next_run_at_ms: job.next_run_at_ms,
        last_run_at_ms: job.last_run_at_ms,
        revision: job.revision,
        wake: job.wake.as_ref().map(wake_text),
        system: super::is_system_job(&job.job_id),
        prompt: job.prompt.clone(),
        skills: job.skills.clone(),
        workdir: job.workdir.clone(),
        script: job.script.clone(),
        created_at_ms: job.created_at_ms,
        updated_at_ms: job.updated_at_ms,
    }
}

/// 唤醒目标的命令行展示文本；与 `--wake` 的输入格式一致。
pub(crate) fn wake_text(wake: &CronWakeTarget) -> String {
    match wake {
        CronWakeTarget::Session { session_id } => format!("session:{session_id}"),
    }
}

pub(super) fn bounded_limit(limit: Option<usize>) -> Result<usize, String> {
    let limit = limit.unwrap_or(CRON_DEFAULT_LIMIT);
    if limit == 0 || limit > CRON_MAX_LIMIT {
        return Err(format!("--limit 必须在 1..={CRON_MAX_LIMIT} 范围内"));
    }
    Ok(limit)
}
