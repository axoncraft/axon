//! Memory 导入、导出与一致性修复执行面。
//!
//! CLI 只负责解析子命令并把输出转交给用户；本 crate 负责 ref-only
//! import/export、同步审计、签名加密和物理投影一致性修复。

use std::path::Path;

use axon_agent_runtime::MemoryOrchestrator;
use axon_config::AxonConfig;
pub(crate) use axon_display::display_path;
use axon_time::unix_now_ms;
use serde::Serialize;

#[path = "operations/consistency.rs"]
mod consistency;
#[path = "operations/export.rs"]
mod export;
#[path = "operations/import.rs"]
mod import;
#[path = "operations/sync_audit.rs"]
mod sync_audit;
#[path = "operations/sync_encryption.rs"]
mod sync_encryption;
#[path = "operations/sync_signature.rs"]
mod sync_signature;
#[path = "operations/view.rs"]
mod view;

pub use consistency::{MemoryConsistencyCommand, run_memory_consistency};
pub use export::{MemoryExportCommand, run_memory_export};
pub use import::{MemoryImportCommand, run_memory_import};

const MEMORY_OPS_DEFAULT_LIMIT: usize = 16;
const MEMORY_EXPORT_SCHEMA_VERSION: u32 = 3;
const MEMORY_EXPORT_DIGEST_ALGORITHM: &str = "sha256:records-v2";

/// Memory ops 输出格式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MemoryOpsOutputFormat {
    /// 人类可读文本。
    #[default]
    Text,
    /// JSON 输出。
    Json,
}

/// Memory ops 执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryOpsResult {
    /// 进程退出码。
    pub exit_code: u8,
    /// stdout 内容。
    pub stdout: String,
    /// stderr 内容。
    pub stderr: String,
}

/// Memory ops 运行上下文。
pub struct MemoryOpsContext {
    pub(crate) orchestrator: MemoryOrchestrator,
}

/// 打开 Memory ops 上下文。
pub fn open_memory_ops_context(
    config_path: &Path,
    config: &AxonConfig,
) -> Result<MemoryOpsContext, String> {
    // 统一复用进程级共享 orchestrator，与召回/写入/巩固共用 Tantivy 写者，
    // 避免 session cleanup 或 memory ops 另建写者时撞 `.tantivy-writer.lock`。
    let orchestrator = axon_memory_read::init_memory_orchestrator(config_path, config)
        .map_err(|error| format!("memory orchestrator unavailable: {error}"))?;
    Ok(MemoryOpsContext { orchestrator })
}

fn cli_error(message: impl Into<String>) -> MemoryOpsResult {
    MemoryOpsResult {
        exit_code: 2,
        stdout: String::new(),
        stderr: format!("error: {}\n", message.into()),
    }
}

fn json_result(value: &impl Serialize) -> MemoryOpsResult {
    match serde_json::to_string(value) {
        Ok(line) => MemoryOpsResult {
            exit_code: 0,
            stdout: format!("{line}\n"),
            stderr: String::new(),
        },
        Err(_) => cli_error("JSON 序列化失败"),
    }
}

fn bounded_limit(limit: Option<usize>) -> Result<usize, &'static str> {
    let limit = limit.unwrap_or(MEMORY_OPS_DEFAULT_LIMIT);
    if limit == 0 {
        return Err("memory limit 必须大于 0");
    }
    Ok(limit)
}

fn now_ms() -> u64 {
    unix_now_ms()
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
