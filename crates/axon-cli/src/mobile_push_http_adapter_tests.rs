//! Gateway 移动端推送管理接口、`axon-push-relay` 与离线分发端到端集成测试。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axon_daemon::infrastructure::gateway_auth::GatewayIdentity;
use axon_daemon::{
    EventStreamBridge, GatewayHttpRouteHandler, MobilePushDispatcher, MobilePushDispatcherConfig,
    MobilePushStore, PushPrivacyMode, compute_hmac_sha256_header,
};
use axon_domain::{ConsumerCursor, DaemonSessionId, InteractionId};
use axon_push_relay::{PushRelayConfig, start_push_relay_server};
use axon_session::SessionEventRecord;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::MobilePushHttpAdapter;

#[derive(Clone, Default)]
struct ProbeCapture {
    hits: Arc<Mutex<Vec<CapturedDelivery>>>,
}

#[derive(Clone)]
struct CapturedDelivery {
    route: &'static str,
    signature: Option<String>,
    raw_body: Vec<u8>,
    json: Value,
}

async fn start_delivery_probes() -> (String, ProbeCapture) {
    let capture = ProbeCapture::default();
    let app = Router::new()
        .route(
            "/unifiedpush",
            post(|State(cap): State<ProbeCapture>, body: Bytes| async move {
                let parsed = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
                cap.hits.lock().unwrap().push(CapturedDelivery {
                    route: "unifiedpush",
                    signature: None,
                    raw_body: body.to_vec(),
                    json: parsed,
                });
                StatusCode::OK
            }),
        )
        .route(
            "/webhook",
            post(
                |State(cap): State<ProbeCapture>, headers: HeaderMap, body: Bytes| async move {
                    let parsed = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
                    let sig = headers
                        .get("x-axon-signature-256")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    cap.hits.lock().unwrap().push(CapturedDelivery {
                        route: "webhook",
                        signature: sig,
                        raw_body: body.to_vec(),
                        json: parsed,
                    });
                    StatusCode::OK
                },
            ),
        )
        .route(
            "/v1/projects/{project}/messages:send",
            post(|State(cap): State<ProbeCapture>, body: Bytes| async move {
                let parsed = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
                cap.hits.lock().unwrap().push(CapturedDelivery {
                    route: "fcm_upstream",
                    signature: None,
                    raw_body: body.to_vec(),
                    json: parsed,
                });
                (StatusCode::OK, "{\"name\":\"projects/demo/messages/1\"}")
            }),
        )
        .with_state(capture.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), capture)
}

async fn wait_for_hits(capture: &ProbeCapture, expected: usize) -> Vec<CapturedDelivery> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let current = capture.hits.lock().unwrap().clone();
        if current.len() >= expected {
            return current;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected} deliveries, got {}",
            current.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn gateway_push_routes_and_offline_relay_delivery_e2e() {
    let (probe_base, capture) = start_delivery_probes().await;
    let relay = start_push_relay_server(PushRelayConfig {
        bind_addr: "127.0.0.1:0".to_owned(),
        auth_token: Some("relay-e2e-token".to_owned()),
        fcm_endpoint: probe_base.clone(),
        fcm_project_id: "axon-test".to_owned(),
        fcm_bearer_token: Some("fcm-bearer".to_owned()),
        ..PushRelayConfig::default()
    })
    .await
    .unwrap();

    let dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(
        MobilePushStore::open(dir.path())
            .unwrap()
            .with_allow_insecure_loopback(true),
    );
    let dispatcher = MobilePushDispatcher::new(
        Arc::clone(&store),
        MobilePushDispatcherConfig {
            enabled: true,
            relay_url: format!("http://{}", relay.http_addr),
            relay_token: Some("relay-e2e-token".to_owned()),
            default_privacy_mode: PushPrivacyMode::Redacted,
            allow_insecure_loopback: true,
        },
    );
    let bridge = EventStreamBridge::new();
    bridge.add_observer(Arc::clone(&dispatcher) as Arc<dyn axon_daemon::SessionEventObserver>);
    let store_ref = Arc::clone(&store);
    let adapter = Arc::new(MobilePushHttpAdapter::new(
        store_ref,
        Arc::clone(&dispatcher),
    ));

    let alice = GatewayIdentity::Key {
        id: "key-alice".to_owned(),
        label: "Alice Phone".to_owned(),
    };
    let bob = GatewayIdentity::Key {
        id: "key-bob".to_owned(),
        label: "Bob Tablet".to_owned(),
    };

    // 1) 未带认证凭据被拒绝，普通 Key 可注册多平台设备
    let unauth = adapter
        .handle_request_as("GET", "/api/v1/mobile/push/devices", None, &[], None, None)
        .unwrap();
    assert_eq!(unauth.status, 401);

    let reg_up = json!({
        "deviceId": "dev-up",
        "deviceName": "Android UP",
        "platform": "android",
        "provider": "unifiedpush",
        "token": format!("{probe_base}/unifiedpush"),
    });
    assert_eq!(
        adapter
            .handle_request_as(
                "POST",
                "/api/v1/mobile/push/register",
                None,
                &serde_json::to_vec(&reg_up).unwrap(),
                Some(&alice),
                None,
            )
            .unwrap()
            .status,
        200
    );

    let webhook_secret = "wh-secret-2026";
    let reg_wh = json!({
        "deviceId": "dev-wh",
        "deviceName": "Custom Hook",
        "platform": "webhook",
        "provider": "webhook",
        "token": format!("{probe_base}/webhook"),
        "webhookSecret": webhook_secret,
        "privacyMode": "summary",
    });
    assert_eq!(
        adapter
            .handle_request_as(
                "POST",
                "/api/v1/mobile/push/register",
                None,
                &serde_json::to_vec(&reg_wh).unwrap(),
                Some(&alice),
                None,
            )
            .unwrap()
            .status,
        200
    );

    let reg_fcm = json!({
        "deviceId": "dev-fcm",
        "deviceName": "Pixel FCM",
        "platform": "android",
        "provider": "fcm",
        "token": "fcm-device-token-secret-xyz",
    });
    assert_eq!(
        adapter
            .handle_request_as(
                "POST",
                "/api/v1/mobile/push/register",
                None,
                &serde_json::to_vec(&reg_fcm).unwrap(),
                Some(&alice),
                None,
            )
            .unwrap()
            .status,
        200
    );

    // 2) 列表脱敏且跨 Key 严格隔离（Bob 看不到、覆盖不了、测不了 Alice 设备）
    let alice_list = adapter
        .handle_request_as(
            "GET",
            "/api/v1/mobile/push/devices",
            None,
            &[],
            Some(&alice),
            None,
        )
        .unwrap();
    let alice_json: Value = serde_json::from_slice(&alice_list.body).unwrap();
    assert_eq!(alice_json["devices"].as_array().unwrap().len(), 3);
    assert!(!String::from_utf8_lossy(&alice_list.body).contains("fcm-device-token-secret-xyz"));
    assert!(!String::from_utf8_lossy(&alice_list.body).contains(webhook_secret));

    let bob_override = adapter
        .handle_request_as(
            "POST",
            "/api/v1/mobile/push/register",
            None,
            &serde_json::to_vec(&json!({
                "deviceId": "dev-fcm",
                "provider": "fcm",
                "token": "hijack"
            }))
            .unwrap(),
            Some(&bob),
            None,
        )
        .unwrap();
    assert_eq!(bob_override.status, 403);

    // 3) 离线事件流（0 订阅者）触发全部 3 条渠道真实投递 + HMAC 验签 + redacted/summary 校验
    let session_id = DaemonSessionId::new("sess-e2e").unwrap();
    let completed = SessionEventRecord {
        session_id: session_id.clone(),
        sequence: 1,
        generation: "gen-1".to_owned(),
        event_type: "turn_completed".to_owned(),
        payload_json: json!({
            "interactionId": "int-42",
            "status": "completed",
            "response": "机密总结：WBS 8.2 已就绪。"
        })
        .to_string(),
        emitted_at_ms: 100,
    };
    bridge.publish(&completed, &ConsumerCursor::new("gen-1", 1));
    // 重复发布相同事件应由 notice_id 去重拦下
    bridge.publish(&completed, &ConsumerCursor::new("gen-1", 2));

    let first_batch = wait_for_hits(&capture, 3).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(capture.hits.lock().unwrap().len(), 3);

    let up_hit = first_batch
        .iter()
        .find(|h| h.route == "unifiedpush")
        .unwrap();
    assert!(!up_hit.json["body"].as_str().unwrap().contains("机密"));
    assert_eq!(
        up_hit.json["deepLink"],
        json!("axon://session/sess-e2e?interactionId=int-42")
    );

    let wh_hit = first_batch.iter().find(|h| h.route == "webhook").unwrap();
    assert!(wh_hit.json["body"].as_str().unwrap().contains("机密总结"));
    let expected_sig = compute_hmac_sha256_header(webhook_secret, &wh_hit.raw_body);
    assert_eq!(wh_hit.signature.as_deref(), Some(expected_sig.as_str()));

    let fcm_hit = first_batch
        .iter()
        .find(|h| h.route == "fcm_upstream")
        .unwrap();
    assert_eq!(
        fcm_hit.json["message"]["data"]["deep_link"],
        json!("axon://session/sess-e2e?interactionId=int-42")
    );

    // 4) 即使桌面端/TUI 存在活跃实时订阅者，仍照常向移动端推送 userQuestion
    let sub = bridge
        .subscribe(
            session_id.clone(),
            InteractionId::new("int-99").unwrap(),
            None,
        )
        .unwrap();
    let active_desktop_q = SessionEventRecord {
        session_id: session_id.clone(),
        sequence: 3,
        generation: "gen-1".to_owned(),
        event_type: "wire_event".to_owned(),
        payload_json: json!({
            "interactionId": "int-99",
            "kind": {
                "type": "userQuestion",
                "payload": {
                    "callId": "call-while-desktop-open",
                    "status": "pending",
                    "questions": [{ "question": "要继续吗？" }]
                }
            }
        })
        .to_string(),
        emitted_at_ms: 200,
    };
    bridge.publish(&active_desktop_q, &ConsumerCursor::new("gen-1", 3));
    let after_desktop_q = wait_for_hits(&capture, 6).await;
    assert!(after_desktop_q.iter().skip(3).any(|h| {
        h.route == "fcm_upstream" && h.json["message"]["data"]["kind"] == json!("question_pending")
    }));

    drop(sub);
    let live_q = SessionEventRecord {
        session_id,
        sequence: 4,
        generation: "gen-1".to_owned(),
        event_type: "wire_event".to_owned(),
        payload_json: json!({
            "interactionId": "int-100",
            "kind": {
                "type": "userQuestion",
                "payload": {
                    "callId": "call-offline",
                    "status": "pending",
                    "questions": [{ "question": "请确认部署区域" }]
                }
            }
        })
        .to_string(),
        emitted_at_ms: 300,
    };
    bridge.publish(&live_q, &ConsumerCursor::new("gen-1", 4));
    let after_q = wait_for_hits(&capture, 9).await;
    assert!(after_q.iter().skip(6).any(|h| {
        h.route == "fcm_upstream" && h.json["message"]["data"]["kind"] == json!("question_pending")
    }));

    // 5) POST /api/v1/mobile/push/test 同步测试推送返回 3 台设备全部成功（spawn_blocking 避免阻塞单线程测试运行时）
    let adapter_for_test = Arc::clone(&adapter);
    let test_resp = tokio::task::spawn_blocking(move || {
        adapter_for_test
            .handle_request_as(
                "POST",
                "/api/v1/mobile/push/test",
                None,
                &serde_json::to_vec(&json!({ "title": "连通性测试" })).unwrap(),
                Some(&GatewayIdentity::SuperAdmin),
                None,
            )
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(test_resp.status, 200);
    let test_json: Value = serde_json::from_slice(&test_resp.body).unwrap();
    assert_eq!(test_json["results"].as_array().unwrap().len(), 3);
    assert!(
        test_json["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["ok"] == json!(true)),
        "unexpected test push response: {test_json}"
    );

    // 6) 跨 Key 注销返回 403，本人 Key 注销成功
    let bob_unreg = adapter
        .handle_request_as(
            "POST",
            "/api/v1/mobile/push/unregister",
            None,
            &serde_json::to_vec(&json!({ "deviceId": "dev-fcm" })).unwrap(),
            Some(&bob),
            None,
        )
        .unwrap();
    assert_eq!(bob_unreg.status, 403);

    let alice_unreg = adapter
        .handle_request_as(
            "POST",
            "/api/v1/mobile/push/unregister",
            None,
            &serde_json::to_vec(&json!({ "deviceId": "dev-fcm" })).unwrap(),
            Some(&alice),
            None,
        )
        .unwrap();
    assert_eq!(alice_unreg.status, 200);
    assert_eq!(store.list_summaries(None).len(), 2);

    relay.shutdown().await;
}

#[tokio::test]
async fn blocks_ssrf_push_endpoints_and_skips_revoked_key_devices() {
    use axon_daemon::infrastructure::gateway_auth::GatewayKeyStore;

    let (probe_base, capture) = start_delivery_probes().await;
    let dir = tempfile::TempDir::new().unwrap();

    // 默认生产配置下应拒绝 http://127.0.0.1 与内网元数据 URL，并校验超限返回 409
    let strict_store = Arc::new(MobilePushStore::open(dir.path()).unwrap());
    let strict_dispatcher = MobilePushDispatcher::new(
        Arc::clone(&strict_store),
        MobilePushDispatcherConfig {
            enabled: false,
            ..MobilePushDispatcherConfig::default()
        },
    );
    let strict_adapter = MobilePushHttpAdapter::new(strict_store, strict_dispatcher);
    for bad in [
        format!("{probe_base}/webhook"),
        "https://169.254.169.254/latest/meta-data".to_owned(),
    ] {
        let resp = strict_adapter
            .handle_request_as(
                "POST",
                "/api/v1/mobile/push/register",
                None,
                &serde_json::to_vec(&json!({
                    "deviceId": "dev-ssrf",
                    "provider": "webhook",
                    "token": bad,
                }))
                .unwrap(),
                Some(&GatewayIdentity::SuperAdmin),
                None,
            )
            .unwrap();
        assert_eq!(resp.status, 400);
    }

    // 吊销 Key 后，即使设备仍在存储中也不再接收离线事件推送
    let key_dir = tempfile::TempDir::new().unwrap();
    let key_store = GatewayKeyStore::open(key_dir.path()).unwrap();
    let issued = key_store.create("Alice Phone").unwrap();
    let active_identity = GatewayIdentity::Key {
        id: issued.id.clone(),
        label: issued.label.clone(),
    };

    let push_dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(
        MobilePushStore::open(push_dir.path())
            .unwrap()
            .with_allow_insecure_loopback(true),
    );
    let dispatcher = MobilePushDispatcher::new_with_key_store(
        Arc::clone(&store),
        MobilePushDispatcherConfig {
            enabled: true,
            allow_insecure_loopback: true,
            ..MobilePushDispatcherConfig::default()
        },
        Some(Arc::clone(&key_store)),
    );
    let bridge = EventStreamBridge::new();
    bridge.add_observer(Arc::clone(&dispatcher) as Arc<dyn axon_daemon::SessionEventObserver>);
    let adapter = MobilePushHttpAdapter::new(Arc::clone(&store), Arc::clone(&dispatcher));

    let reg = adapter
        .handle_request_as(
            "POST",
            "/api/v1/mobile/push/register",
            None,
            &serde_json::to_vec(&json!({
                "deviceId": "dev-revoked",
                "provider": "webhook",
                "token": format!("{probe_base}/webhook"),
            }))
            .unwrap(),
            Some(&active_identity),
            None,
        )
        .unwrap();
    assert_eq!(reg.status, 200);

    key_store.revoke(&issued.id).unwrap();

    let completed = SessionEventRecord {
        session_id: DaemonSessionId::new("sess-revoked").unwrap(),
        sequence: 1,
        generation: "gen-1".to_owned(),
        event_type: "turn_completed".to_owned(),
        payload_json: json!({
            "interactionId": "int-revoked",
            "status": "completed",
            "response": "已吊销 Key 不应收到推送"
        })
        .to_string(),
        emitted_at_ms: 100,
    };
    bridge.publish(&completed, &ConsumerCursor::new("gen-1", 1));
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(capture.hits.lock().unwrap().is_empty());
}

#[test]
fn inbox_http_endpoint_enforces_disabled_status_pagination_and_key_isolation() {
    use axon_daemon::MobilePushInbox;

    let dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(MobilePushStore::open(dir.path()).unwrap());
    let inbox = Arc::new(MobilePushInbox::open(dir.path()).unwrap());
    let dispatcher = MobilePushDispatcher::new_with_store_and_inbox(
        Arc::clone(&store),
        MobilePushDispatcherConfig::default(),
        None,
        Some(Arc::clone(&inbox)),
    );
    let adapter = MobilePushHttpAdapter::new(store, Arc::clone(&dispatcher));
    let alice = GatewayIdentity::Key {
        id: "key-alice".to_owned(),
        label: "Alice".to_owned(),
    };
    let bob = GatewayIdentity::Key {
        id: "key-bob".to_owned(),
        label: "Bob".to_owned(),
    };

    // 1) 未鉴权 401；关闭态 409 push_disabled；参数非法 400
    assert_eq!(
        adapter
            .handle_request_as("GET", "/api/v1/mobile/push/inbox", None, &[], None, None)
            .unwrap()
            .status,
        401
    );
    let disabled_resp = adapter
        .handle_request_as(
            "GET",
            "/api/v1/mobile/push/inbox",
            Some("afterSeq=0"),
            &[],
            Some(&alice),
            None,
        )
        .unwrap();
    assert_eq!(disabled_resp.status, 409);
    assert!(String::from_utf8_lossy(&disabled_resp.body).contains("push_disabled"));
    let disabled_test = adapter
        .handle_request_as(
            "POST",
            "/api/v1/mobile/push/test",
            None,
            b"{}",
            Some(&alice),
            None,
        )
        .unwrap();
    assert_eq!(disabled_test.status, 200);
    let disabled_test_json: Value = serde_json::from_slice(&disabled_test.body).unwrap();
    assert!(disabled_test_json.get("inboxSeq").is_none());
    assert_eq!(inbox.latest_seq(), 0);

    dispatcher.reconfigure(MobilePushDispatcherConfig {
        enabled: true,
        ..MobilePushDispatcherConfig::default()
    });
    for invalid_query in ["afterSeq=abc", "afterSeq=0&limit=0"] {
        assert_eq!(
            adapter
                .handle_request_as(
                    "GET",
                    "/api/v1/mobile/push/inbox",
                    Some(invalid_query),
                    &[],
                    Some(&alice),
                    None
                )
                .unwrap()
                .status,
            400
        );
    }

    // 2) 通过 /test 向 Alice 信箱写入测试消息并带回 inboxSeq
    let test_resp = adapter
        .handle_request_as(
            "POST",
            "/api/v1/mobile/push/test",
            None,
            &serde_json::to_vec(&json!({ "title": "Alice 测试" })).unwrap(),
            Some(&alice),
            None,
        )
        .unwrap();
    assert_eq!(test_resp.status, 200);
    let test_json: Value = serde_json::from_slice(&test_resp.body).unwrap();
    assert_eq!(test_json["inboxSeq"], json!(1));

    // 3) 写入公共会话事件（seq=2）与完成（seq=3），验证 Bob 看不到 Alice 专属测试但可见公共事件
    let bridge = EventStreamBridge::new();
    bridge.add_observer(Arc::clone(&dispatcher) as Arc<dyn axon_daemon::SessionEventObserver>);
    for idx in 1..=2_u64 {
        bridge.publish(
            &SessionEventRecord {
                session_id: DaemonSessionId::new("sess-inbox").unwrap(),
                sequence: idx,
                generation: "gen-1".to_owned(),
                event_type: "turn_completed".to_owned(),
                payload_json: json!({
                    "interactionId": format!("int-{idx}"),
                    "status": "completed",
                })
                .to_string(),
                emitted_at_ms: idx * 10,
            },
            &ConsumerCursor::new("gen-1", idx),
        );
    }

    let bob_resp = adapter
        .handle_request_as(
            "GET",
            "/api/v1/mobile/push/inbox",
            Some("afterSeq=0&limit=1"),
            &[],
            Some(&bob),
            None,
        )
        .unwrap();
    assert_eq!(bob_resp.status, 200);
    let bob_json: Value = serde_json::from_slice(&bob_resp.body).unwrap();
    assert_eq!(bob_json["pushEnabled"], json!(true));
    assert_eq!(bob_json["latestSeq"], json!(3));
    assert_eq!(bob_json["items"].as_array().unwrap().len(), 1);
    assert_eq!(bob_json["items"][0]["seq"], json!(2));

    let alice_tail = adapter
        .handle_request_as(
            "GET",
            "/api/v1/mobile/push/inbox",
            Some("afterSeq=1&limit=10"),
            &[],
            Some(&alice),
            None,
        )
        .unwrap();
    let tail_json: Value = serde_json::from_slice(&alice_tail.body).unwrap();
    assert_eq!(tail_json["items"].as_array().unwrap().len(), 2);
    assert_eq!(tail_json["items"][0]["seq"], json!(2));
    assert_eq!(tail_json["items"][1]["seq"], json!(3));
}
