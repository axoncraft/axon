use clap::Args;
use serde_json::json;

use crate::{CliRunResult, OutputFormat, management_commands::cli_error};

use super::render::render_value;
use super::{MEMORY_STATUS_READY, MemoryCliContext, now_ms};

/// `axon memory forget` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemoryForgetCommand {
    /// 要遗忘的卡片 ID（移入 `.trash/`，退出召回与列表）。
    pub memory_id: u64,
}

/// `axon memory archive` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemoryArchiveCommand {
    /// 要归档（或恢复）的卡片 ID。
    pub memory_id: u64,
    /// 取消归档，恢复为活跃卡片。
    #[arg(long)]
    pub unarchive: bool,
}

pub(super) fn run_memory_forget(
    format: OutputFormat,
    context: &MemoryCliContext,
    command: &MemoryForgetCommand,
) -> CliRunResult {
    if command.memory_id == 0 {
        return cli_error("memory_id 必须是正整数");
    }
    match context
        .orchestrator
        .forget_card(command.memory_id, now_ms())
    {
        Ok(()) => render_value(
            format,
            &json!({
                "status": "memory_forgotten",
                "memoryId": command.memory_id.to_string(),
            }),
        ),
        Err(error) => cli_error(error.to_string()),
    }
}

pub(super) fn run_memory_archive(
    format: OutputFormat,
    context: &MemoryCliContext,
    command: &MemoryArchiveCommand,
) -> CliRunResult {
    if command.memory_id == 0 {
        return cli_error("memory_id 必须是正整数");
    }
    let result = if command.unarchive {
        context
            .orchestrator
            .unarchive_card(command.memory_id, now_ms())
    } else {
        context
            .orchestrator
            .archive_card(command.memory_id, now_ms())
    };
    match result {
        Ok(_) => render_value(
            format,
            &json!({
                "status": MEMORY_STATUS_READY,
                "action": if command.unarchive { "unarchived" } else { "archived" },
                "memoryId": command.memory_id.to_string(),
            }),
        ),
        Err(error) => cli_error(error.to_string()),
    }
}
