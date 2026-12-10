//! `axon debug session repair --repack`：存量碎片事件日志的离线重排报告。
//!
//! 单独成文件是因为 `session_repair.rs` 已接近 700 行硬限；判定、备份与报告口径都与另外两条
//! 子能力一致，因此复用父模块的 `target_logs`（选日志）与 `backup_log`（写备份）。

use axon_domain::DaemonSessionId;
use axon_session::SqliteRuntimeStore;

use super::{RepairMode, backup_log, target_logs};
use crate::session_commands::session_repair_report::{
    RepackReport, RepackSessionReport, report_status,
};

/// 离线重排碎片事件日志的报告：逐会话给出是否值得重排、重排前后的帧数与字节、回填轮数。
///
/// 判定与清理任务同一个口径（`FrameIndexStats::needs_repack`）：只读索引里的帧体积与归属
/// 标签，不解压数据帧。索引缺失或过期时无法判定碎片度，dry-run 如实说明，`--apply` 仍按
/// 操作者意图执行（重排会顺带重建索引）：这类老日志正是最需要处理的一批。
pub(super) fn repack_report(
    store: &SqliteRuntimeStore,
    session: Option<&str>,
    dry_run: bool,
) -> Result<RepackReport, String> {
    let (logs, mut warnings) = target_logs(store, session)?;
    let mut sessions = Vec::with_capacity(logs.len());
    let mut repackable_sessions = 0usize;
    let mut repacked_sessions = 0usize;
    let mut reclaimed_bytes = 0u64;
    let mut backfilled_turns = 0usize;
    for target in &logs {
        let log_path = target.path();
        let session_id = target.session_id.clone();
        let bytes_before = std::fs::metadata(&log_path).map_or(0, |meta| meta.len());
        let stats = axon_eventlog::inspect_index_stats(&log_path).ok().flatten();
        let (frames_before, needs_repack) = match &stats {
            Some(stats) => (Some(stats.frame_count), stats.needs_repack()),
            None => (None, true),
        };
        let mut entry = RepackSessionReport {
            session_id: session_id.clone(),
            log_path: log_path.display().to_string(),
            frames_before,
            frames_after: None,
            bytes_before,
            bytes_after: None,
            backfilled_turns: 0,
            verdict: if needs_repack {
                "would_repack"
            } else {
                "clean"
            },
            backup_path: None,
            error: None,
        };
        if needs_repack {
            repackable_sessions = repackable_sessions.saturating_add(1);
        }
        if !needs_repack || dry_run {
            sessions.push(entry);
            continue;
        }
        let Ok(id) = DaemonSessionId::new(session_id.clone()) else {
            entry.verdict = "failed";
            entry.error = Some(format!("会话标识非法：{session_id}"));
            sessions.push(entry);
            continue;
        };
        // 重写本身是原子替换；仍先留一份备份，让操作者对存量日志这一步可回退。
        match backup_log(&log_path) {
            Ok(backup) => entry.backup_path = Some(backup.display().to_string()),
            Err(error) => {
                entry.verdict = "failed";
                entry.error = Some(error);
                sessions.push(entry);
                continue;
            }
        }
        match store.repack_event_log(&id) {
            Ok(Some(report)) => {
                entry.verdict = "repacked";
                entry.frames_after = Some(report.frames_after);
                entry.bytes_after = Some(report.bytes_after);
                entry.backfilled_turns = report.backfilled_turns;
                repacked_sessions = repacked_sessions.saturating_add(1);
                reclaimed_bytes = reclaimed_bytes.saturating_add(report.reclaimed_bytes());
                backfilled_turns = backfilled_turns.saturating_add(report.backfilled_turns);
            }
            Ok(None) => {
                entry.verdict = "skipped";
                if let Some(backup) = entry.backup_path.take() {
                    let _ = std::fs::remove_file(backup);
                }
                warnings.push(format!(
                    "会话 {session_id} 的重排被跳过：日志为空、期间被追加或超过单次重排体积上限"
                ));
            }
            Err(error) => {
                entry.verdict = "failed";
                entry.error = Some(error.to_string());
                if let Some(backup) = entry.backup_path.take() {
                    let _ = std::fs::remove_file(backup);
                }
            }
        }
        sessions.push(entry);
    }
    let failed = sessions.iter().any(|item| item.error.is_some());
    Ok(RepackReport {
        status: report_status(dry_run, failed),
        mode: RepairMode::Repack.as_str(),
        dry_run,
        events_root: store.events_root().display().to_string(),
        scanned_sessions: logs.len(),
        repackable_sessions,
        repacked_sessions,
        reclaimed_bytes,
        backfilled_turns,
        sessions,
        warnings,
    })
}
