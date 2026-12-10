//! `desktop` / `app` / `voice` / `webhook` 渠道端到端集成测试：
//! 串联真实 `DaemonGatewayBridge` -> `ExternalEventIngress` -> `DaemonHost` -> `InteractionTurnRunner`
//! -> `client_channel_of` -> 上游 HTTP 真实抓包 User-Agent。

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use axon_agent_runtime::{
    AgentModelMessage, PromptCacheProviderWireFormat, ProviderPromptCachePlanInput,
    ProviderPromptCachePlanRuntime, ProviderStreamProtocol, ProviderStreamingHttpRequestInput,
    ProviderStreamingHttpRequestRuntime, ProviderStreamingTransportOutcome, RunCancelToken,
};
use axon_client_identity::{ClientChannel, user_agent};
use axon_config::ProviderCapabilities;
use axon_daemon::{
    DaemonGatewayBridge, DaemonHost, ExternalEventEnvelope, GatewayIngress as _, ProcessIdentity,
};
use axon_domain::{ConsumerCursor, RuntimeHostId};
use axon_provider_transport::{ProviderHttpTransportInput, ProviderHttpTransportRuntime};
use axon_session::{
    CheckpointTelemetry, NewSessionRequest, RuntimeStore as _, SessionEventRecord,
    SqliteRuntimeStore, WorkspaceResolver, WorkspaceStore as _,
};
use axon_session_runtime::{
    ActionExecutionRequest, EventPublisher, ProviderTurnRequest, RuntimeClock, TurnExecutionError,
    TurnExecutionOutcome, TurnExecutor, application::build_provider_turn_request,
    model::RuntimeEvent,
};

use super::client_channel_of;

#[derive(Clone, Copy)]
struct FixedClock(u64);

impl RuntimeClock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy)]
struct TestProcess;

impl ProcessIdentity for TestProcess {
    fn pid(&self) -> u32 {
        1
    }

    fn process_start_id(&self) -> Option<String> {
        None
    }
}

#[derive(Clone, Copy)]
struct NoopPublisher;

impl EventPublisher for NoopPublisher {
    fn publish(&self, _event: &SessionEventRecord, _cursor: &ConsumerCursor) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Clone, Default)]
struct CapturingTurnExecutor {
    captured: Arc<Mutex<Vec<ProviderTurnRequest>>>,
}

impl TurnExecutor for CapturingTurnExecutor {
    fn execute(
        &self,
        request: ActionExecutionRequest,
    ) -> Result<TurnExecutionOutcome, TurnExecutionError> {
        let provider_request =
            build_provider_turn_request(&request.action, &request.context, request.runtime_profile)
                .map_err(TurnExecutionError::permanent)?;
        self.captured
            .lock()
            .expect("捕获执行请求")
            .push(provider_request);
        Ok(TurnExecutionOutcome {
            events: vec![RuntimeEvent {
                event_type: "turn_completed".to_owned(),
                payload_json: serde_json::json!({ "response": "ok" }).to_string(),
            }],
            next_execution: None,
            checkpoint: CheckpointTelemetry::default(),
        })
    }
}

fn capture_upstream_once() -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("应能绑定本地回环端口");
    let address = listener.local_addr().expect("应能取得绑定地址");
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("应收到一次上游请求");
        let mut reader = BufReader::new(stream.try_clone().expect("克隆 TcpStream"));
        let mut head_lines = Vec::new();
        let mut content_length = 0_usize;
        loop {
            let mut line = String::new();
            let read = reader.read_line(&mut line).expect("读取请求头行");
            if read == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("content-length")
            {
                content_length = value.trim().parse::<usize>().unwrap_or(0);
            }
            head_lines.push(line);
        }
        if content_length > 0 {
            let mut body = vec![0_u8; content_length];
            let _ = reader.read_exact(&mut body);
        }
        let _ = sender.send(head_lines.concat());
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
            sse.len()
        );
        stream
            .write_all(response.as_bytes())
            .expect("写入 SSE 响应");
        let _ = stream.flush();
    });
    (format!("http://{address}/v1"), receiver, handle)
}

fn send_and_capture_user_agent(resolved_channel: ClientChannel) -> String {
    let (base_url, header_rx, server_handle) = capture_upstream_once();
    let messages = vec![AgentModelMessage::text("user", "ping")];
    let prompt_cache_plan = ProviderPromptCachePlanRuntime
        .plan(ProviderPromptCachePlanInput {
            provider_name: "local-capture".to_owned(),
            capabilities: ProviderCapabilities::stateless(),
            format: PromptCacheProviderWireFormat::OpenAiCompatibleChat,
            model_id: "test-model".to_owned(),
            context_window: 8_192,
            supports_tools: true,
            supports_vision: false,
            messages: messages.clone().into(),
            model_tools: Vec::new(),
            context_section_count: 1,
        })
        .expect("cache plan");

    let request_plan = ProviderStreamingHttpRequestRuntime
        .plan_with_channel(
            ProviderStreamingHttpRequestInput {
                provider_name: "local-capture".to_owned(),
                capabilities: ProviderCapabilities::stateless(),
                supports_vision: false,
                protocol: ProviderStreamProtocol::OpenAiCompatible,
                base_url,
                model_id: "test-model".to_owned(),
                messages: messages.into(),
                attachment_archive_root: None,
                model_tools: Vec::new(),
                prompt_cache_plan,
                api_key_env: None,
                api_key: Some("local-test-credential".to_owned()),
                service_tier: None,
                reasoning_effort: None,
                reasoning_summary: None,
                structured_output: None,
                server_conversation_state_ref: None,
                anthropic_max_tokens: 1_024,
            },
            resolved_channel,
        )
        .expect("HTTP 请求计划");

    let mut sse_lines = Vec::new();
    let outcome = ProviderHttpTransportRuntime
        .send_with_line_callback(
            ProviderHttpTransportInput {
                request_plan,
                timeout_ms: 5_000,
                enable_request_compression: false,
            },
            &RunCancelToken::default(),
            |line| sse_lines.push(line.to_owned()),
        )
        .expect("本地抓包传输应成功");
    assert!(
        matches!(
            outcome,
            ProviderStreamingTransportOutcome::StreamCompleted { http_status: 200 }
                | ProviderStreamingTransportOutcome::AggregatedStream {
                    http_status: 200,
                    ..
                }
        ),
        "上游 HTTP 抓包应返回 200 完成态，实际：{outcome:?}"
    );
    assert!(!sse_lines.is_empty(), "应收到 SSE 增量或完成行");

    let captured_headers = header_rx.recv().expect("应收到抓包请求头");
    server_handle.join().expect("本地抓包服务线程正常收口");
    captured_headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("user-agent")
                .then(|| value.trim().to_owned())
        })
        .expect("上游请求必须包含 User-Agent 头")
}

#[test]
fn gateway_ingress_routes_desktop_app_voice_and_webhook_to_exact_user_agent() {
    let dir = axon_test_support::test_temp_dir();
    let workspace_dir = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir).expect("创建临时工作区");
    let now_ms = 1_700_000_000_000_u64;
    let store = SqliteRuntimeStore::new(dir.path().join("runtime.sqlite3"));
    let workspace = WorkspaceResolver
        .resolve(&workspace_dir, now_ms)
        .expect("解析工作区");
    store.register_workspace(&workspace).expect("注册工作区");
    let workspace_id = workspace.workspace_id.as_str().to_owned();

    let executor = CapturingTurnExecutor::default();
    let mut host = DaemonHost::new(
        store.clone(),
        executor.clone(),
        NoopPublisher,
        FixedClock(now_ms),
        TestProcess,
        RuntimeHostId::new("ua-e2e-host").expect("合法 Host ID"),
        60_000,
        60_000,
    );
    host.start().expect("启动 DaemonHost");
    let bridge = DaemonGatewayBridge::new(host.gateway_dependencies());

    let desktop_session = axon_session::new_session_id();
    let mut created = NewSessionRequest::primary(
        desktop_session.clone(),
        workspace.workspace_root.as_str(),
        now_ms,
    );
    created.workspace_id = Some(workspace_id.clone());
    store.create_session_with(&created).expect("创建桌面会话");

    let cases = [
        (
            "desktop-turn",
            ExternalEventEnvelope {
                source_channel: "desktop".to_owned(),
                client: Some("desktop".to_owned()),
                event_id: "evt-desktop-1".to_owned(),
                session_id: Some(desktop_session.clone()),
                workspace_id: workspace_id.clone(),
                observed_at_ms: now_ms,
                expires_at_ms: now_ms + 60_000,
                content: "来自桌面端".to_owned(),
                title: None,
                correlation_key: None,
                reply_channel: "desktop".to_owned(),
                reply_destination: desktop_session.as_str().to_owned(),
                attachments: Vec::new(),
                model: None,
                reasoning_effort: None,
                voice: false,
                client_location: None,
            },
            ClientChannel::Desktop,
        ),
        (
            "app-resume-desktop-turn",
            ExternalEventEnvelope {
                source_channel: "app".to_owned(),
                client: Some("app".to_owned()),
                event_id: "evt-app-1".to_owned(),
                session_id: Some(desktop_session.clone()),
                workspace_id: workspace_id.clone(),
                observed_at_ms: now_ms,
                expires_at_ms: now_ms + 60_000,
                content: "从手机续聊桌面会话".to_owned(),
                title: None,
                correlation_key: None,
                reply_channel: "app".to_owned(),
                reply_destination: desktop_session.as_str().to_owned(),
                attachments: Vec::new(),
                model: None,
                reasoning_effort: None,
                voice: false,
                client_location: None,
            },
            ClientChannel::App,
        ),
        (
            "desktop-voice-turn",
            ExternalEventEnvelope {
                source_channel: "desktop".to_owned(),
                client: Some("voice".to_owned()),
                event_id: "evt-voice-desktop-1".to_owned(),
                session_id: Some(desktop_session.clone()),
                workspace_id: workspace_id.clone(),
                observed_at_ms: now_ms,
                expires_at_ms: now_ms + 60_000,
                content: "桌面语音委派".to_owned(),
                title: None,
                correlation_key: None,
                reply_channel: "desktop".to_owned(),
                reply_destination: desktop_session.as_str().to_owned(),
                attachments: Vec::new(),
                model: None,
                reasoning_effort: None,
                voice: true,
                client_location: None,
            },
            ClientChannel::Desktop,
        ),
        (
            "app-voice-turn",
            ExternalEventEnvelope {
                source_channel: "app".to_owned(),
                client: Some("voice".to_owned()),
                event_id: "evt-voice-app-1".to_owned(),
                session_id: Some(desktop_session.clone()),
                workspace_id: workspace_id.clone(),
                observed_at_ms: now_ms,
                expires_at_ms: now_ms + 60_000,
                content: "手机语音委派".to_owned(),
                title: None,
                correlation_key: None,
                reply_channel: "app".to_owned(),
                reply_destination: desktop_session.as_str().to_owned(),
                attachments: Vec::new(),
                model: None,
                reasoning_effort: None,
                voice: true,
                client_location: None,
            },
            ClientChannel::App,
        ),
        (
            "github-webhook-turn",
            ExternalEventEnvelope {
                source_channel: "github".to_owned(),
                client: None,
                event_id: "evt-github-1".to_owned(),
                session_id: None,
                workspace_id,
                observed_at_ms: now_ms,
                expires_at_ms: now_ms + 60_000,
                content: "PR merged".to_owned(),
                title: None,
                correlation_key: None,
                reply_channel: "github".to_owned(),
                reply_destination: "pr-1".to_owned(),
                attachments: Vec::new(),
                model: None,
                reasoning_effort: None,
                voice: false,
                client_location: None,
            },
            ClientChannel::Webhook,
        ),
    ];

    for (label, envelope, expected_channel) in cases {
        let receipt = bridge
            .submit_external_event(envelope)
            .unwrap_or_else(|err| panic!("{label} 入站失败：{err:?}"));
        let tick = host.primary_turn_tick(4).expect("执行 primary_turn_tick");
        assert!(tick.understood >= 1, "{label} 应被执行");
        let requests = executor.captured.lock().expect("读取捕获请求");
        let executed = requests
            .iter()
            .rev()
            .find(|req| {
                req.transport_context
                    .as_ref()
                    .and_then(|ctx| ctx.get("interactionId"))
                    .and_then(serde_json::Value::as_str)
                    == Some(receipt.interaction_id.as_str())
            })
            .unwrap_or_else(|| panic!("{label} 必须捕获到对应 ProviderTurnRequest"));

        let resolved_channel = client_channel_of(executed.transport_context.as_ref());
        assert_eq!(
            resolved_channel, expected_channel,
            "{label} 的解析渠道与期望不符：transportContext={:?}",
            executed.transport_context
        );
        drop(requests);

        let captured_ua = send_and_capture_user_agent(resolved_channel);
        assert_eq!(
            captured_ua,
            user_agent(expected_channel),
            "{label} 的上游抓包 User-Agent 不符"
        );
    }
}
