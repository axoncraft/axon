//! 守护进程网关适配器装配：单端口收敛（同口 HTTP+WS）、mDNS 自动发现与零配置内网穿透。

use std::path::Path;
use std::sync::{Arc, atomic::AtomicUsize};

use axon_config::{RemoteGatewayConfig, RemotePushConfig, RemoteTunnelConfig};
use axon_daemon::{
    EventProviderRegistry, EventStreamBridge, GatewayHttpRouteHandler, GatewayKernel,
    GatewayNotificationService, HttpGatewayAdapter, MdnsGatewayAdapter, MobilePushDispatcher,
    MobilePushDispatcherConfig, MobilePushInbox, MobilePushStore, PushPrivacyMode,
    SessionEventObserver, VoiceFrontBrain, VoiceRuntimeHandle, VoiceSessionControl,
    infrastructure::gateway_auth::{GatewayKeyStore, GatewayPairingStore},
    infrastructure::gateway_http::GatewayNotificationBackend,
};
use axon_tunnel_host::{
    TunnelConnectionState, TunnelHostAdapter, TunnelHostConfig, TunnelHostStatusHandle,
    TunnelHostStatusSnapshot, load_tunnel_identity_if_present, parse_relay_urls,
};

use super::support::GatewayAccessLog;

/// 打开共享的一次性扫码配对存储；不可用时记告警并局部降级。
pub(super) fn open_gateway_pairing_store(root: &Path) -> Option<Arc<GatewayPairingStore>> {
    match GatewayPairingStore::open(root) {
        Ok(store) => Some(store),
        Err(error) => {
            axon_logger::warning(&format!(
                "Gateway 配对存储不可用，扫码配对路由已局部降级不可用（{error}）"
            ));
            None
        }
    }
}

/// 构造与 `/api/v1/tunnel/status` 共享的初始穿透运行态句柄。
pub(super) fn create_tunnel_status_handle(
    axon_root: &Path,
    tunnel_config: &RemoteTunnelConfig,
) -> TunnelHostStatusHandle {
    let relay_urls = parse_relay_urls(&tunnel_config.relay_urls);
    let mut initial = TunnelHostStatusSnapshot {
        enabled: tunnel_config.enabled,
        state: if tunnel_config.enabled && !relay_urls.is_empty() {
            TunnelConnectionState::Connecting
        } else {
            TunnelConnectionState::Disabled
        },
        relay_urls,
        p2p_enabled: true,
        ..TunnelHostStatusSnapshot::default()
    };
    if let Ok(Some(identity)) = load_tunnel_identity_if_present(axon_root) {
        initial.node_id = Some(identity.node_id());
        initial.public_key = Some(identity.public_key_b64());
        initial.fingerprint = Some(identity.fingerprint());
        initial.short_fingerprint = Some(identity.short_fingerprint());
    }
    TunnelHostStatusHandle::new(initial)
}

/// 构造唯一共享的零配置内网穿透适配器（供配置热重载与网关内核启停共用）。
pub(super) fn create_tunnel_adapter(
    axon_root: &Path,
    http_bind: &str,
    tunnel_config: &RemoteTunnelConfig,
    tunnel_status: TunnelHostStatusHandle,
) -> Arc<TunnelHostAdapter> {
    let relay_urls = if tunnel_config.enabled {
        parse_relay_urls(&tunnel_config.relay_urls)
    } else {
        Vec::new()
    };
    Arc::new(TunnelHostAdapter::with_status(
        TunnelHostConfig {
            axon_root: axon_root.to_path_buf(),
            http_bind: http_bind.to_owned(),
            relay_urls,
            p2p_enabled: true,
            udp_reflect_addr: None,
        },
        tunnel_status,
    ))
}

/// 穿透侧装配结果：配对存储、穿透句柄与「保存后热刷新」回调共享同一次装配。
pub(super) struct PreparedTunnelResources {
    pub pairing_store: Option<Arc<GatewayPairingStore>>,
    pub tunnel_status: TunnelHostStatusHandle,
    pub tunnel_adapter: Arc<TunnelHostAdapter>,
    pub on_config_saved: Arc<dyn Fn() + Send + Sync>,
}

/// 装配配对存储与内网穿透适配器，并组合配置热重载回调（同步热刷新移动端推送配置）。
pub(super) fn prepare_tunnel_resources(
    axon_root: &Path,
    config_path: &Path,
    http_bind: &str,
    tunnel_config: &RemoteTunnelConfig,
    on_voice_changed: Arc<dyn Fn() + Send + Sync>,
    mobile_push_dispatcher: Option<Arc<MobilePushDispatcher>>,
    primary_turn_max_concurrency: Arc<AtomicUsize>,
) -> PreparedTunnelResources {
    let pairing_store = open_gateway_pairing_store(axon_root);
    let tunnel_status = create_tunnel_status_handle(axon_root, tunnel_config);
    let tunnel_adapter =
        create_tunnel_adapter(axon_root, http_bind, tunnel_config, tunnel_status.clone());
    let on_config_saved = combine_config_reload_hook(
        axon_root,
        config_path,
        on_voice_changed,
        Arc::clone(&tunnel_adapter),
        mobile_push_dispatcher,
        primary_turn_max_concurrency,
    );
    PreparedTunnelResources {
        pairing_store,
        tunnel_status,
        tunnel_adapter,
        on_config_saved,
    }
}

/// 构造移动端推送分发器运行配置。
pub(super) fn build_mobile_push_dispatcher_config(
    axon_root: &Path,
    push_config: &RemotePushConfig,
) -> MobilePushDispatcherConfig {
    let relay_token = {
        let env_name = axon_config::DEFAULT_PUSH_RELAY_TOKEN_ENV;
        if axon_config::provider_credential(env_name).is_none() {
            let env_path = axon_root.join(".env");
            let _ = axon_config::load_provider_credentials_from_env_file(&env_path);
        }
        axon_config::provider_credential(env_name)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let default_privacy_mode =
        PushPrivacyMode::parse(&push_config.default_privacy_mode).unwrap_or_default();
    MobilePushDispatcherConfig {
        enabled: push_config.enabled,
        relay_url: push_config.relay_url.trim().to_owned(),
        relay_token,
        default_privacy_mode,
        allow_insecure_loopback: false,
    }
}

/// 组合「配置/密钥保存后热刷新」回调：同步刷新语音、内网穿透与移动端推送配置。
pub(super) fn combine_config_reload_hook(
    axon_root: &Path,
    config_path: &Path,
    on_voice_changed: Arc<dyn Fn() + Send + Sync>,
    tunnel_adapter: Arc<TunnelHostAdapter>,
    mobile_push_dispatcher: Option<Arc<MobilePushDispatcher>>,
    primary_turn_max_concurrency: Arc<AtomicUsize>,
) -> Arc<dyn Fn() + Send + Sync> {
    let axon_root = axon_root.to_path_buf();
    let config_path = config_path.to_path_buf();
    Arc::new(move || {
        on_voice_changed();
        match axon_config::ConfigLoader::load_from_path(&config_path) {
            Ok(loaded) => {
                primary_turn_max_concurrency.store(
                    loaded.config.agent.primary_turn_max_concurrency.max(1),
                    std::sync::atomic::Ordering::Release,
                );
                let tunnel = &loaded.config.remote.tunnel;
                let relays = parse_relay_urls(&tunnel.relay_urls);
                if let Err(error) = tunnel_adapter.reconfigure(tunnel.enabled, relays) {
                    axon_logger::warning(&format!("内网穿透配置热重载失败：{error}"));
                }
                if let Some(dispatcher) = mobile_push_dispatcher.as_ref() {
                    let next =
                        build_mobile_push_dispatcher_config(&axon_root, &loaded.config.remote.push);
                    dispatcher.reconfigure(next);
                }
            }
            Err(error) => {
                axon_logger::warning(&format!("重载配置文件失败，跳过配置热更新：{error:?}"));
            }
        }
    })
}

/// 打开共享移动端推送设备存储与通知信箱，初始化分发器，并挂载到 `EventStreamBridge`。
pub(super) fn create_mobile_push_wiring(
    axon_root: &Path,
    push_config: &RemotePushConfig,
    stream_bridge: &EventStreamBridge,
    key_store: Option<Arc<GatewayKeyStore>>,
) -> Option<Arc<crate::mobile_push_http_adapter::MobilePushHttpAdapter>> {
    let store = match MobilePushStore::open(axon_root) {
        Ok(store) => Arc::new(store),
        Err(error) => {
            axon_logger::warning(&format!(
                "移动端推送设备存储不可用，推送接口已局部降级不可用（{error}）"
            ));
            return None;
        }
    };
    let inbox = match MobilePushInbox::open(axon_root) {
        Ok(inbox) => Some(Arc::new(inbox)),
        Err(error) => {
            axon_logger::warning(&format!(
                "移动端通知信箱不可用，长连接信箱已局部降级不可用（{error}）"
            ));
            None
        }
    };
    let dispatcher = MobilePushDispatcher::new_with_store_and_inbox(
        Arc::clone(&store),
        build_mobile_push_dispatcher_config(axon_root, push_config),
        key_store,
        inbox,
    );
    stream_bridge.add_observer(Arc::clone(&dispatcher) as Arc<dyn SessionEventObserver>);
    Some(Arc::new(
        crate::mobile_push_http_adapter::MobilePushHttpAdapter::new(store, dispatcher),
    ))
}

/// 装配通知应用服务：复用宿主的存储、事件桥与当前代际。
///
/// 必须在 Host 启动之后调用：通知 `wire_event` 与会话事件共用同一道代际围栏，
/// 宿主尚未启动时拿不到可用的 Host 记录。
pub(super) fn create_notification_backend(
    host: &super::CliDaemonHost,
    wake_hook: Arc<dyn Fn() + Send + Sync>,
) -> Result<Arc<dyn GatewayNotificationBackend>, String> {
    Ok(Arc::new(GatewayNotificationService::new(
        host.store().clone(),
        super::DaemonEventPublisher,
        super::SystemClock,
        host.stream_bridge(),
        host.host_record().map_err(|error| error.to_string())?,
        Some(wake_hook),
    )))
}

pub(super) struct GatewayAdapterWiring {
    pub gateway_config: RemoteGatewayConfig,
    pub tunnel_adapter: Arc<TunnelHostAdapter>,
    pub event_providers: Arc<EventProviderRegistry>,
    pub route_handler: Arc<dyn GatewayHttpRouteHandler>,
    pub pairing_store: Option<Arc<GatewayPairingStore>>,
    pub notification_backend: Option<Arc<dyn GatewayNotificationBackend>>,
    pub mobile_push_dispatcher: Option<Arc<MobilePushDispatcher>>,
    pub voice_runtime_handle: VoiceRuntimeHandle,
    pub voice_front_brain: Arc<dyn VoiceFrontBrain>,
    pub voice_session_control: Arc<dyn VoiceSessionControl>,
}

pub(super) fn register_and_start_gateways(
    gateway_kernel: &GatewayKernel,
    wiring: GatewayAdapterWiring,
) -> Result<(), String> {
    let GatewayAdapterWiring {
        gateway_config,
        tunnel_adapter,
        event_providers,
        route_handler,
        pairing_store,
        notification_backend,
        mobile_push_dispatcher,
        voice_runtime_handle,
        voice_front_brain,
        voice_session_control,
    } = wiring;
    let mut http_adapter = HttpGatewayAdapter::new(
        gateway_config.http_bind.clone(),
        Arc::clone(&event_providers),
    )
    .with_route_handler(route_handler)
    .with_log_sink(Arc::new(GatewayAccessLog))
    .with_voice_runtime_handle(voice_runtime_handle)
    .with_voice_front_brain(voice_front_brain)
    .with_voice_session_control(voice_session_control);
    if let Some(dispatcher) = mobile_push_dispatcher {
        http_adapter = http_adapter.with_mobile_push_dispatcher(dispatcher);
    }
    if let Some(pairing_store) = pairing_store {
        http_adapter = http_adapter.with_pairing_store(pairing_store);
    }
    if let Some(notification_backend) = notification_backend {
        http_adapter = http_adapter.with_notification_backend(notification_backend);
    }
    gateway_kernel
        .register_adapter(Arc::new(http_adapter))
        .map_err(|error| format!("注册 HTTP Gateway Adapter 失败: {error}"))?;

    if let Err(error) = gateway_kernel.register_adapter(Arc::new(MdnsGatewayAdapter::new(
        &gateway_config.http_bind,
        None,
    ))) {
        axon_logger::warning(&format!("注册 mDNS Gateway Adapter 失败，已忽略: {error}"));
    }
    if let Err(error) = gateway_kernel.register_adapter(tunnel_adapter) {
        axon_logger::warning(&format!("注册 TunnelHostAdapter 失败，已忽略: {error}"));
    }
    gateway_kernel
        .start()
        .map_err(|error| format!("启动 Gateway Adapter 失败: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combine_config_reload_hook_hot_reloads_mobile_push_config() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            "[remote.push]\nenabled = false\ndefault_privacy_mode = \"redacted\"\n",
        )
        .unwrap();

        let store = Arc::new(MobilePushStore::open(dir.path()).unwrap());
        let dispatcher = MobilePushDispatcher::new(store, MobilePushDispatcherConfig::default());
        let status = create_tunnel_status_handle(dir.path(), &RemoteTunnelConfig::default());
        let tunnel_adapter = create_tunnel_adapter(
            dir.path(),
            "127.0.0.1:0",
            &RemoteTunnelConfig::default(),
            status,
        );
        let concurrency = Arc::new(AtomicUsize::new(4));
        let hook = combine_config_reload_hook(
            dir.path(),
            &cfg_path,
            Arc::new(|| {}),
            tunnel_adapter,
            Some(Arc::clone(&dispatcher)),
            Arc::clone(&concurrency),
        );
        assert!(!dispatcher.enabled());
        assert_eq!(dispatcher.default_privacy_mode(), PushPrivacyMode::Redacted);

        std::fs::write(
            &cfg_path,
            "[agent]\nprimary_turn_max_concurrency = 8\n[remote.push]\nenabled = true\ndefault_privacy_mode = \"summary\"\n",
        )
        .unwrap();
        hook();
        assert!(dispatcher.enabled());
        assert_eq!(dispatcher.default_privacy_mode(), PushPrivacyMode::Summary);
        assert_eq!(concurrency.load(std::sync::atomic::Ordering::Acquire), 8);
    }
}
