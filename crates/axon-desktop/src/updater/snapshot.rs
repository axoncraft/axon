//! 桌面端更新快照结构与纯计算辅助函数。

use serde::{Deserialize, Serialize};

use super::download;
use crate::release_assets::ReleasePlan;

/// 更新阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdatePhase {
    /// 空闲（未检测到更新）。
    Idle,
    /// 正在检查更新。
    Checking,
    /// 已发现可用更新，等待用户确认下载。
    Available,
    /// 正在程序内后台下载。
    Downloading,
    /// 正在校验完整性并预装至版本树。
    Verifying,
    /// 新版本已预装就绪，等待重启切换。
    Ready,
    /// 正在切换版本并重启应用。
    Installing,
    /// 某一步骤失败。
    Error,
}

/// 桌面端更新权威快照。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopUpdateSnapshot {
    /// 当前阶段。
    pub phase: UpdatePhase,
    /// 当前运行版本号。
    pub current_version: String,
    /// 目标新版本号（含展示用 tag，例如 `v0.0.9`）；无目标时为空。
    pub target_version: String,
    /// 发布页地址。
    pub release_url: String,
    /// 浏览器兜底下载地址。
    pub download_url: String,
    /// 更新说明正文。
    pub release_notes: String,
    /// 发布时间。
    pub published_at: String,
    /// 是否运行在受管版本树内（为 false 时降级为外链下载）。
    pub managed_install: bool,
    /// 当前是否具备应用内全自动更新条件（受管安装且本平台双包与 SHA-256 齐全）。
    pub in_app_supported: bool,
    /// 是否已完成过至少一次有效检测（区分尚未检测与已是最新）。
    pub has_checked: bool,
    /// 已下载字节数。
    pub downloaded_bytes: u64,
    /// 总字节数。
    pub total_bytes: u64,
    /// 进度百分比（0..=100）。
    pub percent: u8,
    /// 当前下载速率（字节/秒）。
    pub speed_bps: u64,
    /// 当前中文阶段说明。
    pub stage_label: String,
    /// 失败所属阶段（`check` / `download` / `verify` / `install`）。
    pub failed_operation: String,
    /// 失败中文原因。
    pub error: String,
    /// 失败后的下一步提示。
    pub hint: String,
    /// 可折叠展示的技术详情。
    pub technical_details: String,
}

/// 重启前活跃任务探查结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestartReadinessDto {
    /// 是否存在正在进行或排队的任务。
    pub active_tasks: bool,
    /// 正在执行的交互数。
    pub interactions_processing: u64,
    /// 排队等待领取的交互数。
    pub interactions_pending: u64,
    /// 本机 Daemon 是否正在运行。
    pub daemon_running: bool,
    /// 是否受管安装。
    pub managed_install: bool,
}

pub(super) fn apply_plan_to_snapshot(snapshot: &mut DesktopUpdateSnapshot, plan: &ReleasePlan) {
    snapshot.current_version.clone_from(&plan.current);
    snapshot.target_version.clone_from(&plan.latest);
    snapshot.release_url.clone_from(&plan.release_url);
    snapshot.download_url.clone_from(&plan.browser_download_url);
    snapshot.release_notes.clone_from(&plan.release_notes);
    snapshot.published_at.clone_from(&plan.published_at);
    snapshot.managed_install = plan.managed_install;
    snapshot.in_app_supported = plan_supports_in_app_update(plan);
    snapshot.has_checked = true;
    snapshot.total_bytes = plan_total_bytes(plan);
    snapshot.downloaded_bytes = 0;
    snapshot.percent = 0;
    snapshot.speed_bps = 0;
    snapshot.failed_operation.clear();
    snapshot.error.clear();
    snapshot.hint.clear();
    snapshot.technical_details.clear();
    if plan.update_available {
        snapshot.phase = UpdatePhase::Available;
        snapshot.stage_label = format!("发现新版本 {}", plan.latest);
    } else {
        snapshot.phase = UpdatePhase::Idle;
        snapshot.stage_label = "已是最新版本".to_owned();
    }
}

pub(super) fn plan_supports_in_app_update(plan: &ReleasePlan) -> bool {
    plan.managed_install
        && plan
            .backend_asset
            .as_ref()
            .is_some_and(|a| download::is_valid_sha256_hex(&a.sha256))
        && plan
            .desktop_asset
            .as_ref()
            .is_some_and(|a| download::is_valid_sha256_hex(&a.sha256))
}

pub(super) fn plan_total_bytes(plan: &ReleasePlan) -> u64 {
    let backend = plan.backend_asset.as_ref().map(|a| a.size).unwrap_or(0);
    let desktop = plan.desktop_asset.as_ref().map(|a| a.size).unwrap_or(0);
    backend.saturating_add(desktop)
}

pub(super) fn matches_version(left: &str, right: &str) -> bool {
    left.trim().trim_start_matches('v') == right.trim().trim_start_matches('v')
}

pub(super) fn compute_percent(done: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    let raw = done.saturating_mul(100) / total;
    u8::try_from(raw.min(100)).unwrap_or(100)
}
