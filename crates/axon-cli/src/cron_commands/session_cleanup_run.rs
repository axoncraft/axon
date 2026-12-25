//! 会话清理的阶段执行与 Memory 联动。

use std::{path::Path, time::Instant};

use serde_json::json;

use super::SessionCleanupReport;

const CLEANUP_STATUS_COMPLETED: &str = "completed";
const PHASE_COMPLETED: &str = "completed";

pub(super) fn run_session_cleanup(
    config_path: &Path,
    dry_run: bool,
) -> Result<SessionCleanupReport, String> {
    let started = Instant::now();
    let mut report = super::run_session_cleanup_data(config_path, dry_run)?;
    report.memory_consistency_report = Some(run_memory_consistency(config_path, dry_run)?);
    report.status = CLEANUP_STATUS_COMPLETED.to_owned();
    report.phase = PHASE_COMPLETED.to_owned();
    report.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(report)
}

fn run_memory_consistency(config_path: &Path, dry_run: bool) -> Result<serde_json::Value, String> {
    let loaded = axon_config::ConfigLoader::load_from_path(config_path)
        .map_err(|error| format!("加载配置失败：{error:?}"))?;
    let hub = axon_memory::MemoryHub::shared_for_config(config_path, &loaded.config)
        .map_err(|error| format!("初始化 MemoryHub 失败：{error}"))?;
    let diagnostics = hub.all_diagnostics();
    let trash_cleaned = if dry_run {
        0
    } else {
        hub.run_background_maintenance(axon_time::unix_now_ms()).0
    };
    Ok(json!({
        "checked": true,
        "dryRun": dry_run,
        "diagnosticsCount": diagnostics.len(),
        "diagnostics": diagnostics.iter().take(50).map(|d| json!({
            "relativePath": d.relative_path,
            "message": d.message,
        })).collect::<Vec<_>>(),
        "trashCleaned": trash_cleaned,
    }))
}
