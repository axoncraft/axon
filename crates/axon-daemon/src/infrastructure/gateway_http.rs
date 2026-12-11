//! Gateway HTTP Webhook 传输适配器。
//!
//! 传输由 axum（hyper + tokio）承载：请求解析、连接管理、优雅停机都交给框架，
//! 本模块只负责生命周期与运行态装配。同步业务统一在线程池执行，运行时的 IO
//! 线程不再被慢请求占住，因此单个慢请求不会把其后所有请求一起拖住。
//!
//! 生命周期口径未变：`start` 同步完成监听绑定，绑定失败如实上抛；`drain` 只
//! 发出停机信号，不阻塞调用方；`stop` 发出信号并等待服务线程收口。

#[path = "gateway_http_events.rs"]
mod gateway_http_events;
#[path = "gateway_http_notifications.rs"]
mod gateway_http_notifications;
#[path = "gateway_http_notifications_http.rs"]
mod gateway_http_notifications_http;
#[path = "gateway_http_response.rs"]
mod gateway_http_response;
#[path = "gateway_http_routes.rs"]
mod gateway_http_routes;
#[path = "gateway_mobile_push_ws.rs"]
mod gateway_mobile_push_ws;
#[path = "gateway_route_limits.rs"]
mod gateway_route_limits;
#[path = "gateway_voice.rs"]
mod gateway_voice;
#[path = "gateway_voice_dual_brain.rs"]
mod gateway_voice_dual_brain;
#[path = "gateway_voice_endpointing.rs"]
mod gateway_voice_endpointing;
#[path = "gateway_voice_frames.rs"]
mod gateway_voice_frames;
#[path = "gateway_voice_handoffs.rs"]
mod gateway_voice_handoffs;
#[path = "gateway_voice_metrics.rs"]
mod gateway_voice_metrics;
#[path = "gateway_voice_out_frames.rs"]
mod gateway_voice_out_frames;
#[path = "gateway_voice_provider.rs"]
mod gateway_voice_provider;
#[path = "gateway_voice_ready.rs"]
mod gateway_voice_ready;
#[path = "gateway_voice_tts.rs"]
mod gateway_voice_tts;
#[path = "gateway_voice_turn.rs"]
mod gateway_voice_turn;
#[path = "gateway_voice_turn_stream.rs"]
mod gateway_voice_turn_stream;
#[path = "gateway_voice_worker.rs"]
mod gateway_voice_worker;
#[path = "voice_asr_dashscope.rs"]
mod voice_asr_dashscope;
#[path = "voice_asr_volc.rs"]
mod voice_asr_volc;
#[path = "voice_duplex_transport.rs"]
mod voice_duplex_transport;
#[path = "voice_front_brain.rs"]
mod voice_front_brain;
#[path = "voice_pcm_resample.rs"]
mod voice_pcm_resample;
#[path = "voice_tone.rs"]
mod voice_tone;
#[path = "voice_tts_dashscope.rs"]
mod voice_tts_dashscope;
#[path = "voice_tts_stream.rs"]
mod voice_tts_stream;
#[path = "voice_tts_volc.rs"]
mod voice_tts_volc;
#[path = "voice_uplink_denoiser.rs"]
mod voice_uplink_denoiser;
#[path = "voice_vocabulary.rs"]
mod voice_vocabulary;
pub use super::gateway_http_handler::{GatewayHttpResponse, GatewayHttpRouteHandler};
pub use gateway_http_notifications::{
    DEFAULT_NOTIFICATION_ICON, DEFAULT_NOTIFICATION_STATUS, GatewayNotificationBackend,
    MAX_NOTIFICATION_CORRELATION_KEY_CHARS, MAX_NOTIFICATION_ID_CHARS, MAX_NOTIFICATION_LINKS,
    MAX_NOTIFICATION_TITLE_CHARS, NOTIFICATIONS_ITEM_PATH, NOTIFICATIONS_PATH,
    NotificationBackendError, NotificationDismissReceipt, NotificationListItem,
    NotificationListReceipt, NotificationRateLimiter, NotificationSource, NotificationSubmission,
    NotificationSubmitBody, NotificationSubmitReceipt, backend_error_response, parse_submission,
};
pub use gateway_voice::{VoiceTimeouts, should_skip_asr_correction};
pub use gateway_voice_provider::{
    VoiceAsrConfig, VoiceRuntime, VoiceRuntimeHandle, VoiceTtsCatalogEntry, VoiceTtsConfig,
};
pub use voice_asr_dashscope::DashscopeAsrConfig;
pub use voice_asr_volc::VolcAsrConfig;
pub use voice_front_brain::{
    AsrCorrectionRequest, FrontBrainHandoffSnapshot, FrontBrainMessage, FrontBrainPendingQuestion,
    FrontBrainRequest, FrontBrainRole, FrontBrainToolCall, FrontBrainToolSpec,
    FrontBrainTurnOutput, TOOL_ANSWER_QUESTION, TOOL_CANCEL_HANDOFF, TOOL_COMPACT_CONTEXT,
    TOOL_HANDOFF_TO_AGENT, TOOL_QUERY_HANDOFF, VoiceFrontBrain, VoiceSessionControl,
    build_asr_correction_system_prompt, build_front_brain_system_prompt,
    build_front_brain_system_prompt_with_tone_tags, format_front_brain_handoff_snapshot,
    format_front_brain_session_context, format_front_brain_session_context_with_terms,
    front_brain_tools,
};
pub use voice_tts_dashscope::DashscopeTtsConfig;
pub use voice_tts_volc::VolcTtsConfig;

use super::event_scripts::EventProviderRegistry;
use super::gateway_auth::{GatewayPairingError, GatewayPairingStore, PairingDevice};
use super::gateway_kernel::{GatewayAdapter, GatewayContext};
use super::log_sink::LogSink;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, Semaphore, watch};
/// Adapter ID。
const ADAPTER_ID: &str = "gateway-http";
/// 请求体默认上限。
///
/// 传输层不靠限制解决问题：工具结果等大内容在进入事件流之前就按预算裁剪并落归档，
/// 因此这里的上限只用来挡住失控的对端，取值与 dsh 的 HTTP 面一致（300 MiB）。
/// 超过时按 413 明确拒绝，不做静默截断。
const DEFAULT_MAX_BODY_BYTES: usize = 300 * 1024 * 1024;
/// 运行时工作线程数：只承担协议与调度，业务在阻塞池执行。
const RUNTIME_WORKER_THREADS: usize = 4;
/// 阻塞型业务的并发上限；与既有实现的 worker × 队列量级对齐。
const BLOCKING_CONCURRENCY: usize = 64;
/// 只读业务的并发上限：读数自己的池，与提交池互不占位。
const READING_CONCURRENCY: usize = 48;
/// 阻塞池排队预算：超过即快速失败，不无限排队。
const SATURATION_WAIT: Duration = Duration::from_secs(5);
/// 慢请求阈值：超过即按 WARNING 记录，供事后归因。
const SLOW_REQUEST_MS: u128 = 500;
/// 请求头总字节上限。
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// 停机时等待同口 WebSocket 会话完成 Close 握手的最长时限。
const WS_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// 配对兑换接口限流窗口时长。
const PAIR_REDEEM_WINDOW: Duration = Duration::from_secs(60);
/// 配对兑换接口单源 IP 每窗口最大请求数。
const PAIR_REDEEM_PER_IP_LIMIT: usize = 20;
/// 配对兑换接口全局每窗口最大请求数。
const PAIR_REDEEM_GLOBAL_LIMIT: usize = 60;
/// 配对限流器最多追踪的源 IP 数量（超出时驱逐过期/最旧条目防内存膨胀）。
const PAIR_REDEEM_MAX_TRACKED_IPS: usize = 1024;

struct RateWindow {
    started_at: Instant,
    count: usize,
}

/// `/gateway/v1/pair/redeem` 未鉴权配对兑换限流器（按 socket 源 IP + 全局双桶）。
pub(super) struct PairRedeemLimiter {
    global: RateWindow,
    per_ip: HashMap<IpAddr, RateWindow>,
}

impl PairRedeemLimiter {
    fn new() -> Self {
        Self {
            global: RateWindow {
                started_at: Instant::now(),
                count: 0,
            },
            per_ip: HashMap::new(),
        }
    }

    /// 检查并记录一次请求；超过单 IP 或全局预算返回 `false`。
    pub(super) fn check_and_record(&mut self, peer_ip: Option<IpAddr>) -> bool {
        let now = Instant::now();
        if now.duration_since(self.global.started_at) >= PAIR_REDEEM_WINDOW {
            self.global = RateWindow {
                started_at: now,
                count: 0,
            };
        }
        if self.global.count >= PAIR_REDEEM_GLOBAL_LIMIT {
            return false;
        }
        if let Some(ip) = peer_ip {
            if !self.per_ip.contains_key(&ip) && self.per_ip.len() >= PAIR_REDEEM_MAX_TRACKED_IPS {
                self.per_ip
                    .retain(|_, window| now.duration_since(window.started_at) < PAIR_REDEEM_WINDOW);
                if self.per_ip.len() >= PAIR_REDEEM_MAX_TRACKED_IPS
                    && let Some(oldest_ip) = self
                        .per_ip
                        .iter()
                        .min_by_key(|(_, window)| window.started_at)
                        .map(|(candidate, _)| *candidate)
                {
                    self.per_ip.remove(&oldest_ip);
                }
            }
            let entry = self.per_ip.entry(ip).or_insert(RateWindow {
                started_at: now,
                count: 0,
            });
            if now.duration_since(entry.started_at) >= PAIR_REDEEM_WINDOW {
                *entry = RateWindow {
                    started_at: now,
                    count: 0,
                };
            }
            if entry.count >= PAIR_REDEEM_PER_IP_LIMIT {
                return false;
            }
            entry.count += 1;
        }
        self.global.count += 1;
        true
    }
}

/// 同口 WebSocket 升级会话存活守卫：保证停机时等待 Close 握手及流转发线程退出。
pub(super) struct WsSessionGuard {
    active_count: Arc<AtomicUsize>,
    drained: Arc<Notify>,
}

impl WsSessionGuard {
    pub(super) fn enter(state: &GatewayHttpState) -> Self {
        state.active_ws_sessions.fetch_add(1, Ordering::AcqRel);
        Self {
            active_count: Arc::clone(&state.active_ws_sessions),
            drained: Arc::clone(&state.ws_drained),
        }
    }
}

impl Drop for WsSessionGuard {
    fn drop(&mut self) {
        if self.active_count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.drained.notify_waiters();
        }
    }
}

/// 阻塞池归属：读数与提交分开排队。
///
/// 同一个池里，桌面每 5 秒一次的运行态读数、上下文快照与交互结果查询会和消息提交抢
/// 名额：读数一多，提交就要在 `SATURATION_WAIT` 里等，这段等待直接加在首字之前。
/// 分池之后提交永远有自己的名额，读数再多也只影响读数自己的延迟。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BlockingClass {
    /// 提交与写入：消息提交、显式收口。
    Submit,
    /// 只读：运行态证据、上下文快照、交互结果查询。
    Read,
}

impl BlockingClass {
    /// 按请求方法归类：GET 是只读，其余一律按提交处理。
    ///
    /// 路由族已经在准入阶段校验过方法，因此这里不需要再看路径。
    pub(super) fn of(method: &axum::http::Method) -> Self {
        if method.is_safe() {
            Self::Read
        } else {
            Self::Submit
        }
    }
}

/// 网关运行态：请求处理共享的一份状态。
pub(super) struct GatewayHttpState {
    /// 内核上下文：事件提交、交互查询、鉴权与连接准入都经它。
    pub(super) context: GatewayContext,
    /// provider 事件注册表。
    pub(super) providers: Arc<EventProviderRegistry>,
    /// 外部扩展路由处理器。
    pub(super) route_handler: Option<Arc<dyn GatewayHttpRouteHandler>>,
    /// 通知应用后端；未装配时通知入口返回 503。
    pub(super) notification_backend: Option<Arc<dyn GatewayNotificationBackend>>,
    /// 通知提交限流器。
    pub(super) notification_rate_limiter: Arc<NotificationRateLimiter>,
    /// 请求体上限。
    pub(super) max_body_bytes: usize,
    /// 结构化日志出口；未注入时静默，不影响请求路径。
    log_sink: Option<Arc<dyn LogSink>>,
    /// 阻塞型业务的并发闸门：只服务提交与写入。
    pub(super) blocking: Arc<Semaphore>,
    /// 只读业务的并发闸门：读数不占提交的名额。
    pub(super) readings: Arc<Semaphore>,
    /// 语音运行态指标。
    pub(super) voice_metrics: Arc<gateway_voice_metrics::VoiceMetrics>,
    /// 语音会话超时口径。
    pub(super) voice_timeouts: gateway_voice::VoiceTimeouts,
    /// 语音运行态热更新句柄：由 `[voice]` 段映射注入，配置或密钥保存后立即刷新。
    pub(super) voice_runtime: gateway_voice_provider::VoiceRuntimeHandle,
    /// 语音前脑实现：可选；缺失或不可用时回退 M3 直投模式。
    pub(super) voice_front_brain: Option<Arc<dyn VoiceFrontBrain>>,
    /// 语音会话控制：中止运行中主会话委派 / 口头作答等待中的提问。
    pub(super) voice_session_control: Option<Arc<dyn VoiceSessionControl>>,
    /// 当前持有活跃语音连接的工作区锁集合（同工作区同一时刻只允许一路语音）。
    pub(super) active_voice_workspaces: Arc<Mutex<HashSet<String>>>,
    /// 同口挂载 WebSocket 会话共享的停机标志。
    pub(super) stop: Arc<AtomicBool>,
    /// 一次性扫码配对存储；未装配时 `/gateway/v1/pair/redeem` 返回 503。
    pub(super) pairing_store: Option<Arc<GatewayPairingStore>>,
    /// 配对兑换限流器。
    pub(super) pair_redeem_limiter: Arc<Mutex<PairRedeemLimiter>>,
    /// 同口升级的活跃 WebSocket 会话计数。
    pub(super) active_ws_sessions: Arc<AtomicUsize>,
    /// 活跃 WebSocket 会话归零通知。
    pub(super) ws_drained: Arc<Notify>,
    /// 移动端后台推送分发器（为 `GET /api/v1/mobile/push/ws` 提供实时信箱流与启停状态）。
    pub(super) mobile_push_dispatcher:
        Option<Arc<crate::infrastructure::mobile_push_dispatcher::MobilePushDispatcher>>,
    /// 测试注入的宿主传输工厂；生产恒为 `None`。
    #[cfg(test)]
    pub(super) voice_host: Option<gateway_voice_worker::HostLauncher>,
}

impl GatewayHttpState {
    /// 写一条结构化日志；未注入 sink 时什么也不做。
    pub(super) fn log(&self, level: &str, message: &str) {
        if let Some(sink) = self.log_sink.as_deref() {
            sink.append(level, message);
        }
    }

    /// 写一条访问日志；未注入 sink 时什么也不做。
    pub(super) fn log_access(&self, level: &str, message: &str) {
        self.log(level, message);
    }

    /// 按请求类别给出对应的阻塞池。
    pub(super) fn blocking_pool(&self, class: BlockingClass) -> &Arc<Semaphore> {
        match class {
            BlockingClass::Submit => &self.blocking,
            BlockingClass::Read => &self.readings,
        }
    }
}

/// HTTP Webhook 适配器。
pub struct HttpGatewayAdapter {
    bind_addr: String,
    max_body_bytes: usize,
    providers: Arc<EventProviderRegistry>,
    shutdown: Mutex<Option<watch::Sender<bool>>>,
    handle: Mutex<Option<JoinHandle<()>>>,
    local_addr: Mutex<Option<SocketAddr>>,
    route_handler: Option<Arc<dyn GatewayHttpRouteHandler>>,
    notification_backend: Option<Arc<dyn GatewayNotificationBackend>>,
    log_sink: Option<Arc<dyn LogSink>>,
    stop: Arc<AtomicBool>,
    pairing_store: Option<Arc<GatewayPairingStore>>,
    voice_timeouts: gateway_voice::VoiceTimeouts,
    voice_runtime: gateway_voice_provider::VoiceRuntimeHandle,
    voice_front_brain: Option<Arc<dyn VoiceFrontBrain>>,
    voice_session_control: Option<Arc<dyn VoiceSessionControl>>,
    mobile_push_dispatcher:
        Option<Arc<crate::infrastructure::mobile_push_dispatcher::MobilePushDispatcher>>,
    /// 测试注入的宿主传输工厂；生产恒为 `None`。
    #[cfg(test)]
    voice_host: Option<gateway_voice_worker::HostLauncher>,
}

impl HttpGatewayAdapter {
    /// 创建使用默认 body 上限的 HTTP 适配器。
    #[must_use]
    pub fn new(bind_addr: impl Into<String>, providers: Arc<EventProviderRegistry>) -> Self {
        Self::new_with_limit(bind_addr, DEFAULT_MAX_BODY_BYTES, providers)
    }

    /// 创建指定 body 上限的 HTTP 适配器。
    #[must_use]
    pub fn new_with_limit(
        bind_addr: impl Into<String>,
        max_body_bytes: usize,
        providers: Arc<EventProviderRegistry>,
    ) -> Self {
        Self {
            bind_addr: bind_addr.into(),
            max_body_bytes: max_body_bytes.max(1),
            providers,
            shutdown: Mutex::new(None),
            handle: Mutex::new(None),
            local_addr: Mutex::new(None),
            route_handler: None,
            notification_backend: None,
            log_sink: None,
            stop: Arc::new(AtomicBool::new(false)),
            pairing_store: None,
            voice_timeouts: gateway_voice::VoiceTimeouts::production(),
            voice_runtime: gateway_voice_provider::VoiceRuntimeHandle::default(),
            voice_front_brain: None,
            voice_session_control: None,
            mobile_push_dispatcher: None,
            #[cfg(test)]
            voice_host: None,
        }
    }

    /// 注册外部扩展路由处理器（例如可观测性 RESTful API）。
    #[must_use]
    pub fn with_route_handler(mut self, handler: Arc<dyn GatewayHttpRouteHandler>) -> Self {
        self.route_handler = Some(handler);
        self
    }

    /// 注入通知应用后端；通知入口的 durable 写入与 wire 发布由它完成。
    #[must_use]
    pub fn with_notification_backend(
        mut self,
        backend: Arc<dyn GatewayNotificationBackend>,
    ) -> Self {
        self.notification_backend = Some(backend);
        self
    }

    /// 注入结构化日志出口；访问日志与饱和告警都写在这里。
    #[must_use]
    pub fn with_log_sink(mut self, sink: Arc<dyn LogSink>) -> Self {
        self.log_sink = Some(sink);
        self
    }

    /// 注入共享的一次性扫码配对存储。
    #[must_use]
    pub fn with_pairing_store(mut self, store: Arc<GatewayPairingStore>) -> Self {
        self.pairing_store = Some(store);
        self
    }

    /// 注入语音会话超时（测试用更短的值，生产用合同值）。
    #[must_use]
    pub fn with_voice_timeouts(mut self, timeouts: VoiceTimeouts) -> Self {
        self.voice_timeouts = timeouts;
        self
    }

    /// 注入语音运行参数快照（单次装配或测试用）。
    #[must_use]
    pub fn with_voice_runtime(mut self, runtime: gateway_voice_provider::VoiceRuntime) -> Self {
        self.voice_runtime = gateway_voice_provider::VoiceRuntimeHandle::new(runtime);
        self
    }

    /// 注入可热更新的语音运行态句柄。
    #[must_use]
    pub fn with_voice_runtime_handle(
        mut self,
        handle: gateway_voice_provider::VoiceRuntimeHandle,
    ) -> Self {
        self.voice_runtime = handle;
        self
    }

    /// 注入语音前脑实现：不注入时自动回退 M3 直投模式。
    #[must_use]
    pub fn with_voice_front_brain(mut self, front_brain: Arc<dyn VoiceFrontBrain>) -> Self {
        self.voice_front_brain = Some(front_brain);
        self
    }

    /// 注入语音会话控制句柄（取消主会话委派 / 提交口头问答）。
    #[must_use]
    pub fn with_voice_session_control(mut self, control: Arc<dyn VoiceSessionControl>) -> Self {
        self.voice_session_control = Some(control);
        self
    }

    /// 注入移动端后台推送分发器，启用 `/api/v1/mobile/push/ws` 实时通知流。
    #[must_use]
    pub fn with_mobile_push_dispatcher(
        mut self,
        dispatcher: Arc<crate::infrastructure::mobile_push_dispatcher::MobilePushDispatcher>,
    ) -> Self {
        self.mobile_push_dispatcher = Some(dispatcher);
        self
    }

    /// 注入进程内脚本宿主（仅测试）：语音闭环用例不启动真实子进程。
    #[cfg(test)]
    #[must_use]
    pub fn with_voice_host(mut self, host: gateway_voice_worker::HostLauncher) -> Self {
        self.voice_host = Some(host);
        self
    }

    /// 实际监听地址；未启动时为 None。绑定端口写 0 时用它取回真实端口。
    #[must_use]
    pub fn local_addr(&self) -> Option<SocketAddr> {
        *self
            .local_addr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 发出停机信号：`drain` 与 `stop` 共用，重复发出是幂等的。
    fn signal_stop(&self) {
        self.stop.store(true, Ordering::Release);
        let guard = self
            .shutdown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(sender) = guard.as_ref() {
            let _ = sender.send(true);
        }
    }
}

impl GatewayAdapter for HttpGatewayAdapter {
    fn adapter_id(&self) -> &str {
        ADAPTER_ID
    }

    fn start(&self, context: GatewayContext) -> Result<(), String> {
        self.stop.store(false, Ordering::Release);
        let listener = TcpListener::bind(&self.bind_addr)
            .map_err(|error| format!("HTTP Gateway 监听 {} 失败：{error}", self.bind_addr))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("HTTP Gateway 设置非阻塞 listener 失败：{error}"))?;
        let bound = listener
            .local_addr()
            .map_err(|error| format!("HTTP Gateway 读取监听地址失败：{error}"))?;

        let (shutdown, receiver) = watch::channel(false);
        *self
            .shutdown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(shutdown);
        *self
            .local_addr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(bound);

        let state = Arc::new(GatewayHttpState {
            context,
            providers: Arc::clone(&self.providers),
            route_handler: self.route_handler.clone(),
            notification_backend: self.notification_backend.clone(),
            notification_rate_limiter: Arc::new(NotificationRateLimiter::default()),
            max_body_bytes: self.max_body_bytes,
            log_sink: self.log_sink.clone(),
            blocking: Arc::new(Semaphore::new(BLOCKING_CONCURRENCY)),
            readings: Arc::new(Semaphore::new(READING_CONCURRENCY)),
            voice_metrics: Arc::new(gateway_voice_metrics::VoiceMetrics::default()),
            voice_timeouts: self.voice_timeouts,
            voice_runtime: self.voice_runtime.clone(),
            voice_front_brain: self.voice_front_brain.clone(),
            voice_session_control: self.voice_session_control.clone(),
            active_voice_workspaces: Arc::new(Mutex::new(HashSet::new())),
            stop: Arc::clone(&self.stop),
            pairing_store: self.pairing_store.clone(),
            pair_redeem_limiter: Arc::new(Mutex::new(PairRedeemLimiter::new())),
            active_ws_sessions: Arc::new(AtomicUsize::new(0)),
            ws_drained: Arc::new(Notify::new()),
            mobile_push_dispatcher: self.mobile_push_dispatcher.clone(),
            #[cfg(test)]
            voice_host: self.voice_host.clone(),
        });
        let handle = thread::spawn(move || run_server(listener, receiver, state));
        *self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
        Ok(())
    }

    fn drain(&self) {
        self.signal_stop();
    }

    fn stop(&self) {
        self.signal_stop();
        if let Some(handle) = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
    }
}

/// 服务线程：建运行时、接管监听、优雅停机。
fn run_server(
    listener: TcpListener,
    shutdown: watch::Receiver<bool>,
    state: Arc<GatewayHttpState>,
) {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(RUNTIME_WORKER_THREADS)
        .enable_all()
        .thread_name("axon-gateway-http")
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            state.log_access("ERROR", &format!("gateway-http 运行时创建失败：{error}"));
            return;
        }
    };
    let max_body_bytes = state.max_body_bytes;
    let failure_state = Arc::clone(&state);
    let drain_state = Arc::clone(&state);
    let outcome = runtime.block_on(async move {
        let listener = tokio::net::TcpListener::from_std(listener)
            .map_err(|error| format!("接管监听失败：{error}"))?;
        let router = gateway_http_routes::router(state, max_body_bytes);
        // 带上连接对端地址：直连请求没有转发头，审计行要靠它记下来源 IP。
        let serve_result = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(wait_for_shutdown(shutdown))
        .await
        .map_err(|error| format!("服务退出：{error}"));

        // 等待已升级的 WebSocket 任务收尾（发送 Close 并 join 流转发线程），超时后再继续。
        let drain_deadline = tokio::time::Instant::now() + WS_DRAIN_TIMEOUT;
        while drain_state.active_ws_sessions.load(Ordering::Acquire) > 0 {
            let notified = drain_state.ws_drained.notified();
            if drain_state.active_ws_sessions.load(Ordering::Acquire) == 0 {
                break;
            }
            let remaining = drain_deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let _ = tokio::time::timeout(remaining, notified).await;
        }
        serve_result
    });
    if let Err(message) = outcome {
        failure_state.log_access("ERROR", &format!("gateway-http {message}"));
    }
}

/// 停机信号：等到 `drain`/`stop` 发出的一次信号，通道关闭时同样收口。
async fn wait_for_shutdown(mut shutdown: watch::Receiver<bool>) {
    while !*shutdown.borrow_and_update() {
        if shutdown.changed().await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
#[path = "gateway_http_tests.rs"]
mod gateway_http_tests;
#[cfg(test)]
#[path = "gateway_http_ws_tests.rs"]
mod gateway_http_ws_tests;
#[cfg(test)]
#[path = "gateway_mobile_push_ws_tests.rs"]
mod gateway_mobile_push_ws_tests;
#[cfg(test)]
#[path = "gateway_voice_closed_loop_tests.rs"]
mod gateway_voice_closed_loop_tests;
#[cfg(test)]
#[path = "gateway_voice_dual_brain_rollover_tests.rs"]
mod gateway_voice_dual_brain_rollover_tests;
#[cfg(test)]
#[path = "gateway_voice_dual_brain_tests.rs"]
mod gateway_voice_dual_brain_tests;
#[cfg(test)]
#[path = "gateway_voice_ws_tests.rs"]
mod gateway_voice_ws_tests;
#[cfg(test)]
#[path = "gateway_http_test_support.rs"]
pub(super) mod test_support;
