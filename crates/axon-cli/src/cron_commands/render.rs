//! `axon cron` 的文本输出：带表头、本地时间与执行记录明细，避免泄漏 Rust 调试格式。

use std::fmt::Write as _;

use axon_domain::CronRunRecord;

use crate::{CliRunResult, OutputFormat, management_commands::json_result};

use super::inspect::{CronDetailReport, CronInspectReport, CronMatchesReport};
use super::report::{CronJobView, CronReport};

const NO_VALUE: &str = "无";

pub(super) fn render_cron(format: OutputFormat, report: &CronReport) -> CliRunResult {
    match format {
        OutputFormat::Json => json_result(report),
        OutputFormat::Text => CliRunResult {
            exit_code: 0,
            stdout: cron_text(report),
            stderr: String::new(),
        },
    }
}

pub(super) fn render_inspect(format: OutputFormat, report: &CronInspectReport) -> CliRunResult {
    match format {
        OutputFormat::Json => json_result(report),
        OutputFormat::Text => CliRunResult {
            exit_code: 0,
            stdout: inspect_text(report),
            stderr: String::new(),
        },
    }
}

fn cron_text(report: &CronReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Axon Cron: {}（{}）",
        report.status,
        status_label(report.status)
    );
    let _ = writeln!(out, "- 存储: {}", report.store_path);
    let _ = writeln!(
        out,
        "- 任务: total={} listed={}",
        report.total_jobs, report.listed_jobs
    );
    let _ = writeln!(
        out,
        "- 执行: executed={} success={} failed={} deferred={}",
        report.executed_jobs, report.success_runs, report.failed_runs, report.deferred_runs
    );
    let _ = writeln!(out, "- 跳过: {}", report.skipped_jobs);
    let _ = writeln!(out, "- 投递: {}", report.delivery_executed);
    out.push('\n');
    write_jobs_table(&mut out, &report.jobs);
    if !report.runs.is_empty() {
        out.push('\n');
        write_runs_table(&mut out, &report.runs);
    }
    out
}

fn inspect_text(report: &CronInspectReport) -> String {
    match report {
        CronInspectReport::Detail(detail) => detail_text(detail),
        CronInspectReport::Matches(matches) => matches_text(matches),
    }
}

fn detail_text(detail: &CronDetailReport) -> String {
    let mut out = String::new();
    let job = &detail.job.job;
    let _ = writeln!(out, "Cron 任务: {}（{}）", job.name, job.job_id);
    let _ = writeln!(out, "  status: {}", job.status);
    let _ = writeln!(out, "  running: {}", detail.job.running);
    let _ = writeln!(
        out,
        "  type: {}",
        if job.no_agent {
            "script/no-agent"
        } else {
            "agent"
        }
    );
    let _ = writeln!(out, "  system: {}", job.system);
    let _ = writeln!(out, "  schedule: {}", job.schedule);
    let _ = writeln!(out, "  next_run: {}", format_time_ms(job.next_run_at_ms));
    let _ = writeln!(out, "  last_run: {}", format_time_ms(job.last_run_at_ms));
    let _ = writeln!(out, "  wake: {}", job.wake.as_deref().unwrap_or(NO_VALUE));
    let _ = writeln!(
        out,
        "  session_id: {}",
        detail.job.session_id.as_deref().unwrap_or(NO_VALUE)
    );
    let _ = writeln!(
        out,
        "  workdir: {}",
        job.workdir.as_deref().unwrap_or(NO_VALUE)
    );
    let _ = writeln!(
        out,
        "  skills: {}",
        if job.skills.is_empty() {
            NO_VALUE.to_owned()
        } else {
            job.skills.join(", ")
        }
    );
    let _ = writeln!(
        out,
        "  prompt: {}",
        if job.prompt.trim().is_empty() {
            NO_VALUE
        } else {
            job.prompt.as_str()
        }
    );
    let _ = writeln!(
        out,
        "  script: {}",
        job.script
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(NO_VALUE)
    );
    let _ = writeln!(out, "  revision: {}", job.revision);
    let _ = writeln!(out, "  created_at: {}", format_local_ms(job.created_at_ms));
    let _ = writeln!(out, "  updated_at: {}", format_local_ms(job.updated_at_ms));
    out.push('\n');
    if detail.runs.is_empty() {
        if detail.run_total == 0 {
            let _ = writeln!(out, "执行记录: 无");
        } else {
            let _ = writeln!(out, "执行记录: 共 {} 条（本次未列出）", detail.run_total);
        }
    } else {
        let _ = writeln!(
            out,
            "执行记录: 显示最近 {} 条 / 共 {} 条",
            detail.runs.len(),
            detail.run_total
        );
        write_runs_table(&mut out, &detail.runs);
    }
    out
}

fn matches_text(matches: &CronMatchesReport) -> String {
    let mut out = String::new();
    let shown = matches.jobs.len();
    match matches.query.as_deref() {
        Some(query) => {
            let _ = writeln!(
                out,
                "按关键词「{query}」匹配到 {} 个 Cron 任务（显示 {} 个）",
                matches.total, shown
            );
        }
        None => {
            let _ = writeln!(
                out,
                "Cron 任务概览: 共 {} 个（显示 {} 个）",
                matches.total, shown
            );
        }
    }
    if matches.total > shown {
        let _ = writeln!(out, "（仅显示前 {shown} 个，可用 --limit 调整上限）");
    }
    write_jobs_table(&mut out, &matches.jobs);
    if shown > 0 {
        out.push('\n');
        let _ = writeln!(
            out,
            "用完整 job_id 执行 axon cron inspect <JOB_ID> 查看配置详情、状态与执行记录。"
        );
    }
    out
}

fn write_jobs_table(out: &mut String, jobs: &[CronJobView]) {
    if jobs.is_empty() {
        let _ = writeln!(out, "（没有匹配的任务）");
        return;
    }
    let _ = writeln!(
        out,
        "job_id\tname\tstatus\tschedule\tnext_run\tlast_run\tno_agent\twake"
    );
    for job in jobs {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            cell(&job.job_id),
            cell(&job.name),
            cell(&job.status),
            cell(&job.schedule),
            format_time_ms(job.next_run_at_ms),
            format_time_ms(job.last_run_at_ms),
            job.no_agent,
            job.wake
                .as_deref()
                .map_or_else(|| NO_VALUE.to_owned(), cell)
        );
    }
}

fn write_runs_table(out: &mut String, runs: &[CronRunRecord]) {
    let _ = writeln!(
        out,
        "run_id\tjob_id\tstarted\tfinished\tduration_ms\tresult\terror"
    );
    for run in runs {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            cell(&run.run_id),
            cell(&run.job_id),
            format_local_ms(run.started_at_ms),
            format_local_ms(run.finished_at_ms),
            run.finished_at_ms.saturating_sub(run.started_at_ms),
            run_result(run),
            run.error_summary
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .map_or_else(|| "-".to_owned(), cell)
        );
    }
}

fn status_label(status: &str) -> &'static str {
    match status {
        "cron_created" => "已创建",
        "cron_updated" => "已更新",
        "cron_ready" => "已查询",
        "cron_status_updated" => "状态已更新",
        "cron_run_ready" => "手动执行完成",
        "cron_tick_ready" => "到期扫描完成",
        _ => "完成",
    }
}

fn run_result(run: &CronRunRecord) -> &'static str {
    if run.interrupted {
        "interrupted"
    } else if run.success {
        "success"
    } else {
        "failed"
    }
}

/// 表格单元格：制表符与换行替换为空格，保证一行一条记录。
fn cell(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            '\t' | '\r' | '\n' => ' ',
            _ => ch,
        })
        .collect()
}

fn format_time_ms(ms: Option<u64>) -> String {
    ms.map_or_else(|| NO_VALUE.to_owned(), format_local_ms)
}

fn format_local_ms(ms: u64) -> String {
    use chrono::TimeZone as _;
    i64::try_from(ms)
        .ok()
        .and_then(|value| chrono::Local.timestamp_millis_opt(value).single())
        .map_or_else(
            || format!("{ms}ms"),
            |time| time.format("%Y-%m-%d %H:%M:%S").to_string(),
        )
}
