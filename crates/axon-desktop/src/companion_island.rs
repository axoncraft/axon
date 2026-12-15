//! 独立系统级桌面灵动岛浮窗（`companion-island`）的宿主管控。
//!
//! 职责单一：
//! - 按 `IslandPreferences` 与平台能力按需创建、首帧就绪后静默显现（带 450ms 兜底）、显隐与重定位；
//! - 根据停靠边（`top`/`bottom`/`left`/`right`）与折叠/贴边隐身/展开形态，按工作区逻辑像素动态收敛窗口外框；
//! - 处理跨屏自由拖拽与松手磁吸落边，并将结果持久化到 `ClientLayer` 后向双窗口广播；
//! - 持久化待消费的冷启唤醒通话、语音通话活跃归属（防主窗收进托盘误挂断）、唤醒监听状态与人格刷新通知。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axon_client_core::island_prefs::{CENTER_OFFSET_PERMILLE, IslandPreferences};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, Monitor, PhysicalPosition, Theme, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

pub(crate) use crate::companion_island_ipc::dispatch_dev_command;
pub use crate::companion_island_ipc::{
    island_begin_drag, island_get_state, island_get_wake_status, island_notify_ready,
    island_notify_session_changed, island_open_main, island_play_audio_fallback,
    island_set_surface, island_set_voice_active, island_sync_state, island_sync_wake_status,
    island_test_notification, island_trigger_wake_call, persona_notify_updated,
};
use crate::companion_island_platform::{
    IslandCapability, IslandSurfaceMode, IslandWindowFrame, WorkAreaRect, compute_window_frame,
    detect_capability, snap_center_to_edge,
};

/// 主工作台窗口标签。
pub(crate) const MAIN_WINDOW_LABEL: &str = "main";
/// 独立灵动岛窗口标签。
pub const ISLAND_WINDOW_LABEL: &str = "companion-island";
/// 双窗口主题同步事件。
pub const THEME_CHANGED_EVENT: &str = "axon://theme-changed";
/// 双窗口灵动岛偏好同步事件。
pub const ISLAND_PREFS_EVENT: &str = "axon://island-preferences-changed";
/// 唤醒词或快捷入口直通灵动岛通话事件（定向发给灵动岛）。
pub const ISLAND_WAKE_CALL_EVENT: &str = "axon://island-wake-call";
/// 主窗口向灵动岛同步运行态摘要（定向发给灵动岛）。
pub const ISLAND_STATE_EVENT: &str = "axon://island-state";
/// 灵动岛向主窗口派发跳转动作（定向发给主窗口）。
pub const ISLAND_MAIN_ACTION_EVENT: &str = "axon://island-main-action";
/// 灵动岛向主窗口静默通报会话创建/提交/问答已变更，不抢焦点。
pub const ISLAND_SESSION_CHANGED_EVENT: &str = "axon://island-session-changed";
/// 灵动岛向主窗口同步实时语音唤醒监听状态（定向发给主窗口）。
pub const ISLAND_WAKE_STATUS_EVENT: &str = "axon://island-wake-status";
/// 人格资料或形象资产更新事件（跨窗刷新头像与问候）。
pub const PERSONA_UPDATED_EVENT: &str = "axon://persona-updated";
/// 灵动岛接管系统通知的实时消息事件（定向发给灵动岛）。
pub const ISLAND_NOTIFICATION_EVENT: &str = "axon://island-notification";
/// 灵动岛冷启动未解锁 Web Audio 时的主窗提示音兜底事件（定向发给主窗口）。
pub const ISLAND_AUDIO_FALLBACK_EVENT: &str = "axon://island-audio-fallback";

/// 投递到灵动岛的系统消息载荷。
#[derive(Debug, Clone)]
pub struct IslandNotificationInput {
    /// 消息类别：`turn` / `question` / `update` / `test`。
    pub kind: String,
    /// 语义色调：`ok` / `warning` / `danger` / `info`。
    pub tone: String,
    /// 主标题（如会话标题或版本提醒标题）。
    pub title: String,
    /// 摘要正文。
    pub body: String,
    /// 关联会话标识（点击卡片直达主窗对应会话）。
    pub session_id: Option<String>,
    /// 非会话类动作（如 `open_settings`）。
    pub action: Option<String>,
    /// 目标设置分区（如 `about`）。
    pub settings_section: Option<String>,
    /// 为真时静默呈现微动画不重复播音（用于设置页试听已播音的场景）。
    pub silent: bool,
}

/// 拖拽松手后触发磁吸判定的静默窗口（毫秒）：留出挑选落点停顿余量。
const DRAG_SETTLE_DELAY_MS: u64 = 380;
/// 零位移拖拽后自动复位拖拽标记的保护超时（毫秒）。
const DRAG_IDLE_ABORT_MS: u64 = 1_200;
/// 拖拽静默监测轮询步长（毫秒）。
const DRAG_POLL_STEP_MS: u64 = 40;
/// 程序化改位置/尺寸期间忽略 `Moved` 事件的保护窗（毫秒）。
const PROGRAMMATIC_MOVE_GUARD_MS: u64 = 320;
/// 灵动岛首帧就绪兜底超时（毫秒）：前端异常时仍能按时显现。
const READY_REVEAL_TIMEOUT_MS: u64 = 450;

/// 应用句柄缓存，供无句柄 IPC 与偏好变更同步浮窗。
static APP: OnceLock<AppHandle> = OnceLock::new();
/// 进程级平台能力缓存（启动探测一次，生命周期内不变）。
static CAPABILITY: OnceLock<IslandCapability> = OnceLock::new();
/// 当前灵动岛视觉形态（折叠 / 隐身 / 展开高度）。
static SURFACE_MODE: OnceLock<Mutex<IslandSurfaceMode>> = OnceLock::new();
/// 上一次实际下发给系统的窗口几何，用于跳过无变化重排并确定缩放/定位先后顺序。
static LAST_FRAME: OnceLock<Mutex<Option<IslandWindowFrame>>> = OnceLock::new();
/// 灵动岛 WebView 是否已报到首帧就绪。
static ISLAND_READY: AtomicBool = AtomicBool::new(false);
/// 灵动岛当前是否持有活跃语音通话（主窗收进托盘时据此避免误挂断）。
static ISLAND_VOICE_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 用户是否正在原生拖拽灵动岛窗口。
static DRAGGING: AtomicBool = AtomicBool::new(false);
/// 本次拖拽是否收到过至少一次真实位移事件。
static DRAG_MOVED: AtomicBool = AtomicBool::new(false);
/// 单实例拖拽静默守护任务是否正在运行（避免每次 `Moved` 派生新线程）。
static DRAG_SETTLE_RUNNING: AtomicBool = AtomicBool::new(false);
/// 最近一次真实拖拽位移时刻。
static LAST_DRAG_MOVE_AT: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
/// 最近一次程序化移动窗口的时刻，用来区分宿主重定位与用户拖拽。
static PROGRAMMATIC_UNTIL: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();

/// 获取当前平台的灵动岛支持结论。
#[must_use]
pub fn capability() -> IslandCapability {
    CAPABILITY.get_or_init(detect_capability).clone()
}

/// 灵动岛当前是否处于活跃免提语音通话中。
#[must_use]
pub fn is_voice_active() -> bool {
    ISLAND_VOICE_ACTIVE.load(Ordering::SeqCst)
}

/// 当前是否应由独立灵动岛接管系统级桌面通知。
///
/// 仅当平台支持、用户开启了灵动岛、已过引导期且独立浮窗确实存活时才接管；
/// 任一条件不满足均返回 `false`，由调用方无缝回落至操作系统原生通知。
#[must_use]
pub fn is_active_for_notifications(app: &AppHandle) -> bool {
    if !capability().supported || onboarding_active() {
        return false;
    }
    let prefs = crate::connection::runtime().island_preferences();
    prefs.enabled && app.get_webview_window(ISLAND_WINDOW_LABEL).is_some()
}

/// 当灵动岛处于启用且存活状态时接管系统通知，返回 `true` 表示已由灵动岛呈递。
pub fn deliver_notification(app: &AppHandle, input: IslandNotificationInput) -> bool {
    if !is_active_for_notifications(app) {
        return false;
    }
    crate::companion_island_ipc::emit_notification(app, input);
    true
}

/// 启动阶段注入应用句柄，并按当前持久化偏好初始化灵动岛浮窗。
pub fn install(app: &AppHandle) {
    let _ = APP.set(app.clone());
    let _ = CAPABILITY.get_or_init(detect_capability);
    let prefs = crate::connection::runtime().island_preferences();
    sync_with_preferences(app, &prefs);
}

/// 同步灵动岛窗口的原生暗/亮外观，并向双窗口广播最新主题标识。
pub fn sync_theme(theme: &str, is_dark: bool) {
    let Some(app) = APP.get() else {
        return;
    };
    if let Some(window) = app.get_webview_window(ISLAND_WINDOW_LABEL) {
        let target = if is_dark { Theme::Dark } else { Theme::Light };
        let _ = window.set_theme(Some(target));
    }
    let _ = app.emit(THEME_CHANGED_EVENT, theme);
}

/// 偏好变更后同步独立浮窗可见性与位置，并向所有窗口广播最新偏好。
pub fn apply_preferences(prefs: &IslandPreferences) {
    let Some(app) = APP.get() else {
        return;
    };
    sync_with_preferences(app, prefs);
    let _ = app.emit(ISLAND_PREFS_EVENT, prefs);
}

/// 托盘菜单切换灵动岛显隐：写入持久化开关并即时生效。
pub fn toggle_from_tray(app: &AppHandle) {
    if !capability().supported {
        return;
    }
    let runtime = crate::connection::runtime();
    let mut prefs = runtime.island_preferences();
    prefs.enabled = !prefs.enabled;
    if let Ok(saved) = runtime.set_island_preferences(prefs) {
        sync_with_preferences(app, &saved);
        let _ = app.emit(ISLAND_PREFS_EVENT, &saved);
    }
}

/// 零档案首开引导期间暂不弹出灵动岛，避免干扰首次连接流程。
fn onboarding_active() -> bool {
    crate::connection::runtime().onboarding_version() == 0
}

/// 引导完成或跳过后重新同步灵动岛显隐状态。
pub fn refresh_visibility(app: &AppHandle) {
    let prefs = crate::connection::runtime().island_preferences();
    sync_with_preferences(app, &prefs);
}

/// 按给定偏好决定创建、定位或彻底销毁灵动岛窗口。
///
/// 关闭开关或引导期直接销毁辅助 WebView 窗口，彻底释放第二个渲染进程与内存，
/// 避免隐藏窗口持续占用内存、消耗桌面合成资源或干扰主窗内存看护水位。
fn sync_with_preferences(app: &AppHandle, prefs: &IslandPreferences) {
    if !capability().supported || !prefs.enabled || onboarding_active() {
        teardown_island_window(app);
        return;
    }
    let Ok((window, created)) = ensure_window(app) else {
        return;
    };
    let mode = current_surface_mode();
    position_window(&window, prefs, mode, created);
    if !created || ISLAND_READY.load(Ordering::SeqCst) {
        let _ = window.show();
    } else {
        // 新建窗口等待前端首帧就绪再显形（450ms 兜底），彻底消除透明白闪。
        spawn_reveal_fallback(app.clone());
    }
}

/// 彻底收口并销毁辅助灵动岛窗口，重置全部宿主运行态槽位与唤醒状态。
fn teardown_island_window(app: &AppHandle) {
    if ISLAND_VOICE_ACTIVE.swap(false, Ordering::SeqCst) {
        crate::voice::stop_session_for_owner(ISLAND_WINDOW_LABEL);
    }
    ISLAND_READY.store(false, Ordering::SeqCst);
    DRAGGING.store(false, Ordering::SeqCst);
    DRAG_MOVED.store(false, Ordering::SeqCst);
    set_surface_mode(IslandSurfaceMode::Collapsed);
    *last_frame_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    crate::companion_island_ipc::reset_wake_status_off(app);
    if let Some(window) = app.get_webview_window(ISLAND_WINDOW_LABEL) {
        let _ = window.destroy();
    }
}

pub(crate) fn spawn_reveal_fallback(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(READY_REVEAL_TIMEOUT_MS)).await;
        reveal_if_enabled(&app);
    });
}

/// 按需显现已启用的灵动岛窗口（幂等）。
pub(crate) fn reveal_if_enabled(app: &AppHandle) {
    let prefs = crate::connection::runtime().island_preferences();
    if !capability().supported || !prefs.enabled || onboarding_active() {
        return;
    }
    if let Some(window) = app.get_webview_window(ISLAND_WINDOW_LABEL) {
        let _ = window.show();
    }
}

/// 创建（或复用）独立透明置顶的 `companion-island` 窗口；返回 `(窗口, 是否本次新建)`。
pub(crate) fn ensure_window_ready(app: &AppHandle) -> tauri::Result<(WebviewWindow, bool)> {
    ensure_window(app)
}

/// 创建（或复用）独立透明置顶的 `companion-island` 窗口；返回 `(窗口, 是否本次新建)`。
fn ensure_window(app: &AppHandle) -> tauri::Result<(WebviewWindow, bool)> {
    if let Some(existing) = app.get_webview_window(ISLAND_WINDOW_LABEL) {
        return Ok((existing, false));
    }
    ISLAND_READY.store(false, Ordering::SeqCst);
    let prefs = crate::connection::runtime().island_preferences();
    let monitor = primary_monitor_geometry(app);
    let frame = compute_window_frame(
        monitor.logical_work_area(),
        prefs.edge,
        prefs.offset_ratio(),
        IslandSurfaceMode::Collapsed,
    );
    let builder = WebviewWindowBuilder::new(
        app,
        ISLAND_WINDOW_LABEL,
        WebviewUrl::App("index.html?surface=island".into()),
    )
    .title("Axon 灵动岛")
    .inner_size(frame.width, frame.height)
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .resizable(false)
    .shadow(false)
    .visible(false)
    .focused(false)
    // 与主窗口一致关闭原生拖放拦截，让系统拖入的文件直接到达前端 `onDrop` 暂存附件。
    .disable_drag_drop_handler();

    let window = builder.build()?;
    let phys = monitor.physical_position_for(frame);
    let _ = window.set_position(phys);
    *last_frame_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(frame);
    // Windows WebView2 对受信任本地源静默放行麦克风权限，杜绝浏览器式 URL 权限栏。
    let _ = axon_webview2_failure::install_media_permission(&window);
    let _ = window.set_theme(Some(crate::window_effects::stored_window_theme()));
    #[cfg(target_os = "macos")]
    {
        let _ = window.set_visible_on_all_workspaces(true);
    }
    watch_window_events(&window);
    Ok((window, true))
}

/// 监听灵动岛窗口事件：系统关闭（如 Alt+F4）同步持久化开关并广播，拖拽期间跟踪位移与松手信号。
fn watch_window_events(window: &WebviewWindow) {
    let handle = window.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            let app = handle.app_handle().clone();
            let runtime = crate::connection::runtime();
            let mut prefs = runtime.island_preferences();
            if prefs.enabled {
                prefs.enabled = false;
                let saved = runtime
                    .set_island_preferences(prefs.clone())
                    .unwrap_or(prefs);
                let _ = app.emit(ISLAND_PREFS_EVENT, &saved);
            }
            teardown_island_window(&app);
        }
        WindowEvent::Moved(_) => {
            if !DRAGGING.load(Ordering::SeqCst) || is_programmatic_move_active() {
                return;
            }
            DRAG_MOVED.store(true, Ordering::SeqCst);
            *last_drag_move_slot()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
        }
        WindowEvent::ScaleFactorChanged { .. } if !DRAGGING.load(Ordering::SeqCst) => {
            let prefs = crate::connection::runtime().island_preferences();
            if prefs.enabled {
                position_window(&handle, &prefs, current_surface_mode(), true);
            }
        }
        _ => {}
    });
}

/// 启动唯一一个拖拽收尾监测协程：等位移静默后执行磁吸。
pub(crate) fn spawn_drag_settle_watcher(window: WebviewWindow) {
    if DRAG_SETTLE_RUNNING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        struct RunningGuard;
        impl Drop for RunningGuard {
            fn drop(&mut self) {
                DRAG_SETTLE_RUNNING.store(false, Ordering::SeqCst);
            }
        }
        let _guard = RunningGuard;
        loop {
            tokio::time::sleep(Duration::from_millis(DRAG_POLL_STEP_MS)).await;
            if !DRAGGING.load(Ordering::SeqCst) {
                break;
            }
            let last_move = *last_drag_move_slot()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let quiet = last_move.map_or(Duration::ZERO, |at| at.elapsed());
            if DRAG_MOVED.load(Ordering::SeqCst) {
                if quiet >= Duration::from_millis(DRAG_SETTLE_DELAY_MS) {
                    if DRAGGING.swap(false, Ordering::SeqCst) {
                        snap_window_after_drag(&window);
                    }
                    break;
                }
            } else if quiet >= Duration::from_millis(DRAG_IDLE_ABORT_MS) {
                DRAGGING.store(false, Ordering::SeqCst);
                break;
            }
        }
    });
}

/// 拖拽静默后按当前所在显示器的物理坐标换算相对中心点，磁吸到最近边缘并落盘偏好。
fn snap_window_after_drag(window: &WebviewWindow) {
    let Ok(outer) = window.outer_position() else {
        return;
    };
    let Ok(size) = window.inner_size() else {
        return;
    };
    let monitor = monitor_geometry(window);
    // 统一在当前显示器相对逻辑坐标系下判定最近边，彻底规避异构 DPI 多屏偏移漂移。
    let center_x =
        (f64::from(outer.x) + f64::from(size.width) * 0.5 - monitor.phys_origin_x) / monitor.scale;
    let center_y =
        (f64::from(outer.y) + f64::from(size.height) * 0.5 - monitor.phys_origin_y) / monitor.scale;
    let (edge, offset_permille) =
        snap_center_to_edge(center_x, center_y, monitor.logical_work_area());

    let runtime = crate::connection::runtime();
    let mut prefs = runtime.island_preferences();
    prefs.edge = edge;
    prefs.offset_permille = offset_permille;
    let saved = runtime.set_island_preferences(prefs).unwrap_or_else(|_| {
        let mut fallback = runtime.island_preferences();
        fallback.edge = edge;
        fallback.offset_permille = offset_permille;
        fallback
    });
    position_window(window, &saved, current_surface_mode(), true);
    let _ = window.app_handle().emit(ISLAND_PREFS_EVENT, &saved);
}

/// 按当前形态与偏好更新窗口外框尺寸和坐标（同框跳过，展开/收缩按方向排定次序减闪烁）。
pub(crate) fn position_window(
    window: &WebviewWindow,
    prefs: &IslandPreferences,
    mode: IslandSurfaceMode,
    force: bool,
) {
    let monitor = monitor_geometry(window);
    let frame = compute_window_frame(
        monitor.logical_work_area(),
        prefs.edge,
        prefs.offset_ratio(),
        mode,
    );
    let previous = {
        let mut slot = last_frame_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force && *slot == Some(frame) {
            return;
        }
        slot.replace(frame)
    };
    mark_programmatic_move();
    let phys_pos = monitor.physical_position_for(frame);
    let growing_up_or_left = previous.is_some_and(|prev| {
        (frame.width > prev.width || frame.height > prev.height)
            && (frame.x < prev.x || frame.y < prev.y)
    });
    if growing_up_or_left {
        let _ = window.set_position(phys_pos);
        let _ = window.set_size(LogicalSize::new(frame.width, frame.height));
    } else {
        let _ = window.set_size(LogicalSize::new(frame.width, frame.height));
        let _ = window.set_position(phys_pos);
    }
}

/// 单个显示器的物理原点、缩放因子与相对逻辑宽高（天然支持负坐标与异构 DPI 多屏）。
#[derive(Debug, Clone, Copy)]
struct MonitorGeometry {
    phys_origin_x: f64,
    phys_origin_y: f64,
    scale: f64,
    logical_width: f64,
    logical_height: f64,
}

impl MonitorGeometry {
    fn from_monitor(monitor: &Monitor) -> Self {
        let area = monitor.work_area();
        let scale = monitor.scale_factor().max(0.5);
        Self {
            phys_origin_x: f64::from(area.position.x),
            phys_origin_y: f64::from(area.position.y),
            scale,
            logical_width: f64::from(area.size.width) / scale,
            logical_height: f64::from(area.size.height) / scale,
        }
    }

    fn fallback() -> Self {
        Self {
            phys_origin_x: 0.0,
            phys_origin_y: 0.0,
            scale: 1.0,
            logical_width: 1440.0,
            logical_height: 900.0,
        }
    }

    fn logical_work_area(self) -> WorkAreaRect {
        WorkAreaRect {
            x: 0.0,
            y: 0.0,
            width: self.logical_width,
            height: self.logical_height,
        }
    }

    fn physical_position_for(self, frame: IslandWindowFrame) -> PhysicalPosition<i32> {
        let px = (self.phys_origin_x + frame.x * self.scale).round();
        let py = (self.phys_origin_y + frame.y * self.scale).round();
        // SAFETY-FREE 范围夹取：屏幕像素坐标远小于 i32 极值。
        let ix = px.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        let iy = py.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        PhysicalPosition::new(ix, iy)
    }
}

/// 取窗口所在显示器的几何描述；拿不到时退回主显示器。
fn monitor_geometry(window: &WebviewWindow) -> MonitorGeometry {
    if let Ok(Some(monitor)) = window.current_monitor() {
        return MonitorGeometry::from_monitor(&monitor);
    }
    if let Ok(Some(monitor)) = window.primary_monitor() {
        return MonitorGeometry::from_monitor(&monitor);
    }
    primary_monitor_geometry(window.app_handle())
}

/// 取应用主显示器的几何描述。
fn primary_monitor_geometry(app: &AppHandle) -> MonitorGeometry {
    if let Ok(Some(monitor)) = app.primary_monitor() {
        return MonitorGeometry::from_monitor(&monitor);
    }
    MonitorGeometry::fallback()
}

fn surface_mode_slot() -> &'static Mutex<IslandSurfaceMode> {
    SURFACE_MODE.get_or_init(|| Mutex::new(IslandSurfaceMode::Collapsed))
}

fn current_surface_mode() -> IslandSurfaceMode {
    *surface_mode_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn set_surface_mode(mode: IslandSurfaceMode) {
    *surface_mode_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
}

pub(crate) fn mark_island_ready() {
    ISLAND_READY.store(true, Ordering::SeqCst);
}

pub(crate) fn is_island_ready() -> bool {
    ISLAND_READY.load(Ordering::SeqCst)
}

pub(crate) fn set_voice_active_flag(active: bool) {
    ISLAND_VOICE_ACTIVE.store(active, Ordering::SeqCst);
}

pub(crate) fn mark_drag_begin(now: Instant) {
    clear_programmatic_move();
    DRAG_MOVED.store(false, Ordering::SeqCst);
    touch_drag_move(now);
    DRAGGING.store(true, Ordering::SeqCst);
}

pub(crate) fn cancel_drag_state() {
    DRAGGING.store(false, Ordering::SeqCst);
}

pub(crate) fn touch_drag_move(now: Instant) {
    *last_drag_move_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(now);
}

fn last_frame_slot() -> &'static Mutex<Option<IslandWindowFrame>> {
    LAST_FRAME.get_or_init(|| Mutex::new(None))
}

fn last_drag_move_slot() -> &'static Mutex<Option<Instant>> {
    LAST_DRAG_MOVE_AT.get_or_init(|| Mutex::new(None))
}

fn mark_programmatic_move() {
    *PROGRAMMATIC_UNTIL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(Instant::now() + Duration::from_millis(PROGRAMMATIC_MOVE_GUARD_MS));
}

fn clear_programmatic_move() {
    *PROGRAMMATIC_UNTIL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

fn is_programmatic_move_active() -> bool {
    let guard = PROGRAMMATIC_UNTIL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.is_some_and(|until| Instant::now() < until)
}

/// 复位当前停靠边偏移至居中（`5000`）并同步浮窗位置。
pub fn reset_position() -> Result<IslandPreferences, String> {
    let runtime = crate::connection::runtime();
    let mut prefs = runtime.island_preferences();
    prefs.offset_permille = CENTER_OFFSET_PERMILLE;
    let saved = runtime.set_island_preferences(prefs)?;
    apply_preferences(&saved);
    Ok(saved)
}
