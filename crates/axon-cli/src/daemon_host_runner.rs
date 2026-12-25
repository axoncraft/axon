use crate::runtime_paths::daemon_endpoint_for_root;
use axon_config::ConfigLoader;
use axon_daemon::{
    ActiveTurnSteerSink, DaemonGatewayBridge, DaemonHost, EventProviderRegistry, GatewayAuth,
    GatewayEgress, GatewayEventOptions, GatewayIngress, GatewayKernel,
    infrastructure::{
        gateway_auth::GatewayKeyStore,
        ipc::{IpcDispatch, JsonlIpcServer},
    },
};
use axon_domain::{InteractionId, InteractionRecord, RuntimeHostId, SYSTEM_SOURCE_CHANNEL};
use axon_session::{SqliteRuntimeStore, WorkspaceResolver, WorkspaceStore, interaction_session_id};
use axon_session_runtime::AgentTurnExecutor;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use super::DaemonRunCommand;
use super::{DEFAULT_ENDPOINT, RUNTIME_DATA_DIR, now_ms};
use crate::run_commands::run_steer::ActivePrimaryTurnRegistry;

#[path = "daemon_host_runner_support.rs"]
mod support;
pub(super) use support::{
    CliProcessIdentity, DaemonEventPublisher, DaemonExitSignals, DaemonMaintenanceSignal,
    DaemonPidFileGuard, SystemClock, spawn_lease_fence_wake,
};

#[path = "daemon_host_runner_gateway.rs"]
mod gateway_adapters;
#[path = "daemon_host_runner_lease.rs"]
mod lease;

#[path = "daemon_host_runner_reconcile.rs"]
pub(crate) mod reconcile;
#[path = "daemon_host_runner_requeue.rs"]
pub(crate) mod requeue;
#[path = "daemon_host_runner_steer_input.rs"]
mod steer_input;
#[path = "daemon_host_runner_workers.rs"]
mod workers;
use steer_input::steer_message;

#[path = "daemon_host_runner_answer_ipc.rs"]
mod answer_ipc;

#[path = "daemon_host_runner_question_durable.rs"]
mod question_durable;

#[path = "daemon_host_runner_question_wiring.rs"]
mod question_wiring;

use answer_ipc::{DaemonIpcAnswerEntry, answer_question_ipc_response, ipc_error_response};
use question_wiring::QuestionWiring;

pub(super) const HOST_LEASE_DURATION_MS: u64 = 30_000;
pub(super) const HOST_RENEW_INTERVAL_MS: u64 = HOST_LEASE_DURATION_MS / 3;
pub(super) const ACTION_LEASE_DURATION_MS: u64 = 120_000;
pub(super) const SCHEDULE_LEASE_DURATION_MS: u64 = 30_000;
pub(super) const SUPERVISOR_BATCH_LIMIT: u32 = 32;
pub(super) const MAINTENANCE_TIMER_INTERVAL_MS: u64 = 1_000;
pub(super) const RELEASE_GC_INTERVAL_MS: u64 = 30_000;
/// 服务停机唤醒线程的轮询间隔。
pub(crate) const SERVICE_STOP_WAKEUP_POLL_MS: u64 = 50;
/// fence 之后进程的非零退出说明：进 stderr，最终落到服务日志与计划任务历史。
const DAEMON_FENCED_EXIT_REASON: &str = "Daemon Host 已失去租约（lease fencing）：后台 Worker 全部停止，进程以非零码退出，等待服务管理器重启";

#[derive(Clone)]
struct DaemonPrimaryTurnSteerSink {
    active_primary_turns: crate::run_commands::run_steer::ActivePrimaryTurnRegistry,
}

impl ActiveTurnSteerSink for DaemonPrimaryTurnSteerSink {
    fn try_steer(&self, interaction: &InteractionRecord) -> Result<bool, String> {
        let session_id = interaction_session_id(interaction);
        self.active_primary_turns
            .try_send_steer(
                &ActivePrimaryTurnRegistry::affinity_key(&session_id),
                interaction.interaction_id.clone(),
                steer_message(interaction),
            )
            .map(|result| result.is_some())
    }

    fn append_turn_input(
        &self,
        interaction: &InteractionRecord,
    ) -> Result<Option<InteractionId>, String> {
        if interaction.source.channel() == SYSTEM_SOURCE_CHANNEL {
            return Ok(None);
        }
        let session_id = interaction_session_id(interaction);
        self.active_primary_turns.try_send_message(
            &ActivePrimaryTurnRegistry::affinity_key(&session_id),
            steer_message(interaction),
        )
    }
}

pub(super) fn run_daemon_host(command: &DaemonRunCommand) -> crate::CliRunResult {
    // 停止请求标志必须由生产路径提供：守护进程可能以更高完整性级别运行，外部无法结束它，只能请求它自行退出。
    run_daemon_host_with_mode(command, Some(Arc::new(AtomicBool::new(false))))
}

pub(super) fn run_daemon_host_with_mode(
    command: &DaemonRunCommand,
    stop_requested: Option<Arc<AtomicBool>>,
) -> crate::CliRunResult {
    match try_run_daemon_host(command, stop_requested) {
        Ok(()) => support::daemon_result(0, String::new()),
        Err(error) => support::daemon_result(1, error),
    }
}

fn try_run_daemon_host(
    command: &DaemonRunCommand,
    stop_requested: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    // Daemon endpoint 必须在声明运行态 root override 前解析；否则非默认 root 会被误判为默认根。
    let endpoint = resolved_daemon_endpoint(command);
    // Daemon 的运行态根目录由 `--root` 决定，必须先于任何运行态路径解析完成声明。
    axon_config::set_runtime_root_override(&command.root)
        .map_err(|error| format!("声明 Daemon 运行态根目录失败: {error:?}"))?;
    let _ = crate::init_logger_for_config_path(&command.config_path);
    std::env::set_current_dir(&command.root)
        .map_err(|error| format!("设置 Daemon 工作目录失败: {error}"))?;
    // Daemon 是独立进程，必须自行加载配置相邻 `.env`，否则 Provider 凭据不可用。
    crate::run_commands::load_run_env_file(&crate::setup_commands::env_path_for_config(
        &command.config_path,
    ))
    .map_err(|error| format!("加载 Daemon 凭据失败: {error}"))?;
    let loaded_config = ConfigLoader::load_from_path(&command.config_path)
        .map_err(|error| format!("加载 Daemon 配置失败: {error:?}"))?;
    crate::run_commands::cleanup_stale_run_controls(&command.config_path)
        .map_err(|error| format!("清理 stale run 控制文件失败: {error}"))?;
    let gateway_config = loaded_config.config.remote.gateway.clone();
    // 网关扩展路由、多 Key 存储与语音提示词文件同源：三处都取 Axon 运行时根，
    // 在这里解析一次、各处复用，避免同一份路径被解析出两个结论。
    let axon_root = axon_config::runtime_axon_root_path(&command.config_path)
        .map_err(|error| format!("解析 Axon 运行时根目录失败: {error:?}"))?;
    let (voice_runtime_handle, on_voice_changed) =
        crate::voice_runtime_config::build_voice_runtime_handle_with_reload(
            &loaded_config.config.voice,
            command.config_path.clone(),
            axon_root.clone(),
        );
    // 多 Key 存储与鉴权层、管理面适配器共享同一个句柄：签发与吊销因此对下一次鉴权立即生效。
    let key_store = open_gateway_key_store(&axon_root);
    // 两档凭据各自独立启用：没配全局 token 时仍要凭 Key 通道启动鉴权，否则普通 Key 一律 401。
    let gateway_auth = GatewayAuth::from_sources(
        axon_config::provider_credential(axon_config::DEFAULT_GATEWAY_API_TOKEN_ENV)
            .or_else(|| std::env::var(axon_config::DEFAULT_GATEWAY_API_TOKEN_ENV).ok())
            .as_deref(),
        key_store.clone(),
    )
    .map(Arc::new);
    ensure_system_crons(command)?;
    let runtime_root = daemon_runtime_root(command);
    // 上一轮停止可能留下请求文件；必须先清掉，否则新进程会被立刻要求退出。
    crate::daemon_commands::daemon_stop_request::clear(&runtime_root);
    let store = support::open_runtime_store(&runtime_root);
    // Gateway 与 CLI、cron 一样是 Interaction 提交方，但它没有调用方 cwd，事件只能落在
    // Daemon 自己的工作目录上；提交方必须先注册 Workspace，否则主 turn 打开运行时会被拒。
    register_daemon_workspace(&store);
    // 显式 MCP 刷新请求要在 IPC 侧清除健康负缓存并重建快照，因此缓存句柄由运行函数
    // 持有，再分别交给 Worker 与 IPC handler。
    // 与后台任务（标题生成、Goal/cron 子代理）共用同一份缓存：各自持有一份会让预热只惠及主 turn。
    let startup_snapshots = crate::run_commands::shared_startup_snapshot_cache().clone();
    startup_snapshots.spawn_prewarm(command.config_path.clone(), command.root.clone());
    // 进程资源遥测：常驻守护进程最容易出现内存单调增长，这里按固定间隔采样自身
    // 内存与 CPU，越过高水位时以 WARN 等级输出量化遥测，样本同时按日落盘。
    crate::runtime_resource_metrics::spawn_reporter(axon_root.clone());
    // 活跃主 turn 注册表由运行函数创建：问答答案注入、网关中断与后台 Worker 必须共用同一份。
    let active_primary_turns = crate::run_commands::run_steer::ActivePrimaryTurnRegistry::default();
    active_primary_turns.install_requeue_hook(requeue::store_requeue_hook(store.clone()));
    // 主 turn 唤醒信号必须先于问答装配创建：迟到作答落库后由答案注入器直接唤醒一次领取。
    let primary_turn_signal = Arc::new(DaemonMaintenanceSignal::default());
    // 问答宿主单例与答案服务在此装配；两者共用同一个宿主实例，见 QuestionWiring。
    // 守护进程当前没有外接渠道卡片通道，事件只经运行态 sink 进入逐字稿。
    let questions = QuestionWiring::assemble(
        store.clone(),
        active_primary_turns.clone(),
        None,
        primary_turn_wake_hook(Arc::clone(&primary_turn_signal)),
    );
    // durable 落点要用同一份运行态存储：问答 sink 建在宿主之前，安装在其后。
    let (question_store, resume_store, voice_question_store) =
        (store.clone(), store.clone(), Arc::new(store.clone()));
    // 关停标志先于宿主构建：后台 Worker 启动后立即依赖它判断是否需要收口。
    let workers_running = Arc::new(AtomicBool::new(true));
    // fence 判据与关停判据必须分开：停机是零退出码的正常收尾，fence 必须非零退出，
    // 否则服务管理器不会重启一个「活着但不干活」的进程。
    let host_fenced = Arc::new(AtomicBool::new(false));
    let mut host = build_daemon_host(
        command,
        store,
        startup_snapshots.clone(),
        active_primary_turns.clone(),
        questions.primary_turn_port(),
        Arc::clone(&primary_turn_signal),
        loaded_config.config.agent.primary_turn_max_concurrency,
    )?;
    // pid 锁先拿并抢在 host.start() 之前重排：start 内部的中断收敛会把这些执行标成终态。
    let _pid_file = DaemonPidFileGuard::acquire(&runtime_root)?;
    requeue::requeue_running_after_restart(&resume_store, axon_time::unix_now_ms());
    reconcile::reconcile_stale_open_turns(&runtime_root, axon_time::unix_now_ms());
    host.start().map_err(|error| error.to_string())?;
    // 指标写入通道复用宿主代际：注册必须放在 host 启动之后，未启动时拿不到 host 记录。
    // 注册后每轮指标只追加一次事件，不再与其他 Host 争抢单活跃租约。
    if let Ok(record) = host.host_record() {
        crate::run_commands::register_process_host(record);
    }
    // 宿主起来之后才有 host 记录与订阅桥；迟到作答的问答帧靠它落进会话事件流。
    questions.install_durable_question_events(&host, question_store);
    let server = bind_daemon_server(&endpoint, command)?;
    let cron_adapter = load_cron_adapter(command)?;
    let maintenance_signal = Arc::new(DaemonMaintenanceSignal::default());
    // provider 内容资产与事件正文归档根都从运行态根目录派生；仓库内不落任何 provider 脚本。
    let event_providers = Arc::new(EventProviderRegistry::new(
        command.root.join(axon_config::AXON_EVENT_PROVIDERS_DIR),
    ));
    let gateway_bridge = Arc::new(DaemonGatewayBridge::new_with_events(
        host.gateway_dependencies(),
        // HTTP/WS 的 Gateway Adapter 跑在独立线程上，事件入账后必须显式唤醒主 turn；
        // 否则外部事件只能等 1s 定时兜底才发现。
        GatewayEventOptions::new(Arc::clone(&event_providers), runtime_root.clone())
            .with_waker(primary_turn_waker(Arc::clone(&primary_turn_signal))),
    ));
    let gateway_ingress: Arc<dyn GatewayIngress> = gateway_bridge.clone();
    let gateway_egress: Arc<dyn GatewayEgress> = gateway_bridge.clone();
    let gateway_kernel = Arc::new(GatewayKernel::with_default_connection_limit_and_auth(
        gateway_ingress,
        gateway_egress,
        gateway_auth,
    ));
    let observability_http_handler = Arc::new(
        crate::usage_statistics::http_adapter::ObservabilityHttpAdapter::new(
            command.config_path.clone(),
        ),
    );
    // 网关只接受一个扩展处理器，各路由族在此按顺序组合：
    // 网关只接受一个扩展处理器：各路由族的排布集中在 route_handler_registry，
    // 组合根本身只负责把工作台适配器接好并转交。
    let workbench =
        crate::workbench_http_adapter::WorkbenchHttpAdapter::from_root(axon_root.clone())
            // 中断入口要触达正在运行的主 turn，因此共享同一份注册表。
            .with_active_primary_turns(active_primary_turns.clone())
            // 作答入口复用同一份宿主单例，答案才能投给等待中的提问工具。
            .with_answer_service(questions.service.clone());
    let voice_wiring = crate::daemon_host_runner_voice::assemble_daemon_voice_wiring(
        command.config_path.clone(),
        loaded_config.config.clone(),
        voice_runtime_handle.clone(),
        on_voice_changed,
        active_primary_turns.clone(),
        voice_question_store,
        questions.service.clone(),
    );
    let mobile_push = gateway_adapters::create_mobile_push_wiring(
        &axon_root,
        &loaded_config.config.remote.push,
        &host.stream_bridge(),
        key_store.clone(),
    );
    let mobile_push_dispatcher = mobile_push
        .as_ref()
        .map(|item| Arc::clone(item.dispatcher()));
    let tunnel_resources = gateway_adapters::prepare_tunnel_resources(
        &axon_root,
        &command.config_path,
        &gateway_config.http_bind,
        &loaded_config.config.remote.tunnel,
        voice_wiring.on_voice_changed,
        mobile_push_dispatcher.clone(),
        host.primary_turn_max_concurrency_handle(),
    );
    let route_handler =
        crate::route_handler_registry::compose(crate::route_handler_registry::AdapterDeps {
            runtime_root: &axon_root,
            config_path: &command.config_path,
            command_root: &command.root,
            observability: observability_http_handler,
            startup_snapshots: startup_snapshots.clone(),
            workbench,
            key_store,
            pairing_store: tunnel_resources.pairing_store.clone(),
            tunnel_status: tunnel_resources.tunnel_status,
            mobile_push,
            http_bind: &gateway_config.http_bind,
            on_voice_changed: tunnel_resources.on_config_saved,
        });
    let notification_backend = gateway_adapters::create_notification_backend(
        &host,
        primary_turn_waker(Arc::clone(&primary_turn_signal)),
    )?;
    gateway_adapters::register_and_start_gateways(
        &gateway_kernel,
        gateway_adapters::GatewayAdapterWiring {
            gateway_config,
            tunnel_adapter: tunnel_resources.tunnel_adapter,
            event_providers,
            route_handler,
            pairing_store: tunnel_resources.pairing_store,
            notification_backend: Some(notification_backend),
            mobile_push_dispatcher,
            voice_runtime_handle,
            voice_front_brain: voice_wiring.front_brain,
            voice_session_control: voice_wiring.session_control,
        },
    )?;
    if let Some(stop_requested) = stop_requested.clone() {
        // 停止请求通道：调用方只写文件，守护进程自行 drain 退出，不要求同级权限。
        crate::daemon_commands::daemon_stop_request::watch(
            runtime_root.clone(),
            Arc::clone(&stop_requested),
            Duration::from_millis(SERVICE_STOP_WAKEUP_POLL_MS),
            // 停机预算：观察循环置位后再起一次性看门线程，到点强制退出。
            Some(Duration::from_millis(
                crate::daemon_commands::daemon_stop_request::DAEMON_DRAIN_BUDGET_MS,
            )),
        );
        crate::daemon_host_runner_voice::start_gateway_shutdown_watcher(
            &endpoint,
            host.clone(),
            Arc::clone(&gateway_kernel),
            stop_requested,
        );
    }
    workers::start_background_workers(
        &host,
        cron_adapter,
        command.config_path.clone(),
        Arc::clone(&workers_running),
        Arc::clone(&host_fenced),
        Arc::clone(&maintenance_signal),
        Arc::clone(&primary_turn_signal),
        active_primary_turns,
    );
    // 接受循环阻塞在 accept 上，只有新连接才会让它复查停止判据；fence 之后必须
    // 主动敲一次 IPC，否则进程会一直停在 accept 上等不到退出。
    spawn_lease_fence_wake(&endpoint, Arc::clone(&host_fenced));
    let result = serve_daemon_ipc(
        server,
        host,
        Arc::clone(&gateway_kernel),
        Arc::clone(&maintenance_signal),
        DaemonIpcAnswerEntry {
            service: questions.service.clone(),
            primary_turn_signal: Arc::clone(&primary_turn_signal),
        },
        McpRefreshContext {
            config_path: command.config_path.clone(),
            snapshots: startup_snapshots,
        },
        DaemonExitSignals {
            stop_requested,
            host_fenced,
        },
    );
    // 守护进程收口：唤醒仍在等待用户作答的提问工具，避免它们空等到预算耗尽。
    questions.shutdown.cancel();
    workers_running.store(false, Ordering::Release);
    maintenance_signal.notify();
    primary_turn_signal.notify();
    let _ = gateway_kernel.begin_drain();
    let _ = gateway_kernel.stop();
    result
}

/// 注册 Daemon 自身工作目录对应的 Workspace。
///
/// 外部事件没有调用方 cwd，默认落在 Daemon 的 `--root` 工作目录上；该 Workspace 必须先注册，
/// 主 turn 才能为事件打开运行时。注册失败只留告警，不阻塞 Daemon 启动。
fn register_daemon_workspace(store: &SqliteRuntimeStore) {
    let Ok(cwd) = std::env::current_dir() else {
        axon_logger::warning("Daemon 工作目录不可访问，外部事件会因 Workspace 未注册被拒绝");
        return;
    };
    match WorkspaceResolver.resolve(&cwd, now_ms()) {
        Ok(workspace) => {
            if let Err(error) = store.register_workspace(&workspace) {
                axon_logger::warning(&format!("注册 Daemon Workspace 失败: {error}"));
            }
        }
        Err(error) => axon_logger::warning(&format!("解析 Daemon Workspace 失败: {error}")),
    }
}

/// 外部事件 durable 入账后唤醒 primary turn；唤醒只是提示，事实源仍是 durable inbox。
fn primary_turn_waker(signal: Arc<DaemonMaintenanceSignal>) -> Arc<dyn Fn() + Send + Sync> {
    let hook = primary_turn_wake_hook(signal);
    Arc::new(move || {
        let _ = hook();
    })
}

/// 主 turn 领取唤醒端口：与网关外部事件共用同一个信号。
///
/// 置位唤醒标记不会失败，因此这里始终返回 `Ok`；`Err` 分支留给未装配唤醒端口的
/// 实现，调用方据此留痕而不是静默跳过。
fn primary_turn_wake_hook(
    signal: Arc<DaemonMaintenanceSignal>,
) -> crate::user_question::turn_steerer::PrimaryTurnWakeHook {
    Arc::new(move || {
        signal.notify();
        Ok(())
    })
}

fn daemon_runtime_root(command: &DaemonRunCommand) -> PathBuf {
    if command
        .root
        .file_name()
        .is_some_and(|name| name == RUNTIME_DATA_DIR)
    {
        command.root.clone()
    } else {
        command.root.join(RUNTIME_DATA_DIR)
    }
}

/// 打开 Gateway 多 Key 存储；失败时按「无 Key 支持」继续启动。
///
/// 构造失败时的取舍（两边的代价必须一起看）：
///
/// - 让 daemon 起不来：一次磁盘或权限问题就把整个后端带走，连业务路由都不可用，
///   而这些问题往往与 Key 无关。
/// - 静默降级到「无 Key 支持」：只有多 Key 这一层停用，业务路由照常服务。
///
/// 因此这里选**局部降级**，但绝不静默：WARNING 一行写清原因与后果，运维能立刻看到
/// 「多 Key 不可用、管理面同时不可用」。已签发的 Key 在本次启动里一律校验不通过，
/// 只有全局管理员 token 通道继续生效。
///
/// # Arguments
///
/// * `root` - Axon 运行时根；固定落在其下的默认相对路径 `data/gateway/auth-keys.json`。
fn open_gateway_key_store(root: &Path) -> Option<Arc<GatewayKeyStore>> {
    match GatewayKeyStore::open(root) {
        Ok(store) => Some(store),
        Err(error) => {
            axon_logger::warning(&format!(
                "Gateway 多 Key 存储不可用，本次启动按「无 Key 支持」继续：已签发的 Key 一律校验不通过，\
                 只有旧 token 通道生效，管理面 /api/v1/keys 同时不可用（{error}）"
            ));
            None
        }
    }
}

// 系统 Cron（usage 汇总、会话清理）由守护进程自身调度执行；旧记忆巩固任务在此标记移除。
fn ensure_system_crons(command: &DaemonRunCommand) -> Result<(), String> {
    let cron_root = crate::runtime_paths::runtime_axon_root_path(&command.config_path)
        .map_err(|error| format!("解析 Cron 运行态根目录失败: {error}"))?;
    crate::cron_commands::remove_legacy_memory_consolidation_cron(&cron_root)
        .map_err(|error| format!("清理旧版记忆巩固 Cron 失败: {error}"))?;
    crate::cron_commands::ensure_usage_rollup_cron(&cron_root)
        .map_err(|error| format!("初始化 Daemon usage Cron 失败: {error}"))?;
    crate::cron_commands::ensure_session_cleanup_cron(&cron_root)
        .map(|_| ())
        .map_err(|error| format!("初始化 Daemon session cleanup Cron 失败: {error}"))
}

pub(crate) type CliDaemonHost = DaemonHost<
    SqliteRuntimeStore,
    AgentTurnExecutor<crate::run_commands::CliProviderTurnRunner>,
    DaemonEventPublisher,
    SystemClock,
    CliProcessIdentity,
>;

fn build_daemon_host(
    command: &DaemonRunCommand,
    store: SqliteRuntimeStore,
    startup_snapshots: crate::run_commands::StartupSnapshotCache,
    active_primary_turns: crate::run_commands::run_steer::ActivePrimaryTurnRegistry,
    user_question_port: Option<Arc<dyn axon_agent_runtime::UserQuestionPort>>,
    primary_turn_signal: Arc<DaemonMaintenanceSignal>,
    primary_turn_max_concurrency: usize,
) -> Result<CliDaemonHost, String> {
    store
        .reap_dead_hosts(now_ms())
        .map_err(|error| format!("回收已退出 Daemon Host lease 失败: {error}"))?;
    let shell_job_wake = Some(Arc::new(
        crate::run_commands::run_shell_job_wake::ShellJobWakeBridge::new(
            store.clone(),
            active_primary_turns.clone(),
            ACTION_LEASE_DURATION_MS,
            primary_turn_wake_hook(primary_turn_signal),
        ),
    ));
    let runner = crate::run_commands::CliProviderTurnRunner {
        config_path: command.config_path.clone(),
        active_primary_turns: active_primary_turns.clone(),
        startup_snapshots,
        // 只有守护进程主 turn 装配用户提问端口；子代理与后台执行保持 None。
        user_question_port,
        shell_job_wake,
    };
    let host_id =
        RuntimeHostId::new(format!("axon-daemon-{}", std::process::id())).expect("稳定 Host ID");
    let host = DaemonHost::new(
        store.clone(),
        AgentTurnExecutor::new(runner),
        DaemonEventPublisher,
        SystemClock,
        CliProcessIdentity,
        host_id,
        HOST_LEASE_DURATION_MS,
        ACTION_LEASE_DURATION_MS,
    )
    .with_primary_turn_max_concurrency(primary_turn_max_concurrency)
    .with_active_turn_steer_sink(DaemonPrimaryTurnSteerSink {
        active_primary_turns: active_primary_turns.clone(),
    })
    /*
     * 租约丢失即收口：主 turn 的租约一旦被证明不在自己手上，就按与 ESC 同一条取消
     * 令牌让本轮在检查点收口。不接线时这一轮会跑到收尾，然后因为写入被围栏拒绝而
     * 整段输出落不了地，用户那边只看到一条永远收不了口的轮次。
     */
    .with_lease_lost(lease::lease_lost_hook(active_primary_turns.clone()));
    Ok(host)
}

fn bind_daemon_server(
    endpoint: &str,
    _command: &DaemonRunCommand,
) -> Result<JsonlIpcServer, String> {
    #[cfg(windows)]
    {
        let sid = super::daemon_service_manager::current_windows_user_sid()?;
        JsonlIpcServer::bind_with_user_sid(endpoint, Some(&sid)).map_err(|error| error.to_string())
    }
    #[cfg(not(windows))]
    JsonlIpcServer::bind(endpoint).map_err(|error| error.to_string())
}

fn resolved_daemon_endpoint(command: &DaemonRunCommand) -> String {
    if command.endpoint == DEFAULT_ENDPOINT {
        daemon_endpoint_for_root(&command.root)
    } else {
        command.endpoint.clone()
    }
}

fn load_cron_adapter(
    command: &DaemonRunCommand,
) -> Result<crate::cron_commands::CronDaemonAdapter, String> {
    crate::cron_commands::load_cron_adapter(Some(&command.config_path))
        .map_err(|error| format!("加载 Daemon Cron 上下文失败: {error}"))
}

/// MCP 实时刷新所需的宿主资源。
struct McpRefreshContext {
    config_path: PathBuf,
    snapshots: crate::run_commands::StartupSnapshotCache,
}

fn serve_daemon_ipc(
    server: JsonlIpcServer,
    host: CliDaemonHost,
    gateway_kernel: Arc<GatewayKernel>,
    maintenance_signal: Arc<DaemonMaintenanceSignal>,
    answer_entry: DaemonIpcAnswerEntry,
    mcp_refresh: McpRefreshContext,
    exit_signals: DaemonExitSignals,
) -> Result<(), String> {
    let mut handler_host = host.clone();
    let handler_gateway = Arc::clone(&gateway_kernel);
    let DaemonIpcAnswerEntry {
        service: answer_service,
        primary_turn_signal,
    } = answer_entry;
    let handler = move |request: axon_protocol::DaemonRequest| {
        if let axon_protocol::DaemonCommand::RefreshMcpCapabilities { cwd } = &request.command {
            if request.protocol_version != axon_protocol::DAEMON_PROTOCOL_VERSION {
                return IpcDispatch::complete(vec![ipc_error_response(
                    &request.request_id,
                    "Daemon IPC 协议版本不匹配",
                )]);
            }
            return IpcDispatch::complete(handle_mcp_refresh_request(
                &mcp_refresh,
                &request.request_id,
                cwd,
            ));
        }
        // 作答必须走统一答案入口：校验、CAS 结算、投递与落库后唤醒都收敛在 UserQuestionAnswerService，不允许「只结算、不投递」的第二条路径。
        if let axon_protocol::DaemonCommand::AnswerQuestion {
            session_id,
            call_id,
            answers,
            channel,
        } = &request.command
        {
            if request.protocol_version != axon_protocol::DAEMON_PROTOCOL_VERSION {
                return IpcDispatch::complete(vec![ipc_error_response(
                    &request.request_id,
                    "Daemon IPC 协议版本不匹配",
                )]);
            }
            return IpcDispatch::complete(vec![answer_question_ipc_response(
                &answer_service,
                &request.request_id,
                session_id,
                call_id,
                answers.clone(),
                channel,
            )]);
        }
        let drain_requested =
            matches!(&request.command, axon_protocol::DaemonCommand::Drain { .. });
        if drain_requested {
            let _ = handler_host.request_drain();
            let _ = handler_gateway.begin_drain();
        }
        let wake_primary_turn = matches!(
            &request.command,
            axon_protocol::DaemonCommand::SubmitInteraction(_)
        );
        let wake_maintenance = matches!(
            &request.command,
            axon_protocol::DaemonCommand::UpsertSchedule { .. }
                | axon_protocol::DaemonCommand::Drain { .. }
                | axon_protocol::DaemonCommand::GoalTool(_)
        );
        let responses = handler_host.handle_ipc_request(request);
        if wake_primary_turn {
            primary_turn_signal.notify();
        }
        if wake_maintenance {
            maintenance_signal.notify();
        }
        responses
    };
    // 健康快照旁路：探活不再排队等主处理链上的长请求（线程与旁路实现见模块文档）。
    let mut snapshot_host = host.clone();
    let fast_path = crate::daemon_health_snapshot::spawn(
        move |request| snapshot_host.handle_ipc_request(request),
        // 停机判据与接受循环同源：停机请求与 fence 都要让快照线程收手。
        {
            let snapshot_exit = exit_signals.clone();
            move || snapshot_exit.should_stop()
        },
    )
    .map_err(|error| error.to_string())?;
    let server = server.with_fast_path(fast_path);
    let served = {
        // 停止判据同时覆盖「外部停机请求」与「租约被 fence」：两者都要让接受循环收手，
        // 差别只在收手之后的退出码。
        let exit_probe = exit_signals.clone();
        server.serve_forever_streaming_until(handler, move || exit_probe.should_stop())
    };
    let _ = host.request_drain();
    let _ = gateway_kernel.begin_drain();
    served.map_err(|error| error.to_string())?;
    // fence 是代际失效：后台 Worker 已全部停下，必须非零退出把重启交给服务管理器。
    if exit_signals.fenced() {
        return Err(DAEMON_FENCED_EXIT_REASON.to_owned());
    }
    Ok(())
}

/// 处理显式 MCP 刷新请求：清除健康负缓存，作废并在后台重建该 Workspace 的启动快照。
/// 探测（握手 + `tools/list`）在后台线程执行，IPC 不等待：下一次 turn 的 `acquire` 直接复用结果。
fn handle_mcp_refresh_request(
    context: &McpRefreshContext,
    request_id: &str,
    cwd: &str,
) -> Vec<axon_protocol::DaemonResponse> {
    let workspace = cwd.trim();
    if workspace.is_empty() {
        return vec![ipc_error_response(request_id, "cwd 不能为空")];
    }
    let cleared = axon_config::runtime_axon_root_path(&context.config_path)
        .map(|root| axon_mcp_runtime::clear_runtime_mcp_health_cache(&root))
        .unwrap_or(0);
    context
        .snapshots
        .refresh_in_background(context.config_path.clone(), PathBuf::from(workspace));
    // 显式刷新必须立刻生效：同时释放本配置下所有窗口的前缀冻结。
    crate::run_commands::shared_startup_snapshot_freeze().release_config(&context.config_path);
    vec![axon_protocol::DaemonResponse::success(
        request_id,
        serde_json::json!({
            "refreshed": true,
            "cwd": workspace,
            "mcpHealthCacheCleared": cleared,
        }),
    )]
}

#[cfg(test)]
#[path = "daemon_host_runner_tests.rs"]
mod tests;
