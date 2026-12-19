//! CLI 共享 Memory 巩固 Cron 执行入口。

use std::path::Path;

use axon_agent_runtime::{MemoryConsolidationInput, MemoryConsolidationRuntime};
use axon_config::ConfigLoader;

/// 执行一次由常驻 Cron 调度的 Memory 巩固。
///
/// 必须复用进程级共享的 orchestrator 缓存（`axon_memory_read::init_memory_orchestrator`）：
/// 巩固与召回、写入共用同一份 Tantivy `IndexWriter`。若在此另建 `MemoryOrchestrator`，
/// 同进程已持有的 `.tantivy-writer.lock` 会让新写者直接拿到 LockBusy，定时巩固每小时必败。
pub(crate) fn run_memory_consolidation_once(config_path: &Path) -> Result<String, String> {
    let loaded = ConfigLoader::load_from_path(config_path)
        .map_err(|error| format!("Memory 巩固读取配置失败：{error:?}"))?;
    let orchestrator = axon_memory_read::init_memory_orchestrator(config_path, &loaded.config)
        .map_err(|error| format!("Memory 巩固初始化共享运行时失败：{error}"))?;
    let report = MemoryConsolidationRuntime
        .consolidate(&MemoryConsolidationInput {
            orchestrator: &orchestrator,
            now_ms: axon_time::unix_now_ms(),
        })
        .map_err(|error| format!("Memory 巩固执行失败：{error:?}"))?;
    Ok(format!(
        "ttl_cleaned={} archived={} duplicates={} conflicts={} projection_pruned={}",
        report.ttl_cleaned,
        report.low_activity_archived,
        report.duplicate_tombstones,
        report.conflict_archived,
        report.projection_pruned_records
    ))
}
