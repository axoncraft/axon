//! 零配置内网穿透全链路端到端测试。
//!
//! 真实启动 GatewayKernel + HttpGatewayAdapter + GatewayKeyStore + GatewayPairingStore +
//! axon-relay（含 UDP 反射器）+ TunnelHostAdapter + TunnelTransport，严禁任何伪造数据。

use std::sync::Arc;
use std::time::{Duration, Instant};

use axon_client_core::transport::{
    GatewayTransport as _, TransportError, TunnelClientConfig, TunnelLinkMode, TunnelTransport,
    TunnelWsFrame,
};
use axon_daemon::application::{ExternalEventEnvelope, SilentTurnSettlementOutcome};
use axon_daemon::infrastructure::gateway_auth::{
    GatewayAuth, GatewayIdentity, GatewayKeyStore, GatewayPairingStore,
};
use axon_daemon::infrastructure::gateway_kernel::{
    GatewayEgress, GatewayEventStream, GatewayIngress, GatewayKernelError,
    GatewaySessionTurnsRequest, GatewaySubscriptionRequest,
};
use axon_daemon::{
    EventProviderRegistry, GatewayAdapter, GatewayHttpResponse, GatewayHttpRouteHandler,
    GatewayKernel, HttpGatewayAdapter,
};
use axon_domain::{DaemonSessionId, InteractionId};
use axon_protocol::SubmitInteractionReceipt;
use axon_relay::{RelayConfig, RunningRelay, start_relay_server};
use axon_session::ContextSnapshot;
use axon_test_support::{TestTempDir, test_temp_dir};
use axon_tunnel_host::{TunnelConnectionState, TunnelHostAdapter, TunnelHostConfig};
use serde_json::{Value, json};

const SUPER_ADMIN_TOKEN: &str = "axon_e2e_super_admin_secret_001";

struct NoopIngress;

impl GatewayIngress for NoopIngress {
    fn submit_external_event(
        &self,
        _event: ExternalEventEnvelope,
    ) -> Result<SubmitInteractionReceipt, GatewayKernelError> {
        Err(GatewayKernelError::Ingress("测试未启用事件写入".to_owned()))
    }

    fn context_snapshot(
        &self,
        _session_id: &DaemonSessionId,
    ) -> Result<Option<ContextSnapshot>, GatewayKernelError> {
        Ok(None)
    }

    fn settle_silent_turn(
        &self,
        _session_id: &DaemonSessionId,
        _interaction_id: &InteractionId,
    ) -> Result<SilentTurnSettlementOutcome, GatewayKernelError> {
        Ok(SilentTurnSettlementOutcome::NotInFlight)
    }
}

struct NoopEgress;

impl GatewayEgress for NoopEgress {
    fn subscribe(
        &self,
        _request: GatewaySubscriptionRequest,
    ) -> Result<Box<dyn GatewayEventStream>, GatewayKernelError> {
        Err(GatewayKernelError::Ingress(
            "测试通道暂不推送事件流".to_owned(),
        ))
    }

    fn subscribe_session_turns(
        &self,
        _request: GatewaySessionTurnsRequest,
    ) -> Result<Box<dyn GatewayEventStream>, GatewayKernelError> {
        Err(GatewayKernelError::Ingress(
            "测试通道暂不推送轮次头".to_owned(),
        ))
    }
}

struct E2eRouteHandler;

impl GatewayHttpRouteHandler for E2eRouteHandler {
    fn handle_request(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        body: &[u8],
    ) -> Option<GatewayHttpResponse> {
        self.handle_request_as(method, path, query, body, None, None)
    }

    fn handle_request_as(
        &self,
        method: &str,
        path: &str,
        _query: Option<&str>,
        _body: &[u8],
        identity: Option<&GatewayIdentity>,
        _peer: Option<&str>,
    ) -> Option<GatewayHttpResponse> {
        if method == "GET" && path == "/api/v1/meta" {
            let super_admin = identity.is_some_and(GatewayIdentity::is_super_admin);
            return Some(GatewayHttpResponse::json(
                200,
                &json!({
                    "protocolVersion": 1,
                    "superAdmin": super_admin,
                }),
            ));
        }
        if method == "GET" && path == "/api/v1/keys" {
            return Some(GatewayHttpResponse::json(200, &json!({ "keys": [] })));
        }
        if method == "POST" && path == "/api/v1/echo-large" {
            return Some(GatewayHttpResponse::json(
                200,
                &json!({
                    "receivedBytes": _body.len(),
                    "echo": String::from_utf8_lossy(_body),
                }),
            ));
        }
        None
    }
}

struct E2eHarness {
    _temp_dir: TestTempDir,
    key_store: Arc<GatewayKeyStore>,
    pairing_store: Arc<GatewayPairingStore>,
    http_adapter: HttpGatewayAdapter,
    tunnel_adapter: TunnelHostAdapter,
    kernel: GatewayKernel,
    relay: Option<RunningRelay>,
    relay_ws_url: String,
    udp_reflect_addr: String,
    host_public_key: String,
    host_fingerprint: String,
}

impl E2eHarness {
    async fn start(p2p_enabled: bool) -> Self {
        let temp_dir = test_temp_dir();
        let root = temp_dir.path().to_path_buf();
        let key_store = GatewayKeyStore::open(&root).expect("打开 Key 存储");
        let pairing_store = GatewayPairingStore::open(&root).expect("打开配对存储");
        let auth = Arc::new(
            GatewayAuth::from_token(SUPER_ADMIN_TOKEN)
                .expect("构造 GatewayAuth")
                .with_key_store(Arc::clone(&key_store)),
        );
        let kernel = GatewayKernel::new_with_auth(
            Arc::new(NoopIngress),
            Arc::new(NoopEgress),
            32,
            Some(auth),
        );
        kernel.start().expect("启动 GatewayKernel");
        let ctx = kernel.context().expect("获取 GatewayContext");

        let http_adapter = HttpGatewayAdapter::new(
            "127.0.0.1:0",
            Arc::new(EventProviderRegistry::new(root.clone())),
        )
        .with_pairing_store(Arc::clone(&pairing_store))
        .with_route_handler(Arc::new(E2eRouteHandler));
        http_adapter.start(ctx.clone()).expect("启动 HTTP 网关");
        let http_addr = http_adapter.local_addr().expect("获取 HTTP 绑定地址");

        let relay = start_relay_server(RelayConfig {
            bind_addr: "127.0.0.1:0".to_owned(),
            udp_reflect_bind: Some("127.0.0.1:0".to_owned()),
            ..RelayConfig::default()
        })
        .await
        .expect("启动 Relay 服务器");
        let relay_ws_url = format!("ws://{}/relay/v1/ws", relay.http_addr);
        let udp_reflect_addr = relay
            .udp_reflect_addr
            .expect("应绑定 UDP 反射器")
            .to_string();

        let tunnel_adapter = TunnelHostAdapter::new(TunnelHostConfig {
            axon_root: root,
            http_bind: http_addr.to_string(),
            relay_urls: vec![relay_ws_url.clone()],
            p2p_enabled,
            udp_reflect_addr: p2p_enabled.then(|| udp_reflect_addr.clone()),
        });
        tunnel_adapter.start(ctx).expect("启动 TunnelHostAdapter");

        let deadline = Instant::now() + Duration::from_secs(6);
        let (host_public_key, host_fingerprint) = loop {
            let snap = tunnel_adapter.status_handle().snapshot();
            if snap.state == TunnelConnectionState::Connected
                && let (Some(pk), Some(fp)) = (snap.public_key.as_ref(), snap.fingerprint.as_ref())
            {
                break (pk.clone(), fp.clone());
            }
            assert!(
                Instant::now() < deadline,
                "TunnelHostAdapter 在超时时间内未连上 Relay：{snap:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        };

        Self {
            _temp_dir: temp_dir,
            key_store,
            pairing_store,
            http_adapter,
            tunnel_adapter,
            kernel,
            relay: Some(relay),
            relay_ws_url,
            udp_reflect_addr,
            host_public_key,
            host_fingerprint,
        }
    }

    fn client_config(&self, p2p_enabled: bool) -> TunnelClientConfig {
        TunnelClientConfig {
            host_public_key: self.host_public_key.clone(),
            host_fingerprint: self.host_fingerprint.clone(),
            relay_urls: vec![self.relay_ws_url.clone()],
            p2p_enabled,
            udp_reflect_addr: p2p_enabled.then(|| self.udp_reflect_addr.clone()),
        }
    }

    async fn shutdown(mut self) {
        self.tunnel_adapter.stop();
        self.http_adapter.stop();
        drop(self.kernel);
        if let Some(relay) = self.relay.take() {
            relay.shutdown().await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_tunnel_pairing_key_rbac_and_revoke() {
    let env = E2eHarness::start(false).await;
    let pairing = env
        .pairing_store
        .create(Some(120), Some("E2E-Phone"))
        .expect("创建一次性配对会话");

    let client = TunnelTransport::new(env.client_config(false));
    let timeout = Duration::from_secs(6);

    // 1. 经 Noise_IK 加密隧道调用配对兑换接口拿到受限普通 Key。
    let redeem_body = json!({
        "pairToken": pairing.pair_token,
        "deviceName": "iPhone16",
    })
    .to_string()
    .into_bytes();
    let (status, text) = client
        .request_async(
            "POST",
            "/gateway/v1/pair/redeem",
            None,
            Some(redeem_body),
            timeout,
        )
        .await
        .expect("配对兑换请求应成功送达");
    assert_eq!(status, 200, "{text}");
    let parsed: Value = serde_json::from_str(&text).expect("应返回 JSON");
    let key_id = parsed["id"].as_str().expect("含 key id").to_owned();
    let ordinary_key = parsed["plaintext"].as_str().expect("含明文 Key").to_owned();

    // 2. 持普通 Key 经隧道调 /api/v1/meta 必须 200 且 superAdmin = false。
    let (status, meta_text) = client
        .request_async("GET", "/api/v1/meta", Some(&ordinary_key), None, timeout)
        .await
        .expect("调 /meta 成功");
    assert_eq!(status, 200, "{meta_text}");
    let meta_json: Value = serde_json::from_str(&meta_text).expect("解析 /meta");
    assert_eq!(meta_json["superAdmin"], Value::Bool(false));

    // 3. 持普通 Key 调管理面 /api/v1/keys 必须保持 403 拒绝（绝不因走了隧道而提权）。
    let (status, keys_text) = client
        .request_async("GET", "/api/v1/keys", Some(&ordinary_key), None, timeout)
        .await
        .expect("调 /keys 收到网关应答");
    assert_eq!(status, 403, "{keys_text}");

    // 4. 吊销后立即生效：再次经隧道请求 /api/v1/meta 必须回 401。
    env.key_store.revoke(&key_id).expect("吊销普通 Key");
    let (status, after_revoke) = client
        .request_async("GET", "/api/v1/meta", Some(&ordinary_key), None, timeout)
        .await
        .expect("吊销后请求仍应返回 HTTP 401");
    assert_eq!(status, 401, "{after_revoke}");

    drop(client);
    env.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_tunnel_websocket_ping_pong_and_subscribe() {
    let env = E2eHarness::start(false).await;
    let issued = env.key_store.create("WS-Phone").expect("签发普通 Key");
    let client = TunnelTransport::new(env.client_config(false));
    let timeout = Duration::from_secs(6);

    let mut ws = client
        .open_websocket("/gateway/v1/ws", Some(&issued.plaintext), timeout)
        .await
        .expect("经隧道建立 /gateway/v1/ws 应成功");

    ws.send_text(json!({ "type": "ping" }).to_string())
        .await
        .expect("发送 ping 帧");
    let pong = tokio::time::timeout(Duration::from_secs(3), ws.recv())
        .await
        .expect("等待 pong 超时")
        .expect("收到 pong 帧");
    match pong {
        TunnelWsFrame::Text(text) => assert!(text.contains("pong"), "收到非 pong 帧：{text}"),
        other => panic!("期待 Text(pong)，实际收到 {other:?}"),
    }

    ws.send_text(
        json!({
            "type": "subscribe",
            "subscribeId": "e2e-sub-1",
            "workspaceId": "ws-missing",
            "interactionId": "int-missing",
        })
        .to_string(),
    )
    .await
    .expect("发送 subscribe 帧");
    let sub_resp = tokio::time::timeout(Duration::from_secs(3), ws.recv())
        .await
        .expect("等待 subscribe 回执超时")
        .expect("收到 subscribe 回执帧");
    match sub_resp {
        TunnelWsFrame::Text(text) => {
            assert!(
                text.contains("e2e-sub-1") || text.contains("error"),
                "{text}"
            );
        }
        other => panic!("期待网关订阅 JSON 帧，实际收到 {other:?}"),
    }

    ws.close().await;
    drop(client);
    env.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_tunnel_voice_websocket_reaches_the_voice_endpoint() {
    let env = E2eHarness::start(false).await;
    let issued = env.key_store.create("Voice-Phone").expect("签发普通 Key");
    let client = TunnelTransport::new(env.client_config(false));
    let timeout = Duration::from_secs(6);

    let mut voice = client
        .open_voice_websocket("/api/v1/voice", Some(&issued.plaintext), timeout)
        .await
        .expect("经隧道建立 /api/v1/voice 应成功");
    let ready = tokio::time::timeout(Duration::from_secs(3), voice.recv())
        .await
        .expect("等待语音 ready 超时")
        .expect("收到语音 ready 帧");
    match ready {
        TunnelWsFrame::Text(text) => {
            let value: Value = serde_json::from_str(&text).expect("ready 应为合法 JSON");
            assert_eq!(value["type"], "ready", "{text}");
            assert_eq!(value["sampleRate"], 16_000, "{text}");
        }
        other => panic!("期待语音 ready 文本帧，实际收到 {other:?}"),
    }

    voice.close().await;
    drop(client);
    env.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_tunnel_p2p_upgrade_and_relay_only_fallback() {
    // A. 开启 P2P 时在本地环回自动升级至 P2P 数据报。
    let p2p_env = E2eHarness::start(true).await;
    let key_a = p2p_env.key_store.create("P2P-Phone").expect("签发 Key");
    let p2p_client = TunnelTransport::new(p2p_env.client_config(true));
    let (status, _) = p2p_client
        .request_async(
            "GET",
            "/api/v1/meta",
            Some(&key_a.plaintext),
            None,
            Duration::from_secs(6),
        )
        .await
        .expect("P2P 模式首请求应成功");
    assert_eq!(status, 200);

    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let host_snap = p2p_env.tunnel_adapter.status_handle().snapshot();
        let client_snap = p2p_client.link_status();
        if host_snap.p2p_sessions >= 1 && client_snap.mode == TunnelLinkMode::P2p {
            assert!(client_snap.p2p_peer.is_some());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "P2P 未在预算内完成双向升级：host={host_snap:?}, client={client_snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    drop(p2p_client);
    p2p_env.shutdown().await;

    // B. 关闭 P2P 时稳定停留在 Relay 通道。
    let relay_env = E2eHarness::start(false).await;
    let key_b = relay_env
        .key_store
        .create("Relay-Phone")
        .expect("签发 Relay Key");
    let relay_client = TunnelTransport::new(relay_env.client_config(false));
    let (status, _) = relay_client
        .request_async(
            "GET",
            "/api/v1/meta",
            Some(&key_b.plaintext),
            None,
            Duration::from_secs(6),
        )
        .await
        .expect("Relay-only 请求应成功");
    assert_eq!(status, 200);
    assert_eq!(relay_client.link_status().mode, TunnelLinkMode::Relay);
    drop(relay_client);
    relay_env.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_tunnel_tofu_wrong_fingerprint_rejected() {
    let env = E2eHarness::start(false).await;
    let mut bad_cfg = env.client_config(false);
    bad_cfg.host_fingerprint =
        "sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff".to_owned();

    let client = TunnelTransport::new(bad_cfg);
    let err = client
        .ensure_connected(Duration::from_secs(4))
        .await
        .expect_err("篡改 TOFU 指纹必须立即拒绝建连");
    match err {
        TransportError::Unreachable {
            certificate: true,
            message,
        } => {
            assert!(
                message.contains("指纹") || message.contains("TOFU"),
                "{message}"
            );
        }
        other => panic!("期待 certificate=true 的 Unreachable 错误，实际为 {other:?}"),
    }

    // 也验证同步 GatewayTransport 同样拒绝错误指纹。
    let sync_err = client
        .get("/api/v1/meta", None, Duration::from_secs(2))
        .expect_err("同步 get 同样必须拒绝");
    assert!(matches!(
        sync_err,
        TransportError::Unreachable {
            certificate: true,
            ..
        }
    ));

    drop(client);
    env.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_tunnel_large_http_exceeding_flow_window_and_ws_fragmentation() {
    let env = E2eHarness::start(false).await;
    let issued = env.key_store.create("Large-Phone").expect("签发普通 Key");
    let client = TunnelTransport::new(env.client_config(false));
    let timeout = Duration::from_secs(10);

    // 1. 发送 320 KiB 请求体（超过默认 256 KiB 单流流控窗口），并接收 > 320 KiB 响应体。
    let payload = "A".repeat(320 * 1024);
    let (status, text) = client
        .request_async(
            "POST",
            "/api/v1/echo-large",
            Some(&issued.plaintext),
            Some(payload.as_bytes().to_vec()),
            timeout,
        )
        .await
        .expect("超过 256 KiB 流控窗口的 HTTP 往返必须依赖 WindowUpdate 队列正常完成");
    assert_eq!(status, 200, "{text}");
    let parsed: Value = serde_json::from_str(&text).expect("应返回合法 JSON");
    assert_eq!(parsed["receivedBytes"], Value::from(320 * 1024));
    assert_eq!(parsed["echo"].as_str().map(str::len), Some(320 * 1024));

    // 2. 发送超过 64 KiB 单帧上限的 WebSocket 大文本，宿主侧必须按 WS_FLAG_FIN 重组为单条完整消息再转交网关。
    let mut ws = client
        .open_websocket("/gateway/v1/ws", Some(&issued.plaintext), timeout)
        .await
        .expect("打开 WS");
    let big_non_json = "x".repeat(96 * 1024);
    ws.send_text(big_non_json)
        .await
        .expect("发送 96 KiB WS 消息");
    let reply = tokio::time::timeout(Duration::from_secs(4), ws.recv())
        .await
        .expect("等待 96 KiB WS 回复超时")
        .expect("收到单条完整 invalid_json 错误帧");
    match reply {
        TunnelWsFrame::Text(msg) => assert!(msg.contains("invalid_json"), "{msg}"),
        other => panic!("期待单条 invalid_json 回复，实际：{other:?}"),
    }
    // 第二次 ping 必须仍正常（如果未按 FIN 重组会被拆成两帧，后续还会有多余响应）。
    ws.send_text(json!({ "type": "ping" }).to_string())
        .await
        .expect("发送 ping");
    let pong = tokio::time::timeout(Duration::from_secs(3), ws.recv())
        .await
        .expect("等待 pong 超时")
        .expect("收到 pong");
    match pong {
        TunnelWsFrame::Text(msg) => assert!(msg.contains("pong"), "{msg}"),
        other => panic!("期待 pong，实际：{other:?}"),
    }

    ws.close().await;
    drop(client);
    env.shutdown().await;
}
