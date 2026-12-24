//! `axon debug session repack-threads`：合并 thread 历史里重复落盘的 item 帧。
//!
//! 写放大事故会给存量 thread 留下上百条同身份重复的 `TurnItemsAppended`：投影按身份
//! upsert 结果仍正确，但文件体积被撑到数百 MB，恢复与尾扫都跟着变慢。本命令按 thread
//! 索引筛出时间窗内的会话，在不改投影语义（写前做投影等价守卫）的前提下把重复帧折成一条。

use std::path::Path;

use axon_session::{
    AXON_RUNTIME_DATA_DIR, JsonlThreadEventStore, SqliteRuntimeStore, ThreadIndexSnapshot,
    ThreadItemRepackOutcome, ThreadService,
};
use clap::Args;
use serde::Serialize;

use crate::management_commands::{cli_error, json_result};
use crate::runtime_paths::runtime_axon_root_path;
use crate::{CliRunResult, OutputFormat};

/// 一天的毫秒数。
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// `axon debug session repack-threads` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct SessionRepackThreadsCommand {
    /// 只处理最近这么多天内更新过的 thread；省略时不限时间。
    #[arg(long)]
    pub days: Option<u64>,
    /// 明确执行重写；省略时只出清单（dry-run）。
    #[arg(long)]
    pub apply: bool,
}

/// 报告：逐 thread 结论 + 顶部合计。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RepackThreadsReport {
    /// 结论：`repack_threads_dry_run` / `repack_threads_applied`。
    pub(super) status: &'static str,
    /// 是否只出清单。
    pub(super) dry_run: bool,
    /// thread 分片目录。
    pub(super) threads_root: String,
    /// 时间窗内扫描的 thread 数。
    pub(super) scanned_threads: usize,
    /// 存在可合并帧的 thread 数。
    pub(super) candidate_threads: usize,
    /// 已实际重写的 thread 数。
    pub(super) repacked_threads: usize,
    /// 处理失败的 thread 数。
    pub(super) failed_threads: usize,
    /// 合并掉的 `TurnItemsAppended` 帧合计。
    pub(super) dropped_item_events: usize,
    /// 逐 thread 结论（只列需要关注的：候选、active 跳过与失败）。
    pub(super) threads: Vec<ThreadRepackEntry>,
    /// 扫描过程中的告警。
    pub(super) warnings: Vec<String>,
}

/// 单条 thread 的合并结论。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ThreadRepackEntry {
    /// Thread ID。
    pub(super) thread_id: String,
    /// 结论：`would_repack` / `repacked` / `skipped_active` / `skipped` / `failed`。
    pub(super) verdict: &'static str,
    /// 合并前记录条数。
    pub(super) records_before: usize,
    /// 合并后记录条数。
    pub(super) records_after: usize,
    /// 合并掉的 item 帧数。
    pub(super) dropped_item_events: usize,
    /// 合并前体量（分片 + 正文，字节）。
    pub(super) bytes_before: u64,
    /// 合并后体量（字节）；未执行时为 `None`。
    pub(super) bytes_after: Option<u64>,
    /// 失败原因；成功或 dry-run 时为空。
    pub(super) error: Option<String>,
}

/// `axon debug session repack-threads` 入口。
pub(crate) fn run_session_repack_threads(
    format: OutputFormat,
    config_path: &Path,
    command: &SessionRepackThreadsCommand,
) -> CliRunResult {
    let root = match runtime_axon_root_path(config_path) {
        Ok(root) => root,
        Err(error) => return cli_error(error),
    };
    let report = match build_report(&root, command) {
        Ok(report) => report,
        Err(error) => return cli_error(error),
    };
    let exit_code = u8::from(report.failed_threads > 0);
    match format {
        OutputFormat::Json => {
            let mut result = json_result(&report);
            result.exit_code = exit_code;
            result
        }
        OutputFormat::Text => CliRunResult {
            exit_code,
            stdout: report.to_text(),
            stderr: String::new(),
        },
    }
}

fn build_report(
    root: &Path,
    command: &SessionRepackThreadsCommand,
) -> Result<RepackThreadsReport, String> {
    let store = JsonlThreadEventStore;
    let snapshot = load_thread_index(&store, root)?;
    let cutoff_ms = command
        .days
        .map(|days| axon_time::unix_now_ms().saturating_sub(days.saturating_mul(DAY_MS)));
    let service = ThreadService::new(JsonlThreadEventStore);
    let mut report = RepackThreadsReport {
        status: if command.apply {
            "repack_threads_applied"
        } else {
            "repack_threads_dry_run"
        },
        dry_run: !command.apply,
        threads_root: JsonlThreadEventStore::path(root).display().to_string(),
        scanned_threads: 0,
        candidate_threads: 0,
        repacked_threads: 0,
        failed_threads: 0,
        dropped_item_events: 0,
        threads: Vec::new(),
        warnings: Vec::new(),
    };
    for entry in &snapshot.entries {
        if let Some(cutoff_ms) = cutoff_ms
            && entry.updated_at_ms < cutoff_ms
        {
            continue;
        }
        report.scanned_threads = report.scanned_threads.saturating_add(1);
        let bytes_before = thread_bytes(root, &entry.thread_id);
        match service.plan_thread_item_repack(root, &entry.thread_id) {
            Ok(ThreadItemRepackOutcome::Clean) => {}
            Ok(ThreadItemRepackOutcome::SkippedActive) => {
                report.threads.push(ThreadRepackEntry {
                    thread_id: entry.thread_id.clone(),
                    verdict: "skipped_active",
                    records_before: 0,
                    records_after: 0,
                    dropped_item_events: 0,
                    bytes_before,
                    bytes_after: None,
                    error: None,
                });
            }
            Ok(ThreadItemRepackOutcome::Candidate(plan)) => {
                report.candidate_threads = report.candidate_threads.saturating_add(1);
                report.dropped_item_events = report
                    .dropped_item_events
                    .saturating_add(plan.dropped_item_events);
                if !command.apply {
                    report.threads.push(ThreadRepackEntry {
                        thread_id: entry.thread_id.clone(),
                        verdict: "would_repack",
                        records_before: plan.records_before,
                        records_after: plan.records_after,
                        dropped_item_events: plan.dropped_item_events,
                        bytes_before,
                        bytes_after: None,
                        error: None,
                    });
                    continue;
                }
                match service.repack_thread_items(root, &entry.thread_id) {
                    Ok(true) => {
                        report.repacked_threads = report.repacked_threads.saturating_add(1);
                        forget_thread_turn_facts(root, &entry.thread_id);
                        report.threads.push(ThreadRepackEntry {
                            thread_id: entry.thread_id.clone(),
                            verdict: "repacked",
                            records_before: plan.records_before,
                            records_after: plan.records_after,
                            dropped_item_events: plan.dropped_item_events,
                            bytes_before,
                            bytes_after: Some(thread_bytes(root, &entry.thread_id)),
                            error: None,
                        });
                    }
                    Ok(false) => report.threads.push(ThreadRepackEntry {
                        thread_id: entry.thread_id.clone(),
                        verdict: "skipped",
                        records_before: plan.records_before,
                        records_after: plan.records_after,
                        dropped_item_events: plan.dropped_item_events,
                        bytes_before,
                        bytes_after: None,
                        error: None,
                    }),
                    Err(error) => {
                        report.failed_threads = report.failed_threads.saturating_add(1);
                        report.threads.push(ThreadRepackEntry {
                            thread_id: entry.thread_id.clone(),
                            verdict: "failed",
                            records_before: plan.records_before,
                            records_after: plan.records_after,
                            dropped_item_events: plan.dropped_item_events,
                            bytes_before,
                            bytes_after: None,
                            error: Some(error),
                        });
                    }
                }
            }
            Err(error) => {
                report.failed_threads = report.failed_threads.saturating_add(1);
                report.threads.push(ThreadRepackEntry {
                    thread_id: entry.thread_id.clone(),
                    verdict: "failed",
                    records_before: 0,
                    records_after: 0,
                    dropped_item_events: 0,
                    bytes_before,
                    bytes_after: None,
                    error: Some(error),
                });
            }
        }
    }
    Ok(report)
}

fn load_thread_index(
    store: &JsonlThreadEventStore,
    root: &Path,
) -> Result<ThreadIndexSnapshot, String> {
    if let Some(snapshot) = store
        .read_thread_index(root)
        .map_err(|error| format!("读取 thread 索引失败：{error}"))?
    {
        return Ok(snapshot);
    }
    store
        .rebuild_thread_index(root)
        .map_err(|error| format!("重建 thread 索引失败：{error}"))?;
    store
        .read_thread_index(root)
        .map_err(|error| format!("读取 thread 索引失败：{error}"))?
        .ok_or_else(|| "重建后仍没有 thread 索引".to_owned())
}

fn thread_bytes(root: &Path, thread_id: &str) -> u64 {
    let mut total = JsonlThreadEventStore::thread_body_bytes(root, thread_id).unwrap_or(0);
    if let Ok(paths) = JsonlThreadEventStore::thread_shard_paths(root, thread_id) {
        for path in paths {
            total =
                total.saturating_add(std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0));
        }
    }
    total
}

fn forget_thread_turn_facts(root: &Path, thread_id: &str) {
    let store = SqliteRuntimeStore::from_root(root.join(AXON_RUNTIME_DATA_DIR));
    if let Err(error) = store.delete_thread_turn_facts(thread_id) {
        axon_logger::warning(&format!(
            "轮次事实侧车失效失败（读侧回落尾窗）: thread={thread_id} error={error:?}"
        ));
    }
}

impl RepackThreadsReport {
    fn to_text(&self) -> String {
        let mut out = format!(
            "{}：扫描 {} 条 thread，候选 {} 条，已合并 {} 条，失败 {} 条，合并事件帧 {} 条\n",
            if self.dry_run {
                "thread 历史 item 合并（dry-run，未写文件）"
            } else {
                "thread 历史 item 合并"
            },
            self.scanned_threads,
            self.candidate_threads,
            self.repacked_threads,
            self.failed_threads,
            self.dropped_item_events,
        );
        for entry in &self.threads {
            out.push_str(&format!(
                "  {} thread={} 记录 {}→{} 字节 {}→{}",
                entry.verdict,
                entry.thread_id,
                entry.records_before,
                entry.records_after,
                entry.bytes_before,
                entry
                    .bytes_after
                    .map_or_else(|| "-".to_owned(), |value| value.to_string()),
            ));
            if let Some(error) = &entry.error {
                out.push_str(&format!(" error={error}"));
            }
            out.push('\n');
        }
        for warning in &self.warnings {
            out.push_str(&format!("warning: {warning}\n"));
        }
        out
    }
}
