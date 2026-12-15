//! 桌面端自更新协调器：权威状态机、后台定时巡检、断点下载与版本树切换。
//!
//! 状态完全由宿主侧持有，界面只订阅推送快照与发起意图（不传递下载地址）：
//! `Idle -> Checking -> Available -> Downloading -> Verifying -> Ready -> Installing`，
//! 任意环节失败落入 `Error` 并保留可恢复上下文（例如断点 `.part` 与重试能力）。

mod archive;
mod commands;
pub mod download;
mod snapshot;
pub mod stage;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter};

use crate::connection::relaunch;
use crate::release_assets::{ReleaseAssetPlan, ReleasePlan, is_managed_install};
use crate::release_channel::{access_token, fetch_latest_release, github_info};

pub(crate) use commands::dispatch_dev_command;
pub use commands::{
    desktop_update_cancel, desktop_update_check, desktop_update_download,
    desktop_update_inspect_restart, desktop_update_install, desktop_update_state, init,
    inspect_restart_readiness,
};
pub use snapshot::{DesktopUpdateSnapshot, RestartReadinessDto, UpdatePhase};
use snapshot::{apply_plan_to_snapshot, compute_percent, matches_version, plan_total_bytes};
pub use stage::{acquire_runtime_release_lease, release_runtime_release_lease};

/// 更新状态广播事件名。
pub const DESKTOP_UPDATE_EVENT: &str = "axon://desktop-update-state";
/// 托盘或宿主请求打开应用内更新弹窗的事件名。
pub const OPEN_UPDATE_DIALOG_EVENT: &str = "axon://open-update-dialog";

/// 启动后首次自动巡检延迟。
const INITIAL_CHECK_DELAY: Duration = Duration::from_secs(5);
/// 正常巡检基准间隔（4 小时）。
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 3600);
/// 检查失败最大退避间隔（6 小时）。
const MAX_CHECK_BACKOFF: Duration = Duration::from_secs(6 * 3600);

struct UpdaterInner {
    snapshot: DesktopUpdateSnapshot,
    candidate_plan: Option<ReleasePlan>,
    cancel_flag: Option<Arc<AtomicBool>>,
    check_in_flight: bool,
    download_in_flight: bool,
    install_in_flight: bool,
    last_checked_at: Option<Instant>,
    app_handle: Option<AppHandle>,
}

/// 全局唯一桌面更新协调器。
pub struct DesktopUpdater {
    inner: Mutex<UpdaterInner>,
    scheduler_started: AtomicBool,
}

impl DesktopUpdater {
    fn new() -> Self {
        let info = github_info();
        Self {
            inner: Mutex::new(UpdaterInner {
                snapshot: DesktopUpdateSnapshot {
                    phase: UpdatePhase::Idle,
                    current_version: env!("CARGO_PKG_VERSION").to_owned(),
                    target_version: String::new(),
                    release_url: info.releases_url,
                    download_url: String::new(),
                    release_notes: String::new(),
                    published_at: String::new(),
                    managed_install: is_managed_install(),
                    in_app_supported: false,
                    has_checked: false,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                    percent: 0,
                    speed_bps: 0,
                    stage_label: String::new(),
                    failed_operation: String::new(),
                    error: String::new(),
                    hint: String::new(),
                    technical_details: String::new(),
                },
                candidate_plan: None,
                cancel_flag: None,
                check_in_flight: false,
                download_in_flight: false,
                install_in_flight: false,
                last_checked_at: None,
                app_handle: None,
            }),
            scheduler_started: AtomicBool::new(false),
        }
    }

    /// 读取当前快照。
    #[must_use]
    pub fn snapshot(&self) -> DesktopUpdateSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot
            .clone()
    }

    fn bind_app(&self, app: AppHandle) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.app_handle = Some(app);
    }

    fn emit_current(&self, snapshot: &DesktopUpdateSnapshot) {
        let app = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .app_handle
            .clone();
        if let Some(handle) = app {
            let _ = handle.emit_to("main", DESKTOP_UPDATE_EVENT, snapshot);
        }
    }

    /// 执行一次版本检查；进行中的下载或已就绪状态不会被检查冲掉。
    pub fn check(&self, manual: bool) -> DesktopUpdateSnapshot {
        self.check_internal(manual).0
    }

    /// 供后台定时调度器复用，额外返回本次检查是否失败以驱动指数退避。
    pub(super) fn check_internal(&self, manual: bool) -> (DesktopUpdateSnapshot, bool) {
        let previous = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(
                guard.snapshot.phase,
                UpdatePhase::Downloading
                    | UpdatePhase::Verifying
                    | UpdatePhase::Ready
                    | UpdatePhase::Installing
            ) || guard.check_in_flight
                || guard.download_in_flight
                || guard.install_in_flight
            {
                return (guard.snapshot.clone(), false);
            }
            if !manual
                && guard
                    .last_checked_at
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
            {
                return (guard.snapshot.clone(), false);
            }
            let prev = guard.snapshot.clone();
            guard.check_in_flight = true;
            if manual {
                guard.snapshot.phase = UpdatePhase::Checking;
                guard.snapshot.stage_label = "正在检测更新…".to_owned();
                guard.snapshot.error.clear();
                guard.snapshot.hint.clear();
                guard.snapshot.failed_operation.clear();
                guard.snapshot.technical_details.clear();
                let snap = guard.snapshot.clone();
                drop(guard);
                self.emit_current(&snap);
            }
            prev
        };

        let fetched = fetch_latest_release();
        let (next, should_emit, failed) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.check_in_flight = false;
            if guard.download_in_flight
                || guard.install_in_flight
                || matches!(
                    guard.snapshot.phase,
                    UpdatePhase::Downloading
                        | UpdatePhase::Verifying
                        | UpdatePhase::Ready
                        | UpdatePhase::Installing
                )
            {
                return (guard.snapshot.clone(), false);
            }
            match fetched {
                Ok(plan) => {
                    guard.last_checked_at = Some(Instant::now());
                    apply_plan_to_snapshot(&mut guard.snapshot, &plan);
                    if plan.update_available {
                        guard.candidate_plan = Some(plan);
                    } else {
                        guard.candidate_plan = None;
                    }
                    (guard.snapshot.clone(), true, false)
                }
                Err(failure) => {
                    if manual {
                        guard.snapshot.phase = UpdatePhase::Error;
                        guard.snapshot.has_checked = true;
                        guard.snapshot.failed_operation = "check".to_owned();
                        guard.snapshot.stage_label = "暂时无法检测新版本".to_owned();
                        guard.snapshot.error = failure.reason;
                        guard.snapshot.hint = failure.hint;
                        guard.snapshot.technical_details.clear();
                        (guard.snapshot.clone(), true, true)
                    } else {
                        guard.snapshot = previous;
                        (guard.snapshot.clone(), false, true)
                    }
                }
            }
        };
        if should_emit {
            self.emit_current(&next);
        }
        (next, failed)
    }

    /// 开始后台下载并预装已检出的候选版本；必须与最近检查到的版本匹配。
    pub fn start_download(&self, version: &str) -> Result<DesktopUpdateSnapshot, String> {
        let (plan, backend, desktop, cancel_flag, snapshot) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.download_in_flight || guard.install_in_flight {
                return Ok(guard.snapshot.clone());
            }
            if guard.snapshot.phase == UpdatePhase::Ready
                && matches_version(&guard.snapshot.target_version, version)
            {
                return Ok(guard.snapshot.clone());
            }
            let Some(plan) = guard.candidate_plan.clone() else {
                return Err("当前没有可下载的新版本，请先检测更新".to_owned());
            };
            if !plan.update_available || !matches_version(&plan.latest, version) {
                return Err("待更新版本信息已过期，请重新检测更新".to_owned());
            }
            if !plan.managed_install {
                return Err("当前为非受管安装模式，请使用浏览器前往发布页下载".to_owned());
            }
            let (Some(backend), Some(desktop)) =
                (plan.backend_asset.clone(), plan.desktop_asset.clone())
            else {
                return Err("本次发布缺少当前平台所需的完整更新包，请前往发布页下载".to_owned());
            };
            if !download::is_valid_sha256_hex(&backend.sha256)
                || !download::is_valid_sha256_hex(&desktop.sha256)
            {
                return Err("本次发布缺少有效的 SHA-256 校验信息，请前往发布页手动下载".to_owned());
            }

            let total_bytes = plan_total_bytes(&plan);
            let cancel = Arc::new(AtomicBool::new(false));
            guard.download_in_flight = true;
            guard.cancel_flag = Some(Arc::clone(&cancel));
            guard.snapshot.phase = UpdatePhase::Downloading;
            guard.snapshot.downloaded_bytes = 0;
            guard.snapshot.total_bytes = total_bytes;
            guard.snapshot.percent = 0;
            guard.snapshot.speed_bps = 0;
            guard.snapshot.stage_label = "正在准备下载…".to_owned();
            guard.snapshot.failed_operation.clear();
            guard.snapshot.error.clear();
            guard.snapshot.hint.clear();
            guard.snapshot.technical_details.clear();
            let snap = guard.snapshot.clone();
            (plan, backend, desktop, cancel, snap)
        };
        self.emit_current(&snapshot);

        std::thread::spawn(move || {
            shared().run_download_job(plan, backend, desktop, cancel_flag);
        });
        Ok(snapshot)
    }

    fn run_download_job(
        &self,
        plan: ReleasePlan,
        backend: ReleaseAssetPlan,
        desktop: ReleaseAssetPlan,
        cancel: Arc<AtomicBool>,
    ) {
        let install_root = relaunch::install_root();
        let download_dir = install_root.join("downloads").join(&plan.version);
        let token = access_token();
        let total_expected = backend.size.saturating_add(desktop.size);

        let backend_res = download::download_asset_resumable(
            &backend,
            &download_dir,
            token.as_deref(),
            &cancel,
            &mut |done, backend_total, speed| {
                let total = total_expected.max(backend_total.saturating_add(desktop.size));
                self.publish_download_progress(done, total, speed, "正在下载核心运行组件…");
            },
        );
        let backend_path = match backend_res {
            Ok(path) => path,
            Err(download::DownloadError::Cancelled) => {
                self.finish_cancelled();
                return;
            }
            Err(download::DownloadError::Failed {
                reason,
                hint,
                technical,
            }) => {
                self.finish_error("download", &reason, &hint, &technical);
                return;
            }
        };

        let backend_actual_len = std::fs::metadata(&backend_path)
            .map(|m| m.len())
            .unwrap_or(backend.size);
        let desktop_res = download::download_asset_resumable(
            &desktop,
            &download_dir,
            token.as_deref(),
            &cancel,
            &mut |done, desktop_total, speed| {
                let combined_done = backend_actual_len.saturating_add(done);
                let total = total_expected.max(backend_actual_len.saturating_add(desktop_total));
                self.publish_download_progress(combined_done, total, speed, "正在下载桌面工作台…");
            },
        );
        let desktop_path = match desktop_res {
            Ok(path) => path,
            Err(download::DownloadError::Cancelled) => {
                self.finish_cancelled();
                return;
            }
            Err(download::DownloadError::Failed {
                reason,
                hint,
                technical,
            }) => {
                self.finish_error("download", &reason, &hint, &technical);
                return;
            }
        };

        if cancel.load(Ordering::Acquire) {
            self.finish_cancelled();
            return;
        }

        self.publish_verifying(&plan);
        match stage::stage_version_tree(
            &install_root,
            &plan.version,
            &backend_path,
            &desktop_path,
            true,
        ) {
            Ok(_) => {
                self.finish_ready(&plan);
            }
            Err(error) => {
                self.finish_error("verify", &error.reason, &error.hint, &error.technical);
            }
        }
    }

    fn publish_download_progress(&self, done: u64, total: u64, speed_bps: u64, label: &str) {
        let next = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.snapshot.phase = UpdatePhase::Downloading;
            guard.snapshot.downloaded_bytes = done;
            guard.snapshot.total_bytes = total;
            guard.snapshot.percent = compute_percent(done, total);
            guard.snapshot.speed_bps = speed_bps;
            guard.snapshot.stage_label = label.to_owned();
            guard.snapshot.clone()
        };
        self.emit_current(&next);
    }

    fn publish_verifying(&self, plan: &ReleasePlan) {
        let next = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let total = plan_total_bytes(plan);
            guard.snapshot.phase = UpdatePhase::Verifying;
            guard.snapshot.downloaded_bytes = total;
            guard.snapshot.total_bytes = total;
            guard.snapshot.percent = 100;
            guard.snapshot.speed_bps = 0;
            guard.snapshot.stage_label = "正在校验完整性并预装新版本…".to_owned();
            guard.snapshot.clone()
        };
        self.emit_current(&next);
    }

    fn finish_ready(&self, plan: &ReleasePlan) {
        let (next, app_handle) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.download_in_flight = false;
            guard.cancel_flag = None;
            let total = plan_total_bytes(plan);
            guard.snapshot.phase = UpdatePhase::Ready;
            guard.snapshot.downloaded_bytes = total;
            guard.snapshot.total_bytes = total;
            guard.snapshot.percent = 100;
            guard.snapshot.speed_bps = 0;
            guard.snapshot.stage_label = format!("新版本 {} 已准备就绪", plan.latest);
            guard.snapshot.failed_operation.clear();
            guard.snapshot.error.clear();
            guard.snapshot.hint.clear();
            guard.snapshot.technical_details.clear();
            (guard.snapshot.clone(), guard.app_handle.clone())
        };
        self.emit_current(&next);
        if let Some(app) = app_handle {
            commands::notify_ready_if_unfocused(&app, &next.target_version);
        }
    }

    fn finish_cancelled(&self) {
        let next = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.download_in_flight = false;
            guard.cancel_flag = None;
            if guard
                .candidate_plan
                .as_ref()
                .is_some_and(|plan| plan.update_available)
            {
                guard.snapshot.phase = UpdatePhase::Available;
            } else {
                guard.snapshot.phase = UpdatePhase::Idle;
            }
            guard.snapshot.speed_bps = 0;
            guard.snapshot.stage_label = "已取消下载（保留断点分片）".to_owned();
            guard.snapshot.clone()
        };
        self.emit_current(&next);
    }

    fn finish_error(&self, operation: &str, reason: &str, hint: &str, technical: &str) {
        let next = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.download_in_flight = false;
            guard.install_in_flight = false;
            guard.cancel_flag = None;
            guard.snapshot.phase = UpdatePhase::Error;
            guard.snapshot.failed_operation = operation.to_owned();
            guard.snapshot.stage_label = reason.to_owned();
            guard.snapshot.error = reason.to_owned();
            guard.snapshot.hint = hint.to_owned();
            guard.snapshot.technical_details = technical.to_owned();
            guard.snapshot.speed_bps = 0;
            guard.snapshot.clone()
        };
        self.emit_current(&next);
    }

    /// 取消正在进行的下载（保留 `.part` 分片以便下次续传）。
    pub fn cancel_download(&self) -> DesktopUpdateSnapshot {
        let (snap, changed) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(flag) = guard.cancel_flag.as_ref() {
                flag.store(true, Ordering::Release);
            }
            let changed =
                guard.download_in_flight && guard.snapshot.phase == UpdatePhase::Downloading;
            if changed {
                guard.snapshot.stage_label = "正在取消下载…".to_owned();
                guard.snapshot.speed_bps = 0;
            }
            (guard.snapshot.clone(), changed)
        };
        if changed {
            self.emit_current(&snap);
        }
        snap
    }

    /// 切换并重启到已就绪的新版本（支持从 `Error(install)` 失败态重试）。
    pub fn install(
        &self,
        app: Option<AppHandle>,
        version: &str,
        force_stop_active: bool,
    ) -> Result<(), String> {
        if !force_stop_active {
            let readiness = inspect_restart_readiness();
            if readiness.active_tasks {
                return Err("当前仍有正在运行或排队的任务，请确认停止后再重启更新".to_owned());
            }
        }
        let (normalized_version, handle, installing_snap) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.install_in_flight || guard.download_in_flight {
                return Err("已有更新或下载任务正在进行，请稍候".to_owned());
            }
            let can_install = guard.snapshot.phase == UpdatePhase::Ready
                || (guard.snapshot.phase == UpdatePhase::Error
                    && guard.snapshot.failed_operation == "install");
            if !can_install {
                return Err("新版本尚未下载并预装就绪".to_owned());
            }
            if !matches_version(&guard.snapshot.target_version, version) {
                return Err("安装确认的版本号与当前已就绪版本不一致".to_owned());
            }
            let Some(plan_version) = guard
                .candidate_plan
                .as_ref()
                .map(|plan| plan.version.clone())
            else {
                return Err("缺少待安装版本元数据".to_owned());
            };
            let handle = app
                .or_else(|| guard.app_handle.clone())
                .ok_or_else(|| "当前运行环境不支持应用内重启，请手动重新打开 Axon".to_owned())?;
            guard.install_in_flight = true;
            guard.snapshot.phase = UpdatePhase::Installing;
            guard.snapshot.stage_label = "正在切换版本并重启…".to_owned();
            guard.snapshot.failed_operation.clear();
            guard.snapshot.error.clear();
            guard.snapshot.hint.clear();
            guard.snapshot.technical_details.clear();
            (plan_version, handle, guard.snapshot.clone())
        };
        self.emit_current(&installing_snap);

        if let Err(error) = stage::activate_and_relaunch(&handle, &normalized_version) {
            let next = {
                let mut guard = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.install_in_flight = false;
                guard.snapshot.phase = UpdatePhase::Error;
                guard.snapshot.failed_operation = "install".to_owned();
                guard.snapshot.stage_label = error.reason.clone();
                guard.snapshot.error = error.reason.clone();
                guard.snapshot.hint = error.hint.clone();
                guard.snapshot.technical_details = error.technical.clone();
                guard.snapshot.clone()
            };
            self.emit_current(&next);
            return Err(error.reason);
        }
        Ok(())
    }
}

/// 全局唯一协调器单例。
#[must_use]
pub fn shared() -> &'static DesktopUpdater {
    static UPDATER: OnceLock<DesktopUpdater> = OnceLock::new();
    UPDATER.get_or_init(DesktopUpdater::new)
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
