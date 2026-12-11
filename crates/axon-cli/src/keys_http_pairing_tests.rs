//! `/api/v1/keys/pair` 与 `/gateway/v1/pair/redeem` 端到端 HTTP 配对契约测试。

use std::sync::Arc;

use axon_daemon::infrastructure::gateway_auth::{
    GatewayAuth, GatewayKeyStore, GatewayPairingStore,
};
use axon_daemon::infrastructure::gateway_kernel::{
    GatewayAdapter, GatewayEgress, GatewayEventStream, GatewayIngress, GatewayKernel,
    GatewayKernelError, GatewaySessionTurnsRequest, GatewaySubscriptionRequest,
};
use axon_daemon::{EventProviderRegistry, GatewayHttpRouteHandler, HttpGatewayAdapter};
use axon_protocol::SubmitInteractionReceipt;
use serde_json::{Value, json};

use crate::keys_http_adapter::KeysHttpAdapter;
use crate::system_http_adapter::SystemHttpAdapter;
use crate::workbench_http_adapter::CompositeHttpAdapter;

const SUPER_ADMIN_TOKEN: &str = "super-admin-pairing-test-token";

struct EmptyIngress;

impl GatewayIngress for EmptyIngress {
    fn submit_external_event(
        &self,
        _event: axon_daemon::application::ExternalEventEnvelope,
    ) -> Result<SubmitInteractionReceipt, GatewayKernelError> {
        Err(GatewayKernelError::Ingress("未启用提交".to_owned()))
    }

    fn context_snapshot(
        &self,
        _session_id: &axon_domain::DaemonSessionId,
    ) -> Result<Option<axon_session::ContextSnapshot>, GatewayKernelError> {
        Ok(None)
    }

    fn settle_silent_turn(
        &self,
        _session_id: &axon_domain::DaemonSessionId,
        _interaction_id: &axon_domain::InteractionId,
    ) -> Result<axon_daemon::application::SilentTurnSettlementOutcome, GatewayKernelError> {
        Ok(axon_daemon::application::SilentTurnSettlementOutcome::NotInFlight)
    }
}

struct EmptyEgress;

impl GatewayEgress for EmptyEgress {
    fn subscribe_session_turns(
        &self,
        _request: GatewaySessionTurnsRequest,
    ) -> Result<Box<dyn GatewayEventStream>, GatewayKernelError> {
        Err(GatewayKernelError::Ingress("未启用订阅".to_owned()))
    }

    fn subscribe(
        &self,
        _request: GatewaySubscriptionRequest,
    ) -> Result<Box<dyn GatewayEventStream>, GatewayKernelError> {
        Err(GatewayKernelError::Ingress("未启用订阅".to_owned()))
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_idle_connections(0)
        .build()
        .new_agent()
}

fn post_json(agent: &ureq::Agent, url: &str, token: Option<&str>, body: &Value) -> (u16, Value) {
    let builder = agent.post(url).header("content-type", "application/json");
    let builder = match token {
        Some(token) => builder.header("authorization", &format!("Bearer {token}")),
        None => builder,
    };
    let bytes = serde_json::to_vec(body).expect("序列化 JSON");
    let response = builder.send(&bytes).expect("发送 POST 请求");
    let status = response.status().as_u16();
    let text = response.into_body().read_to_string().unwrap_or_default();
    let json = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
    (status, json)
}

fn get_json(agent: &ureq::Agent, url: &str, token: Option<&str>) -> (u16, Value) {
    let builder = agent.get(url);
    let builder = match token {
        Some(token) => builder.header("authorization", &format!("Bearer {token}")),
        None => builder,
    };
    let response = builder.call().expect("发送 GET 请求");
    let status = response.status().as_u16();
    let text = response.into_body().read_to_string().unwrap_or_default();
    let json = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
    (status, json)
}

fn delete_json(agent: &ureq::Agent, url: &str, token: Option<&str>) -> (u16, Value) {
    let builder = agent.delete(url);
    let builder = match token {
        Some(token) => builder.header("authorization", &format!("Bearer {token}")),
        None => builder,
    };
    let response = builder.call().expect("发送 DELETE 请求");
    let status = response.status().as_u16();
    let text = response.into_body().read_to_string().unwrap_or_default();
    let json = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
    (status, json)
}

#[test]
fn pairing_e2e_issues_single_use_pair_redeems_ordinary_key_and_supports_revocation() {
    let root = axon_test_support::test_temp_path("keys-http-pairing-e2e");
    std::fs::create_dir_all(&root).expect("创建测试根");
    let config_path = root.join("config.toml");
    std::fs::write(
        &config_path,
        "[remote.gateway]\nhttp_bind = \"127.0.0.1:0\"\n",
    )
    .expect("写入配置");

    let key_store = GatewayKeyStore::open(&root).expect("打开 Key 存储");
    let pairing_store = GatewayPairingStore::open(&root).expect("打开配对存储");
    let auth = Arc::new(
        GatewayAuth::from_token(SUPER_ADMIN_TOKEN)
            .expect("构造 auth")
            .with_key_store(Arc::clone(&key_store)),
    );
    let kernel = GatewayKernel::new_with_auth(
        Arc::new(EmptyIngress),
        Arc::new(EmptyEgress),
        64,
        Some(auth),
    );
    kernel.start().expect("启动内核");

    let keys_adapter = KeysHttpAdapter::new(Arc::clone(&key_store))
        .with_pairing_store(Arc::clone(&pairing_store), "127.0.0.1:3143");
    let system_adapter = SystemHttpAdapter::new(root.clone(), config_path);
    let composite: Arc<dyn GatewayHttpRouteHandler> = Arc::new(CompositeHttpAdapter::new(vec![
        Arc::new(keys_adapter),
        Arc::new(system_adapter),
    ]));

    let http = HttpGatewayAdapter::new("127.0.0.1:0", Arc::new(EventProviderRegistry::new(root)))
        .with_pairing_store(Arc::clone(&pairing_store))
        .with_route_handler(composite);
    http.start(kernel.context().expect("内核上下文"))
        .expect("启动 HTTP 网关");
    let addr = http.local_addr().expect("绑定地址");
    let base = format!("http://{addr}");
    let client = agent();

    // 1. 查询串带超管 token 调 /api/v1/keys/pair 必须返回 401。
    let (status, _) = post_json(
        &client,
        &format!("{base}/api/v1/keys/pair?api_token={SUPER_ADMIN_TOKEN}"),
        None,
        &json!({}),
    );
    assert_eq!(status, 401);

    // 2. 超管签发一次性配对会话。
    let (status, pair_body) = post_json(
        &client,
        &format!("{base}/api/v1/keys/pair"),
        Some(SUPER_ADMIN_TOKEN),
        &json!({ "ttlSecs": 120, "endpoints": [base.clone()] }),
    );
    assert_eq!(status, 200, "{pair_body}");
    let pair_token = pair_body["pairToken"]
        .as_str()
        .expect("应返回一次性 pairToken")
        .to_owned();
    assert!(pair_token.starts_with("axon_pair_"));
    assert!(
        pair_body["qrUri"]
            .as_str()
            .is_some_and(|uri| uri.starts_with("axon://pair/v1?payload="))
    );

    // 3. 兑换普通 Key，并验证重放第二次必须 401。
    //    deviceName 只决定 Key 标签，deviceTag 才是设备标签，两者互不回填。
    let (status, redeemed) = post_json(
        &client,
        &format!("{base}/gateway/v1/pair/redeem"),
        None,
        &json!({
            "pairToken": pair_token,
            "deviceName": "iPad Pro",
            "deviceTag": "书房平板",
        }),
    );
    assert_eq!(status, 200, "{redeemed}");
    let key_id = redeemed["id"].as_str().expect("key id").to_owned();
    let ordinary_key = redeemed["plaintext"]
        .as_str()
        .expect("普通 Key 明文")
        .to_owned();
    assert_eq!(redeemed["label"], "iPad Pro");

    // 落盘语义：标签来自 deviceName，设备标签来自 deviceTag。
    let (keys_status, keys_body) = get_json(
        &client,
        &format!("{base}/api/v1/keys"),
        Some(SUPER_ADMIN_TOKEN),
    );
    assert_eq!(keys_status, 200, "{keys_body}");
    let listed = keys_body["keys"].as_array().expect("keys 数组");
    let issued_key = listed
        .iter()
        .find(|key| key["id"] == key_id)
        .expect("列表含本次兑换的 Key");
    assert_eq!(issued_key["deviceTag"], "书房平板");
    assert_eq!(issued_key["label"], "iPad Pro");

    let (replay_status, replay_body) = post_json(
        &client,
        &format!("{base}/gateway/v1/pair/redeem"),
        None,
        &json!({ "pairToken": pair_token }),
    );
    assert_eq!(replay_status, 401);
    assert_eq!(replay_body["error"], "pairing_token_invalid");

    // 4. 普通 Key 可调用 /api/v1/meta（且 superAdmin 为 false），但管理面 /api/v1/keys* 一律 403。
    let (meta_status, meta) =
        get_json(&client, &format!("{base}/api/v1/meta"), Some(&ordinary_key));
    assert_eq!(meta_status, 200, "{meta}");
    assert_eq!(meta["superAdmin"], false);

    let (keys_status, _) = get_json(&client, &format!("{base}/api/v1/keys"), Some(&ordinary_key));
    assert_eq!(keys_status, 403);
    let (pair_forbidden, _) = post_json(
        &client,
        &format!("{base}/api/v1/keys/pair"),
        Some(&ordinary_key),
        &json!({}),
    );
    assert_eq!(pair_forbidden, 403);

    // 5. 超管吊销后，该普通 Key 立即变为 401。
    let (revoke_status, _) = delete_json(
        &client,
        &format!("{base}/api/v1/keys/{key_id}"),
        Some(SUPER_ADMIN_TOKEN),
    );
    assert_eq!(revoke_status, 200);
    let (after_revoke, _) = get_json(&client, &format!("{base}/api/v1/meta"), Some(&ordinary_key));
    assert_eq!(after_revoke, 401);

    http.stop();
}
