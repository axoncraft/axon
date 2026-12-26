//! `axon cron inspect`：任务配置详情、运行状态、最近执行记录与关键词模糊搜索。

use axon_domain::{CronJob, CronRunRecord};
use serde::Serialize;

use crate::{CliRunResult, OutputFormat, management_commands::cli_error};

use super::{
    args::CronInspectCommand,
    execution::CronExecutionAdapter,
    render::render_inspect,
    report::{CronJobView, job_view},
    repository::CronRepository,
    search::matches_job,
};

const INSPECT_STATUS_READY: &str = "cron_ready";
const INSPECT_MAX_LIMIT: usize = 100;
const INSPECT_MAX_RUNS: usize = 100;

/// `inspect` 的两种结果形态：单个任务详情或任务列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(super) enum CronInspectReport {
    Detail(CronDetailReport),
    Matches(CronMatchesReport),
}

/// 单个任务的配置详情、运行状态与最近执行记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CronDetailReport {
    pub(super) status: &'static str,
    pub(super) store_path: String,
    /// 触发本次详情的查询词；按完整 job_id 或唯一模糊命中时给出。
    pub(super) query: Option<String>,
    pub(super) job: CronJobDetail,
    pub(super) runs: Vec<CronRunRecord>,
    pub(super) run_total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CronJobDetail {
    #[serde(flatten)]
    pub(super) job: CronJobView,
    /// 是否已认领执行（含 Daemon 在途回合的认领租约）。
    pub(super) running: bool,
    /// 任务绑定的 cron 会话标识。
    pub(super) session_id: Option<String>,
}

/// 关键词搜索或概览返回的任务列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CronMatchesReport {
    pub(super) status: &'static str,
    pub(super) store_path: String,
    /// 搜索关键词；无参概览时为 `None`。
    pub(super) query: Option<String>,
    pub(super) total: usize,
    pub(super) jobs: Vec<CronJobView>,
}

pub(super) fn run_inspect(
    adapter: &dyn CronExecutionAdapter,
    command: &CronInspectCommand,
    format: OutputFormat,
) -> CliRunResult {
    match inspect(adapter, command) {
        Ok(report) => render_inspect(format, &report),
        Err(error) => cli_error(error),
    }
}

fn inspect(
    adapter: &dyn CronExecutionAdapter,
    command: &CronInspectCommand,
) -> Result<CronInspectReport, String> {
    if command.limit == 0 || command.limit > INSPECT_MAX_LIMIT {
        return Err(format!("--limit 必须在 1..={INSPECT_MAX_LIMIT} 范围内"));
    }
    if command.runs > INSPECT_MAX_RUNS {
        return Err(format!("--runs 必须在 0..={INSPECT_MAX_RUNS} 范围内"));
    }
    let repository = CronRepository::open(adapter.axon_root())?;
    let store_path = axon_display::display_path(repository.path());
    let Some(query) = command
        .query
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return overview(&repository, store_path, command.limit);
    };
    if let Some(job) = repository.find_job_any_status(query)? {
        return detail(
            &repository,
            store_path,
            Some(query.to_owned()),
            &job,
            command.runs,
        );
    }
    let mut matched: Vec<CronJob> = repository
        .jobs(false)?
        .into_iter()
        .filter(|job| matches_job(job, query))
        .collect();
    match matched.len() {
        0 => Err(format!(
            "未找到匹配的 Cron 任务：{query}（可用 axon cron list 查看全部任务）"
        )),
        1 => {
            let job = matched.remove(0);
            detail(
                &repository,
                store_path,
                Some(query.to_owned()),
                &job,
                command.runs,
            )
        }
        _ => {
            let total = matched.len();
            matched.truncate(command.limit);
            Ok(CronInspectReport::Matches(CronMatchesReport {
                status: INSPECT_STATUS_READY,
                store_path,
                query: Some(query.to_owned()),
                total,
                jobs: matched.iter().map(job_view).collect(),
            }))
        }
    }
}

fn overview(
    repository: &CronRepository,
    store_path: String,
    limit: usize,
) -> Result<CronInspectReport, String> {
    let mut jobs = repository.jobs(false)?;
    let total = jobs.len();
    jobs.truncate(limit);
    Ok(CronInspectReport::Matches(CronMatchesReport {
        status: INSPECT_STATUS_READY,
        store_path,
        query: None,
        total,
        jobs: jobs.iter().map(job_view).collect(),
    }))
}

fn detail(
    repository: &CronRepository,
    store_path: String,
    query: Option<String>,
    job: &CronJob,
    runs_limit: usize,
) -> Result<CronInspectReport, String> {
    let running = repository.is_running(&job.job_id, super::now_ms())?;
    let session_id = repository.session_id(&job.job_id)?;
    let (runs, run_total) = repository.runs_page(&job.job_id, runs_limit, 0)?;
    Ok(CronInspectReport::Detail(CronDetailReport {
        status: INSPECT_STATUS_READY,
        store_path,
        query,
        job: CronJobDetail {
            job: job_view(job),
            running,
            session_id,
        },
        runs,
        run_total,
    }))
}
