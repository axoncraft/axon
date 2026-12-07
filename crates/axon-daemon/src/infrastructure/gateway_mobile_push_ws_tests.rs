use super::test_support::{
    RecordingIngress, ScriptedEgress, TEST_AUTH_TOKEN, TEST_CONNECTION_LIMIT,
};
use super::*;
use crate::application::SessionEventObserver;
use crate::infrastructure::gateway_auth::{GatewayAuth, GatewayKeyStore};
use crate::infrastructure::gateway_kernel::GatewayKernel;
use crate::infrastructure::mobile_push_dispatcher::{
    MobilePushDispatcher, MobilePushDispatcherConfig,
};
use crate::infrastructure::mobile_push_inbox::MobilePushInbox;
use crate::infrastructure::mobile_push_store::{MobilePushStore, PushPrivacyMode};
use axon_domain::DaemonSessionId;
use axon_session::SessionEventRecord;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

struct PushWsTestServer {
    address: SocketAddr,
    adapter: HttpGatewayAdapter,
    kernel: GatewayKernel,
    dispatcher: Arc<MobilePushDispatcher>,
    _dir: tempfile::TempDir,
}

impl PushWsTestServer {
    fn start(enabled: bool, key_store: Option<Arc<GatewayKeyStore>>) -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Arc::new(MobilePushStore::open(dir.path()).unwrap());
        let inbox = Arc::new(MobilePushInbox::open(dir.path()).unwrap());
        let dispatcher = MobilePushDispatcher::new_with_store_and_inbox(
            store,
            MobilePushDispatcherConfig {
                enabled,
                default_privacy_mode: PushPrivacyMode::Redacted,
                ..MobilePushDispatcherConfig::default()
            },
            key_store.clone(),
            Some(inbox),
        );

        let mut auth = GatewayAuth::from_token(TEST_AUTH_TOKEN).unwrap();
        if let Some(ks) = key_store {
            auth = auth.with_key_store(ks);
        }
        let kernel = GatewayKernel::new_with_auth(
            RecordingIngress::idle(),
            ScriptedEgress::new(),
            TEST_CONNECTION_LIMIT,
            Some(Arc::new(auth)),
        );
        kernel.start().unwrap();
        let context = kernel.context().expect("运行中的 Gateway 上下文");
        let adapter = HttpGatewayAdapter::new(
            "127.0.0.1:0",
            Arc::new(EventProviderRegistry::new(dir.path().join("no-providers"))),
        )
        .with_mobile_push_dispatcher(Arc::clone(&dispatcher));
        adapter.start(context).unwrap();
        let address = adapter.local_addr().expect("http gateway bound");
        Self {
            address,
            adapter,
            kernel,
            dispatcher,
            _dir: dir,
        }
    }
}

impl Drop for PushWsTestServer {
    fn drop(&mut self) {
        self.adapter.stop();
        let _ = self.kernel.stop();
    }
}

fn plain_http_get(address: SocketAddr, path: &str, token: Option<&str>) -> (u16, String) {
    let mut stream = TcpStream::connect(address).unwrap();
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let auth_line = token
        .map(|val| format!("Authorization: Bearer {val}\r\n"))
        .unwrap_or_default();
    let req =
        format!("GET {path} HTTP/1.1\r\nHost: {address}\r\n{auth_line}Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    let _ = stream.read_to_string(&mut raw);
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, body.to_owned())
}

async fn connect_push_ws(
    address: SocketAddr,
    path_and_query: &str,
    token: Option<&str>,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStreamCompat>>,
    u16,
> {
    let url = format!("ws://{address}{path_and_query}");
    let mut req = url.into_client_request().unwrap();
    if let Some(token) = token {
        req.headers_mut()
            .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    }
    match tokio_tungstenite::connect_async(req).await {
        Ok((ws, _)) => Ok(ws),
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => Err(resp.status().as_u16()),
        Err(other) => panic!("unexpected ws error: {other:?}"),
    }
}

type TcpStreamCompat = tokio::net::TcpStream;

#[test]
fn push_ws_enforces_bearer_auth_and_disabled_status() {
    let server = PushWsTestServer::start(false, None);
    let address = server.address;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async move {
        assert_eq!(
            connect_push_ws(address, "/api/v1/mobile/push/ws", None)
                .await
                .unwrap_err(),
            401
        );
        // WS 拒绝 query api_token
        assert_eq!(
            connect_push_ws(
                address,
                &format!("/api/v1/mobile/push/ws?api_token={TEST_AUTH_TOKEN}"),
                None
            )
            .await
            .unwrap_err(),
            401
        );
        // 未开启 remote.push.enabled 时返回 409 push_disabled
        assert_eq!(
            connect_push_ws(address, "/api/v1/mobile/push/ws", Some(TEST_AUTH_TOKEN))
                .await
                .unwrap_err(),
            409
        );
        let (http_status, http_body) =
            plain_http_get(address, "/api/v1/mobile/push/ws", Some(TEST_AUTH_TOKEN));
        assert_eq!(http_status, 409);
        assert!(http_body.contains("push_disabled"));
    });
}

#[test]
fn push_ws_replays_after_seq_streams_live_replies_ping_and_closes_on_hot_disable() {
    let key_dir = tempfile::TempDir::new().unwrap();
    let key_store = GatewayKeyStore::open(key_dir.path()).unwrap();
    let alice = key_store.create("Alice Magic5").unwrap();
    let bob = key_store.create("Bob Phone").unwrap();

    let server = PushWsTestServer::start(true, Some(Arc::clone(&key_store)));
    let address = server.address;

    // 预置两条事件（含 active_subscribers = 2，验证不抑制）
    server.dispatcher.on_session_event(
        &SessionEventRecord {
            session_id: DaemonSessionId::new("sess-1").unwrap(),
            sequence: 1,
            generation: "gen-1".to_owned(),
            event_type: "turn_completed".to_owned(),
            payload_json: json!({
                "interactionId": "int-1",
                "status": "completed",
                "response": "绝密正文不得泄露"
            })
            .to_string(),
            emitted_at_ms: 10,
        },
        2,
    );
    // 另一把 Key（Bob）的专属测试推送不应流给 Alice
    let _ =
        server
            .dispatcher
            .send_test_push_for_actor(Some(&bob.id), &[], Some("Bob 专属测试"), None);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async move {
        let mut ws = connect_push_ws(
            address,
            "/api/v1/mobile/push/ws?afterSeq=0",
            Some(&alice.plaintext),
        )
        .await
        .expect("Alice 应连接成功");

        // 1) 收到补发第 1 条通知，且 redacted 不含正文
        let first_text = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let first_val: Value = serde_json::from_str(&first_text).unwrap();
        assert_eq!(first_val["type"], "notice");
        assert_eq!(first_val["notice"]["seq"], 1);
        assert!(
            !first_val["notice"]["body"]
                .as_str()
                .unwrap()
                .contains("绝密正文")
        );

        // 2) 发应用层 ping，收到携带 latestSeq 与 echoAtMs 的 pong
        ws.send(WsMessage::Text(
            json!({ "type": "ping", "atMs": 123456_u64 })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        let pong_text = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let pong_val: Value = serde_json::from_str(&pong_text).unwrap();
        assert_eq!(pong_val["type"], "pong");
        assert_eq!(pong_val["latestSeq"], 2);
        assert_eq!(pong_val["echoAtMs"], 123456);

        // 3) 实时到达 userQuestion，Alice 立即收到 seq=3
        server.dispatcher.on_session_event(
            &SessionEventRecord {
                session_id: DaemonSessionId::new("sess-2").unwrap(),
                sequence: 2,
                generation: "gen-1".to_owned(),
                event_type: "wire_event".to_owned(),
                payload_json: json!({
                    "interactionId": "int-q",
                    "kind": {
                        "type": "userQuestion",
                        "payload": {
                            "callId": "call-live",
                            "status": "pending",
                            "questions": [{ "question": "机密确认问题" }]
                        }
                    }
                })
                .to_string(),
                emitted_at_ms: 20,
            },
            1,
        );
        let live_text = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let live_val: Value = serde_json::from_str(&live_text).unwrap();
        assert_eq!(live_val["type"], "notice");
        assert_eq!(live_val["notice"]["seq"], 3);
        assert_eq!(live_val["notice"]["kind"], "question_pending");
        assert!(
            !live_val["notice"]["body"]
                .as_str()
                .unwrap()
                .contains("机密确认问题")
        );

        // 4) 热关闭 remote.push.enabled -> 在线连接收到 push_disabled 错误帧并关闭
        server.dispatcher.reconfigure(MobilePushDispatcherConfig {
            enabled: false,
            ..MobilePushDispatcherConfig::default()
        });
        let err_text = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let err_val: Value = serde_json::from_str(&err_text).unwrap();
        assert_eq!(err_val["type"], "error");
        assert_eq!(err_val["code"], "push_disabled");
    });
}

#[test]
fn revoking_connected_key_closes_active_push_ws_with_unauthorized() {
    let key_dir = tempfile::TempDir::new().unwrap();
    let key_store = GatewayKeyStore::open(key_dir.path()).unwrap();
    let alice = key_store.create("Alice Magic5").unwrap();

    let server = PushWsTestServer::start(true, Some(Arc::clone(&key_store)));
    let address = server.address;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async move {
        let mut ws = connect_push_ws(
            address,
            "/api/v1/mobile/push/ws?afterSeq=0",
            Some(&alice.plaintext),
        )
        .await
        .expect("Alice 应连接成功");

        key_store.revoke(&alice.id).unwrap();

        let err_text = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let err_val: Value = serde_json::from_str(&err_text).unwrap();
        assert_eq!(err_val["type"], "error");
        assert_eq!(err_val["code"], "unauthorized");

        server.dispatcher.on_session_event(
            &SessionEventRecord {
                session_id: DaemonSessionId::new("sess-revoked-ws").unwrap(),
                sequence: 1,
                generation: "gen-1".to_owned(),
                event_type: "turn_completed".to_owned(),
                payload_json: json!({
                    "interactionId": "int-revoked-ws",
                    "status": "completed",
                })
                .to_string(),
                emitted_at_ms: 30,
            },
            0,
        );

        let next_frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap();
        match next_frame {
            None | Some(Ok(WsMessage::Close(_))) | Some(Err(_)) => {}
            Some(Ok(other)) => panic!("密钥吊销后不应继续收到帧：{other:?}"),
        }
    });
}
