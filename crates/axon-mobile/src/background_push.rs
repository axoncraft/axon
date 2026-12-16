//! 移动端后台推送长连接与 `WorkManager` 补偿协调器。
//!
//! 直接复用 `axon-client-core` 的端点解析、平台根证书、`RoutingGatewayTransport` 与
//! 加密穿透 WebSocket 多路复用能力，在 Android `AxonPushService` 与 `AxonPushWorker`
//! 宿主线程下完成增量通知消费、按 `profile_id` 游标落盘与前后台静默分流。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axon_client_core::connection::endpoint;
use axon_client_core::connection::runtime as connection_runtime;
use axon_client_core::mobile_push::MobilePushInboxItem;
use axon_client_core::mobile_push_state::MobilePushCursorStore;
use axon_client_core::mobile_push_stream::{
    PushInboxSyncOutcome, PushStreamConfig, PushWsSessionOutcome, backoff_duration,
    run_push_ws_session, sync_push_inbox_once,
};
use axon_client_core::state::load_state;
use tokio::sync::{Notify, watch};

use crate::{android_tls, notifications};

/// 单条后台通知经过去重与前后台门控后的处置结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundItemOutcome {
    /// 已被在线流或历史补偿消费过，跳过弹窗。
    Duplicate,
    /// 应用位于前台，仅刷新 UI 活动标识、推进游标并保持静默。
    SuppressedForeground,
    /// 用户关闭了移动端通知开关，已推进游标并静默跳过。
    SuppressedDisabled,
    /// 位于后台且允许提醒，已下发至系统原生通知渠道。
    Dispatched,
}

/// 同步一次 `/api/v1/mobile/push/inbox` 的返回码（与 `AxonPushWorker` 约定一致）。
pub const SYNC_OK: i32 = 0;
/// 开关关闭或暂无活跃主机，跳过本次补偿。
pub const SYNC_SKIPPED: i32 = 1;
/// 服务端已关闭 `remote.push.enabled`（409 `push_disabled`），进入静默等待。
pub const SYNC_PUSH_DISABLED: i32 = 2;
/// 网关鉴权失效（401 / 403）。
pub const SYNC_UNAUTHORIZED: i32 = 3;
/// 临时网络错误，交由 `WorkManager` 退避重试。
pub const SYNC_TRANSIENT_ERROR: i32 = -1;

const STABLE_SESSION_THRESHOLD: Duration = Duration::from_secs(30);

struct ActiveWorker {
    cancel_tx: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

struct BackgroundPushController {
    runtime: OnceLock<tokio::runtime::Runtime>,
    worker: Mutex<Option<ActiveWorker>>,
    network_online: AtomicBool,
    network_notify: Arc<Notify>,
    push_disabled_quiet: AtomicBool,
}

impl Default for BackgroundPushController {
    fn default() -> Self {
        Self {
            runtime: OnceLock::new(),
            worker: Mutex::new(None),
            network_online: AtomicBool::new(true),
            network_notify: Arc::new(Notify::new()),
            push_disabled_quiet: AtomicBool::new(false),
        }
    }
}

fn controller() -> &'static BackgroundPushController {
    static CONTROLLER: OnceLock<BackgroundPushController> = OnceLock::new();
    CONTROLLER.get_or_init(BackgroundPushController::default)
}

impl BackgroundPushController {
    fn ensure_runtime(&self) -> Result<&tokio::runtime::Runtime, String> {
        if let Some(rt) = self.runtime.get() {
            return Ok(rt);
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_io()
            .enable_time()
            .build()
            .map_err(|error| format!("初始化后台推送异步运行时失败：{error}"))?;
        let _ = self.runtime.set(rt);
        self.runtime
            .get()
            .ok_or_else(|| "初始化后台推送异步运行时失败".to_owned())
    }

    fn stop_worker(&self) {
        let existing = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(worker) = existing {
            let _ = worker.cancel_tx.send(true);
            worker.task.abort();
        }
    }
}

pub(crate) fn is_wake_reason(reason: &str) -> bool {
    matches!(
        reason,
        "notifications_enabled"
            | "profile_switched"
            | "profile_paired"
            | "profile_saved"
            | "config_changed"
            | "foreground_resume"
            | "app_foregrounded"
            | "app_setup"
            | "service_start"
            | "manual_reconnect"
    )
}

pub(crate) fn is_force_reconnect_reason(reason: &str) -> bool {
    matches!(
        reason,
        "profile_switched"
            | "profile_paired"
            | "profile_saved"
            | "config_changed"
            | "manual_reconnect"
            | "network_available"
            | "network_switched"
    )
}

/// 判定当前移动端策略是否允许运行后台推送服务。
#[must_use]
pub fn should_run_background_push() -> bool {
    load_state().notifications_enabled && connection_runtime().active().is_some()
}

/// 消费单条推送条目：更新按 `profile_id` 隔离的游标，完成双通道去重与前台统一静默。
pub fn process_inbox_item(
    item: &MobilePushInboxItem,
    profile_id: &str,
    cursor_store: &MobilePushCursorStore,
) -> BackgroundItemOutcome {
    let foreground = notifications::is_foreground();
    let notifications_enabled = load_state().notifications_enabled;
    process_inbox_item_with_state(
        item,
        profile_id,
        cursor_store,
        foreground,
        notifications_enabled,
        |notice| {
            let channel_id = if notice.kind.starts_with("question_") {
                "axon_question_pending"
            } else {
                "axon_turn_completed"
            };
            notifications::dispatch_android_notice(
                channel_id,
                &notice.notice_id,
                &notice.title,
                &notice.body,
                &notice.deep_link,
            );
        },
    )
}

pub(crate) fn process_inbox_item_with_state<F>(
    item: &MobilePushInboxItem,
    profile_id: &str,
    cursor_store: &MobilePushCursorStore,
    foreground: bool,
    notifications_enabled: bool,
    emit_native: F,
) -> BackgroundItemOutcome
where
    F: FnOnce(&MobilePushInboxItem),
{
    let is_cursor_new = cursor_store.record_consumed(profile_id, Some(item.seq), &item.notice_id);
    let is_memory_new = notifications::claim_notice_delivery(&item.notice_id);
    if !is_cursor_new || !is_memory_new {
        return BackgroundItemOutcome::Duplicate;
    }
    if foreground {
        notifications::emit_session_activity(
            &item.notice_id,
            &item.kind,
            &item.title,
            &item.session_id,
            true,
        );
        notifications::emit_foreground_local_notice(
            &item.title,
            &item.body,
            &item.kind,
            &item.session_id,
            &item.deep_link,
            &item.privacy_mode,
        );
        return BackgroundItemOutcome::SuppressedForeground;
    }
    if !notifications::should_dispatch_system_notice(foreground, notifications_enabled) {
        return BackgroundItemOutcome::SuppressedDisabled;
    }
    emit_native(item);
    BackgroundItemOutcome::Dispatched
}

/// 按当前配置与活跃主机状态启动或重连后台全局通知流。
pub fn start_or_reconnect(reason: &str) {
    let ctrl = controller();
    if is_wake_reason(reason) {
        ctrl.push_disabled_quiet.store(false, Ordering::Release);
    }
    if !should_run_background_push() || ctrl.push_disabled_quiet.load(Ordering::Acquire) {
        ctrl.stop_worker();
        return;
    }

    if !is_force_reconnect_reason(reason) {
        let already_running = ctrl
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|w| !w.task.is_finished());
        if already_running {
            return;
        }
    }

    let Ok(rt) = ctrl.ensure_runtime() else {
        return;
    };

    ctrl.stop_worker();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let net_notify = Arc::clone(&ctrl.network_notify);
    let task = rt.spawn(async move {
        run_reconnect_loop(cancel_rx, net_notify).await;
    });

    *ctrl
        .worker
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(ActiveWorker { cancel_tx, task });
}

/// 停止后台推送长连接消费任务。
pub fn stop() {
    controller().stop_worker();
}

/// 响应 Android `ConnectivityManager.NetworkCallback` 切网或恢复联网信号。
pub fn on_network_changed(available: bool) {
    let ctrl = controller();
    let prev = ctrl.network_online.swap(available, Ordering::AcqRel);
    if available {
        ctrl.network_notify.notify_waiters();
        if (!prev
            || ctrl
                .worker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_none_or(|worker| worker.task.is_finished()))
            && should_run_background_push()
            && !ctrl.push_disabled_quiet.load(Ordering::Acquire)
        {
            start_or_reconnect("network_available");
        }
    } else {
        ctrl.stop_worker();
    }
}

/// 在 `WorkManager` 周期窗口或异常降级窗口执行一次 HTTP `/api/v1/mobile/push/inbox` 增量对齐。
#[must_use]
pub fn sync_inbox_once() -> i32 {
    if !should_run_background_push() {
        return SYNC_SKIPPED;
    }
    let Some(active) = connection_runtime().active() else {
        return SYNC_SKIPPED;
    };
    let base_url = endpoint::http_base();
    if base_url.trim().is_empty() {
        return SYNC_SKIPPED;
    }
    let token = endpoint::api_token();
    let profile_id = active.id;
    let store = MobilePushCursorStore::shared();

    match sync_push_inbox_once(&base_url, token.as_deref(), &profile_id, store, |item| {
        dispatch_item_after_store_record(item);
    }) {
        PushInboxSyncOutcome::Synced { .. } => {
            controller()
                .push_disabled_quiet
                .store(false, Ordering::Release);
            SYNC_OK
        }
        PushInboxSyncOutcome::PushDisabled => {
            controller()
                .push_disabled_quiet
                .store(true, Ordering::Release);
            stop();
            SYNC_PUSH_DISABLED
        }
        PushInboxSyncOutcome::Unauthorized => {
            controller()
                .push_disabled_quiet
                .store(true, Ordering::Release);
            stop();
            SYNC_UNAUTHORIZED
        }
        PushInboxSyncOutcome::Transport(error) => {
            eprintln!("WARNING: 后台通知信箱补偿拉取失败：{error}");
            SYNC_TRANSIENT_ERROR
        }
    }
}

fn dispatch_item_after_store_record(item: &MobilePushInboxItem) {
    if !notifications::claim_notice_delivery(&item.notice_id) {
        return;
    }
    let foreground = notifications::is_foreground();
    let enabled = load_state().notifications_enabled;
    if foreground {
        notifications::emit_session_activity(
            &item.notice_id,
            &item.kind,
            &item.title,
            &item.session_id,
            true,
        );
        notifications::emit_foreground_local_notice(
            &item.title,
            &item.body,
            &item.kind,
            &item.session_id,
            &item.deep_link,
            &item.privacy_mode,
        );
        return;
    }
    if !notifications::should_dispatch_system_notice(foreground, enabled) {
        return;
    }
    let channel_id = if item.kind.starts_with("question_") {
        "axon_question_pending"
    } else {
        "axon_turn_completed"
    };
    notifications::dispatch_android_notice(
        channel_id,
        &item.notice_id,
        &item.title,
        &item.body,
        &item.deep_link,
    );
}

/// 将最新的移动端通知开关、活跃主机档案与生命周期状态同步给 Android 原生控制器。
pub fn sync_android_policy(reason: &str) {
    let enabled = load_state().notifications_enabled;
    let has_profile = connection_runtime().active().is_some();
    let ctrl = controller();
    if !enabled || !has_profile {
        ctrl.stop_worker();
    } else if is_wake_reason(reason) {
        ctrl.push_disabled_quiet.store(false, Ordering::Release);
    }
    android_tls::sync_android_push_service(enabled, has_profile, reason);
}

async fn run_reconnect_loop(mut cancel_rx: watch::Receiver<bool>, net_notify: Arc<Notify>) {
    let ctrl = controller();
    let store = MobilePushCursorStore::shared();
    let mut consecutive_failures = 0_u32;

    loop {
        if *cancel_rx.borrow()
            || !should_run_background_push()
            || ctrl.push_disabled_quiet.load(Ordering::Acquire)
        {
            break;
        }

        if !ctrl.network_online.load(Ordering::Acquire) {
            tokio::select! {
                _ = net_notify.notified() => continue,
                _ = cancel_rx.changed() => break,
            }
        }

        let Some(active) = connection_runtime().active() else {
            break;
        };
        let profile_id = active.id;
        let ws_base = endpoint::websocket_base();
        let token = endpoint::api_token();
        let after_seq = store.last_acked_seq(&profile_id);
        let started_at = Instant::now();

        let outcome = run_push_ws_session(
            &ws_base,
            token.as_deref(),
            after_seq,
            PushStreamConfig::production(),
            cancel_rx.clone(),
            |item| {
                let _ = process_inbox_item(&item, &profile_id, store);
            },
        )
        .await;

        match outcome {
            PushWsSessionOutcome::PushDisabled | PushWsSessionOutcome::Unauthorized => {
                ctrl.push_disabled_quiet.store(true, Ordering::Release);
                break;
            }
            PushWsSessionOutcome::Cancelled => break,
            PushWsSessionOutcome::Disconnected(reason) => {
                if started_at.elapsed() >= STABLE_SESSION_THRESHOLD {
                    consecutive_failures = 1;
                } else {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                }
                let wait = backoff_duration(consecutive_failures);
                eprintln!(
                    "WARNING: 移动端全局推送流已断开（{reason}），{} 秒后退避重连",
                    wait.as_secs()
                );
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    _ = net_notify.notified() => {
                        consecutive_failures = 0;
                    }
                    _ = cancel_rx.changed() => break,
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "background_push_tests.rs"]
mod tests;
