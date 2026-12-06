//! `axon notify` 参数面。

use clap::{Args, Subcommand, ValueEnum};

/// `axon notify` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct NotifyCommand {
    /// notify 子命令。
    #[command(subcommand)]
    pub command: NotifySubcommand,
}

/// `axon notify` 子命令。
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum NotifySubcommand {
    /// 向指定会话提交一条通知。
    Send(NotifySendCommand),
    /// 列出指定会话的最近通知。
    List(NotifyListCommand),
    /// 撤回指定通知。
    Dismiss(NotifyDismissCommand),
}

/// 通知状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum NotifyStatusArg {
    /// 普通信息。
    #[default]
    Info,
    /// 进行中。
    Running,
    /// 成功。
    Success,
    /// 警告。
    Warning,
    /// 失败。
    Error,
}

impl NotifyStatusArg {
    /// 协议取值。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Running => "running",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// `axon notify send` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct NotifySendCommand {
    /// 目标会话 ID。
    #[arg(long)]
    pub session: String,
    /// 通知标题。
    #[arg(long)]
    pub title: String,
    /// 通知摘要。
    #[arg(long)]
    pub summary: String,
    /// 通知状态。
    #[arg(long, value_enum, default_value_t = NotifyStatusArg::Info)]
    pub status: NotifyStatusArg,
    /// 图标：`tool/<名字>`（如 `tool/codex`）、`check` / `alert` / `clock` / `info`，
    /// 或图片来源（`https://` 远程地址、本机绝对路径）。
    #[arg(long)]
    pub icon: Option<String>,
    /// 来源任务标识。
    #[arg(long = "task-id")]
    pub task_id: Option<String>,
    /// 聚合键；同键通知在端侧折叠为一条。
    #[arg(long = "correlation-key")]
    pub correlation_key: Option<String>,
    /// 唤醒下一轮；默认只展示进度。
    #[arg(long, conflicts_with = "passive")]
    pub wake: bool,
    /// 显式保持被动；默认行为即被动，此参数用于脚本自证。
    #[arg(long)]
    pub passive: bool,
    /// 过期时长，例如 `30m`、`1h`、`1d`；省略时不设置过期。
    #[arg(long = "expires-in")]
    pub expires_in: Option<String>,
    /// 输出稳定 JSON。
    #[arg(long)]
    pub json: bool,
}

/// `axon notify list` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct NotifyListCommand {
    /// 目标会话 ID。
    #[arg(long)]
    pub session: String,
    /// 单次最多返回条数。
    #[arg(long, default_value_t = 50)]
    pub limit: u32,
    /// 输出稳定 JSON。
    #[arg(long)]
    pub json: bool,
}

/// `axon notify dismiss` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct NotifyDismissCommand {
    /// 目标会话 ID。
    #[arg(long)]
    pub session: String,
    /// 通知 ID。
    #[arg(long)]
    pub notification: String,
    /// 输出稳定 JSON。
    #[arg(long)]
    pub json: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct TestCli {
        #[command(subcommand)]
        command: NotifySubcommand,
    }

    #[test]
    fn parses_contract_send_shape() {
        let cli = TestCli::parse_from([
            "notify",
            "send",
            "--session",
            "s-1",
            "--title",
            "Codex 进度",
            "--summary",
            "编译完成",
            "--status",
            "running",
            "--icon",
            "tool/codex",
            "--task-id",
            "task-1",
            "--correlation-key",
            "task:1",
            "--wake",
            "--expires-in",
            "1h",
            "--json",
        ]);
        let NotifySubcommand::Send(command) = cli.command else {
            panic!("应解析为 send");
        };
        assert_eq!(command.status, NotifyStatusArg::Running);
        assert!(command.wake);
        assert!(!command.passive);
        assert_eq!(command.expires_in.as_deref(), Some("1h"));
    }

    #[test]
    fn wake_and_passive_are_mutually_exclusive() {
        assert!(
            TestCli::try_parse_from([
                "notify",
                "send",
                "--session",
                "s-1",
                "--title",
                "t",
                "--summary",
                "s",
                "--wake",
                "--passive",
            ])
            .is_err()
        );
    }
}
