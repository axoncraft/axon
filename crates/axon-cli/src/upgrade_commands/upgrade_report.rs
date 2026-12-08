//! `axon upgrade` 报告格式化、目标三元组检测与回滚执行辅助。

use std::fmt::Write as _;

use super::UpgradeReport;
use super::upgrade_apply::rollback_upgrade;
use crate::{CliRunResult, OutputFormat};

/// 返回当前进程的 Rust target triple（运行时检测）。
pub(super) fn current_target_triple() -> String {
    let arch = std::env::consts::ARCH;
    if cfg!(windows) {
        format!("{arch}-pc-windows-msvc")
    } else if cfg!(target_os = "macos") {
        format!("{arch}-apple-darwin")
    } else if cfg!(target_os = "linux") {
        format!("{arch}-unknown-linux-gnu")
    } else {
        format!("{arch}-unknown-{}", std::env::consts::OS)
    }
}

pub(super) fn success_result(report: &UpgradeReport, format: OutputFormat) -> CliRunResult {
    match format {
        OutputFormat::Json => match serde_json::to_string(report) {
            Ok(line) => CliRunResult {
                exit_code: 0,
                stdout: format!("{line}\n"),
                stderr: String::new(),
            },
            Err(error) => CliRunResult {
                exit_code: 2,
                stdout: String::new(),
                stderr: format!("upgrade report JSON 序列化失败: {error}\n"),
            },
        },
        OutputFormat::Text => CliRunResult {
            exit_code: 0,
            stdout: text_report(report),
            stderr: String::new(),
        },
    }
}

fn text_report(report: &UpgradeReport) -> String {
    let update = if report.update_available {
        "可更新"
    } else {
        "已是最新"
    };
    let mut output = format!(
        "Axon upgrade: {update}\ncurrent: {}\nlatest: {}\n",
        report.current_version, report.latest_version
    );
    if let Some(download) = &report.download {
        let _ = write!(
            output,
            "downloaded: {}\nsha256: {}\n",
            download.downloaded_path, download.downloaded_sha256
        );
    }
    if let Some(apply) = &report.apply_result {
        if apply.rolled_back {
            let _ = writeln!(output, "apply: 失败，已回滚至 {}", apply.backup_path);
        } else {
            let _ = write!(
                output,
                "apply: 成功\ninstalled: {}\nbackup: {}\n",
                apply.install_path, apply.backup_path
            );
        }
    } else {
        let self_replace = if report.self_replace_allowed {
            "enabled"
        } else {
            "disabled"
        };
        let _ = writeln!(output, "self replace: {self_replace}");
    }
    output
}

/// 切换到上一个已验证 release。
pub(super) fn perform_rollback() -> Result<UpgradeReport, String> {
    let apply_result = rollback_upgrade()?;
    Ok(UpgradeReport {
        status: "upgrade_rolled_back",
        current_version: "rolled_back".to_owned(),
        latest_version: "N/A".to_owned(),
        update_available: false,
        release_url: None,
        asset_count: 0,
        download: None,
        apply_result: Some(apply_result),
        auto_install_allowed: false,
        self_replace_allowed: false,
        remote_trigger_allowed: false,
        raw_manifest_persisted: false,
    })
}
