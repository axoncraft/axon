use std::path::{Path, PathBuf};

use axon_config::{AxonConfig, ConfigLoader};
pub(super) use axon_display::display_path;
use axon_memory::{MemoryArchiveStatus, MemoryCardRecord, MemoryHub};
use axon_time::unix_now_ms;
use clap::{Args, Subcommand, ValueEnum};

use crate::{
    CliRunResult, OutputFormat,
    management_commands::{cli_config_error, cli_error, resolved_config_path},
    run_commands::load_run_env_file,
    setup_commands::env_path_for_config,
};

mod bench;
mod consolidate;
mod core_commands;
mod export;
mod governance;
mod inspect;
mod quality;
mod render;
mod view;
mod write_command;

pub use bench::MemoryBenchCommand;
pub use consolidate::MemoryConsolidateCommand;
pub use core_commands::{MemoryDoctorCommand, MemoryListCommand, MemorySearchCommand};
pub use export::MemoryExportCommand;
pub use governance::{MemoryArchiveCommand, MemoryForgetCommand};
use governance::{run_memory_archive, run_memory_forget};
pub use inspect::MemoryInspectCommand;
pub use quality::MemoryQualityCommand;
pub use write_command::MemoryWriteCommand;

use bench::run_memory_bench;
use consolidate::run_memory_consolidate;
use core_commands::{run_memory_doctor, run_memory_list, run_memory_search, run_memory_stats};
use export::run_memory_export;
use inspect::run_memory_inspect;
use quality::run_memory_quality;
use write_command::run_memory_write;

const MEMORY_CLI_DEFAULT_LIMIT: usize = 16;
const MEMORY_STATUS_READY: &str = "memory_ready";

/// `axon memory` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemoryCommand {
    /// memory 子命令。
    #[command(subcommand)]
    pub command: Option<MemorySubcommand>,
}

/// `axon memory` 子命令（Markdown 卡片 + 索引内存化版本）。
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum MemorySubcommand {
    /// 展示记忆卡片汇总。
    Stats,
    /// 检查卡片解析诊断与索引一致性，可选执行维护。
    Doctor(MemoryDoctorCommand),
    /// 列出记忆卡片。
    List(MemoryListCommand),
    /// 混合检索记忆卡片。
    Search(MemorySearchCommand),
    /// 查看单条记忆卡片详情与演化链。
    Inspect(MemoryInspectCommand),
    /// 执行后台维护（清理超期回收站、归档极低活性卡）。
    Consolidate(MemoryConsolidateCommand),
    /// 评估记忆质量与可选 golden set。
    Quality(MemoryQualityCommand),
    /// 导出记忆卡片为 zip 归档（保留目录结构与 `.md` 原文）。
    Export(MemoryExportCommand),
    /// 遗忘指定记忆卡片（移入 `.trash/`，30 天内可人工恢复）。
    Forget(MemoryForgetCommand),
    /// 归档或取消归档指定记忆卡片。
    Archive(MemoryArchiveCommand),
    /// 写入一条 Markdown 记忆卡片（立即可搜）。
    Write(MemoryWriteCommand),
    /// 在隔离临时目录运行混合检索基准并输出延迟分位数。
    Bench(MemoryBenchCommand),
}

/// Memory list 状态过滤。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MemoryKindFilter {
    /// 未归档且未替代的活跃卡片。
    Active,
    /// 已归档或已替代卡片。
    Archived,
    /// 全部卡片。
    All,
}

impl MemoryKindFilter {
    pub(super) fn archive_status(self) -> MemoryArchiveStatus {
        match self {
            Self::Active => MemoryArchiveStatus::Active,
            Self::Archived => MemoryArchiveStatus::Archived,
            Self::All => MemoryArchiveStatus::All,
        }
    }
}

/// Memory list 类型过滤。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MemoryTypeFilter {
    /// 用户画像。
    Profile,
    /// 用户偏好。
    Preference,
    /// 可复用经验。
    Experience,
    /// 稳定知识。
    Knowledge,
    /// 可执行程序或流程。
    Procedure,
}

impl MemoryTypeFilter {
    pub(super) fn kind(self) -> axon_domain::MemoryKind {
        match self {
            Self::Profile => axon_domain::MemoryKind::Profile,
            Self::Preference => axon_domain::MemoryKind::Preference,
            Self::Experience => axon_domain::MemoryKind::Experience,
            Self::Knowledge => axon_domain::MemoryKind::Knowledge,
            Self::Procedure => axon_domain::MemoryKind::Procedure,
        }
    }
}

pub fn run_memory(
    command: &MemoryCommand,
    format: OutputFormat,
    config_path: Option<&Path>,
) -> CliRunResult {
    let path = match resolved_config_path(config_path) {
        Ok(path) => path,
        Err(error) => return cli_error(error),
    };
    if let Err(error) = load_run_env_file(&env_path_for_config(&path)) {
        return cli_error(error);
    }
    let loaded = match ConfigLoader::load_from_path(&path) {
        Ok(loaded) => loaded,
        Err(error) => return cli_config_error(&error),
    };
    let subcommand = command.command.clone().unwrap_or(MemorySubcommand::Stats);
    let context = match MemoryCliContext::open(&path, &loaded.config) {
        Ok(context) => context,
        Err(error) => return cli_error(error),
    };
    match &subcommand {
        MemorySubcommand::Stats => run_memory_stats(format, &context),
        MemorySubcommand::Doctor(cmd) => run_memory_doctor(format, &context, cmd),
        MemorySubcommand::List(cmd) => run_memory_list(format, &context, cmd),
        MemorySubcommand::Search(cmd) => run_memory_search(format, &context, cmd, &loaded.config),
        MemorySubcommand::Inspect(cmd) => run_memory_inspect(format, &context, cmd),
        MemorySubcommand::Consolidate(cmd) => run_memory_consolidate(format, &context, cmd),
        MemorySubcommand::Quality(cmd) => run_memory_quality(format, &context, cmd),
        MemorySubcommand::Export(cmd) => run_memory_export(format, &context, cmd),
        MemorySubcommand::Forget(cmd) => run_memory_forget(format, &context, cmd),
        MemorySubcommand::Archive(cmd) => run_memory_archive(format, &context, cmd),
        MemorySubcommand::Write(cmd) => run_memory_write(format, &context, cmd),
        MemorySubcommand::Bench(cmd) => run_memory_bench(format, cmd),
    }
}

pub struct MemoryCliContext {
    pub axon_root: PathBuf,
    pub orchestrator: std::sync::Arc<MemoryHub>,
}

impl MemoryCliContext {
    pub fn open(config_path: &Path, config: &AxonConfig) -> Result<Self, String> {
        let axon_root = axon_memory::resolve_memory_axon_root(config_path)?;
        let orchestrator = MemoryHub::shared_for_config(config_path, config)?;
        crate::daemon_memory_maintenance::register_known_workspaces(&orchestrator);
        Ok(Self {
            axon_root,
            orchestrator,
        })
    }
}

pub(super) fn bounded_limit(limit: Option<usize>) -> Result<usize, &'static str> {
    let limit = limit.unwrap_or(MEMORY_CLI_DEFAULT_LIMIT);
    if limit == 0 {
        return Err("memory limit 必须大于 0");
    }
    Ok(limit.min(1_000))
}

pub(super) fn now_ms() -> u64 {
    unix_now_ms()
}

pub(super) fn records_json(records: &[MemoryCardRecord]) -> Vec<serde_json::Value> {
    records.iter().map(view::record_json).collect()
}
