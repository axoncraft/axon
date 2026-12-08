//! 语音双脑换窗压缩与预热闭环测试：覆盖 `compact_context` 摘要接续、指标统计、
//! 主会话委派隔离与 `start` 阶段前脑连接预热。

use super::VoiceTimeouts;
use super::gateway_voice_worker::{BoxedTransport, HostLauncher};
use super::test_support::{RecordingIngress, TEST_AUTH_TOKEN, TestServer};
use super::voice_front_brain::{
    FrontBrainRequest, FrontBrainToolCall, FrontBrainTurnOutput, TOOL_COMPACT_CONTEXT,
    TOOL_HANDOFF_TO_AGENT, TOOL_QUERY_HANDOFF, VoiceFrontBrain, VoiceSessionControl,
};
use axon_voice_bridge::axon_voice_protocol::{
    AudioEnd, Control, Final, Frame, Heartbeat, Warm, decode_frame,
};
use axon_voice_bridge::{HostTransport, TransportError};
use futures_util::{SinkExt, StreamExt};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct StubHost {
    next_seq: AtomicU32,
    reply_tx: std::sync::mpsc::Sender<Frame>,
    replies: std::sync::mpsc::Receiver<Frame>,
    spoken_texts: Option<Arc<Mutex<Vec<String>>>>,
    spoken_styles: Option<Arc<Mutex<Vec<Option<String>>>>>,
}

impl StubHost {
    fn reply(&self, frame: Frame) {
        let _ = self.reply_tx.send(frame);
    }
}

impl HostTransport for StubHost {
    fn send_control(&mut self, control: &Control) -> Result<(), TransportError> {
        match control {
            Control::Warmup(_) => self.reply(Frame::Control(Control::Warm(Warm {
                family: "asr".to_owned(),
                model: "demo".to_owned(),
                rtf_p50: 0.2,
                rss_kb: 0,
            }))),
            Control::SessionStart(_) => self.reply(Frame::Control(Control::Heartbeat(Heartbeat {
                pid: 1,
                rss_kb: 0,
                model_state: "warm".to_owned(),
                queue_in: 0,
                queue_out: 0,
            }))),
            Control::Speak(speak) => {
                if let Some(captured) = self.spoken_texts.as_ref() {
                    captured.lock().unwrap().push(speak.text.clone());
                }
                if let Some(styles) = self.spoken_styles.as_ref() {
                    styles.lock().unwrap().push(speak.style.clone());
                }
                self.reply(Frame::AudioOut {
                    epoch: speak.epoch,
                    seq: speak.seq,
                    audio: vec![0x11, 0x22, 0x33, 0x44],
                });
            }
            Control::SpeakFinish(finish) => {
                self.reply(Frame::Control(Control::AudioEnd(AudioEnd {
                    epoch: finish.epoch,
                })));
            }
            Control::Close => self.reply(Frame::Control(Control::Closed)),
            _ => {}
        }
        Ok(())
    }

    fn send_bytes(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        let frame =
            decode_frame(bytes).map_err(|error| TransportError::Write(error.to_string()))?;
        if matches!(frame, Frame::AudioIn(_)) {
            let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
            self.reply(Frame::Control(Control::Final(Final {
                utterance_seq: seq,
                text: format!("轮次-{seq}"),
                start_ms: 0,
                end_ms: 10,
                finalize_ms: 20,
            })));
        }
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Frame, TransportError> {
        self.replies
            .recv_timeout(timeout)
            .map_err(|error| match error {
                std::sync::mpsc::RecvTimeoutError::Timeout => TransportError::Timeout,
                std::sync::mpsc::RecvTimeoutError::Disconnected => TransportError::Closed,
            })
    }

    fn heartbeat_ok(&self, _now: Instant) -> bool {
        true
    }
    fn alive(&mut self) -> bool {
        true
    }
    fn terminate(&mut self) -> Option<i32> {
        None
    }
    fn shutdown(&mut self) {
        self.reply(Frame::Control(Control::Closed));
    }
}

fn stub_host() -> HostLauncher {
    Arc::new(|| {
        let (reply_tx, replies) = std::sync::mpsc::channel();
        Ok(Box::new(StubHost {
            next_seq: AtomicU32::new(1),
            reply_tx,
            replies,
            spoken_texts: None,
            spoken_styles: None,
        }) as BoxedTransport)
    })
}

fn stub_host_recording_speaks(spoken_texts: Arc<Mutex<Vec<String>>>) -> HostLauncher {
    Arc::new(move || {
        let (reply_tx, replies) = std::sync::mpsc::channel();
        Ok(Box::new(StubHost {
            next_seq: AtomicU32::new(1),
            reply_tx,
            replies,
            spoken_texts: Some(Arc::clone(&spoken_texts)),
            spoken_styles: None,
        }) as BoxedTransport)
    })
}

fn stub_host_recording_speaks_and_styles(
    spoken_texts: Arc<Mutex<Vec<String>>>,
    spoken_styles: Arc<Mutex<Vec<Option<String>>>>,
) -> HostLauncher {
    Arc::new(move || {
        let (reply_tx, replies) = std::sync::mpsc::channel();
        Ok(Box::new(StubHost {
            next_seq: AtomicU32::new(1),
            reply_tx,
            replies,
            spoken_texts: Some(Arc::clone(&spoken_texts)),
            spoken_styles: Some(Arc::clone(&spoken_styles)),
        }) as BoxedTransport)
    })
}

struct RolloverFrontBrain {
    actions: Mutex<VecDeque<(Vec<&'static str>, Vec<FrontBrainToolCall>)>>,
    captured: Mutex<Vec<FrontBrainRequest>>,
    prewarm_personas: Mutex<Vec<String>>,
}

impl RolloverFrontBrain {
    fn new(actions: Vec<(Vec<&'static str>, Vec<FrontBrainToolCall>)>) -> Arc<Self> {
        Arc::new(Self {
            actions: Mutex::new(VecDeque::from(actions)),
            captured: Mutex::new(Vec::new()),
            prewarm_personas: Mutex::new(Vec::new()),
        })
    }
}

impl VoiceFrontBrain for RolloverFrontBrain {
    fn is_available(&self) -> bool {
        true
    }

    fn prewarm(&self, persona_instructions: &str, _tone_tags: &[String]) {
        self.prewarm_personas
            .lock()
            .unwrap()
            .push(persona_instructions.to_owned());
    }

    fn stream_turn(
        &self,
        request: FrontBrainRequest,
        mut on_delta: Box<dyn FnMut(&str) + Send>,
    ) -> Result<FrontBrainTurnOutput, String> {
        self.captured.lock().unwrap().push(request);
        let (deltas, tool_calls) = self
            .actions
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or((vec!["好的。"], Vec::new()));
        let mut spoken = String::new();
        for d in deltas {
            spoken.push_str(d);
            on_delta(d);
        }
        Ok(FrontBrainTurnOutput {
            spoken_text: spoken,
            tool_calls,
            model_used: "front-mini".to_owned(),
            ttft_ms: Some(12),
        })
    }
}

#[derive(Default)]
struct NoopControl {
    cancelled: AtomicU32,
}

impl VoiceSessionControl for NoopControl {
    fn cancel_active_turn(&self, _session_id: &str) -> Result<bool, String> {
        self.cancelled.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    fn answer_question(
        &self,
        _session_id: &str,
        _call_id: Option<&str>,
        _answer_text: &str,
    ) -> Result<String, String> {
        Ok("call-1".to_owned())
    }
}

fn timeouts() -> VoiceTimeouts {
    VoiceTimeouts {
        idle: Duration::from_secs(30),
        session: Duration::from_secs(30),
        warmup: Duration::from_secs(5),
        drained: Duration::from_millis(400),
    }
}

async fn next_json(socket: &mut Socket) -> serde_json::Value {
    loop {
        match tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("等待 WS 帧超时")
            .expect("WS 连接结束")
            .expect("WS 帧错误")
        {
            Message::Text(text) => return serde_json::from_str(&text).expect("合法 JSON"),
            Message::Binary(_) | Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("unexpected ws message: {other:?}"),
        }
    }
}

async fn connect_start_mode(server: &TestServer, ws_id: &str, submit: bool) -> Socket {
    let url = format!(
        "ws://{}/api/v1/voice?api_token={TEST_AUTH_TOKEN}",
        server.address
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("WS 握手成功");
    loop {
        if next_json(&mut socket).await["type"] == "ready" {
            break;
        }
    }
    let start = serde_json::json!({
        "type": "start",
        "protocolVersion": 1,
        "clientSessionId": "c-rollover",
        "workspaceId": ws_id,
        "replyDestination": "desktop",
        "sessionId": "01J8XQ7K3M4N5P6Q7R8S9T0V1W",
        "mode": "full_duplex",
        "lang": "zh",
        "tts": submit,
        "submit": submit,
    });
    socket
        .send(Message::Text(start.to_string().into()))
        .await
        .expect("发送 start");
    loop {
        let frame = next_json(&mut socket).await;
        if frame["type"] == "state" && frame["phase"] == "listening" {
            return socket;
        }
    }
}

async fn connect_start(server: &TestServer, ws_id: &str) -> Socket {
    connect_start_mode(server, ws_id, true).await
}

async fn send_audio(socket: &mut Socket) {
    socket
        .send(Message::Binary(vec![0x01, 0, 0, 0, 0].into()))
        .await
        .expect("发送音频");
}

async fn drain_turn(socket: &mut Socket) {
    loop {
        let frame = next_json(socket).await;
        if frame["type"] == "stopAudio" {
            let drained = serde_json::json!({ "type": "playbackDrained", "epoch": frame["epoch"] });
            socket
                .send(Message::Text(drained.to_string().into()))
                .await
                .expect("发送 playbackDrained");
            continue;
        }
        if frame["type"] == "state" && frame["phase"] == "listening" {
            return;
        }
    }
}

fn http_get_voice_status(address: SocketAddr) -> serde_json::Value {
    let mut stream = TcpStream::connect(address).expect("连接测试 HTTP 服务");
    let req = format!(
        "GET /api/v1/voice/status HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {TEST_AUTH_TOKEN}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).expect("发送状态查询");
    let mut raw = String::new();
    stream.read_to_string(&mut raw).expect("读取状态响应");
    let (_, body) = raw.split_once("\r\n\r\n").expect("HTTP 响应分隔符");
    serde_json::from_str(body).expect("状态 JSON")
}

#[tokio::test]
async fn compact_context_rolls_over_history_preserves_handoff_and_prewarms_on_start() {
    let ingress = RecordingIngress::idle();
    let control = Arc::new(NoopControl::default());
    let front_brain = RolloverFrontBrain::new(vec![
        (
            vec!["已转交主会话异步处理。"],
            vec![FrontBrainToolCall {
                id: "call-1".to_owned(),
                name: TOOL_HANDOFF_TO_AGENT.to_owned(),
                arguments: serde_json::json!({ "instruction": "运行回归测试" }),
            }],
        ),
        (
            vec!["好的，我先把前面要点收口整理好。"],
            vec![FrontBrainToolCall {
                id: "call-2".to_owned(),
                name: TOOL_COMPACT_CONTEXT.to_owned(),
                arguments: serde_json::json!({
                    "summary": "用户偏好简短中文结论，当前正在等回归测试完成。"
                }),
            }],
        ),
        (vec!["继续吧，后台测试还在跑。"], Vec::new()),
    ]);
    let (server, _) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        timeouts(),
        stub_host(),
        Some(Arc::clone(&front_brain) as Arc<dyn VoiceFrontBrain>),
        Some(Arc::clone(&control) as Arc<dyn VoiceSessionControl>),
    );

    let mut socket = connect_start(&server, "ws-rollover").await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(front_brain.prewarm_personas.lock().unwrap().len(), 1);

    for _ in 0..3 {
        send_audio(&mut socket).await;
        drain_turn(&mut socket).await;
    }

    let captured = front_brain.captured.lock().unwrap();
    assert_eq!(captured.len(), 3);
    assert!(captured[0].checkpoint.is_none());
    assert_eq!(captured[1].history.len(), 2);
    assert_eq!(
        captured[2].checkpoint.as_deref(),
        Some("用户偏好简短中文结论，当前正在等回归测试完成。")
    );
    assert!(
        captured[2].history.is_empty(),
        "调用 compact_context 后新窗口应清空旧轮次、仅保留摘要"
    );
    for item in captured.iter() {
        assert_eq!(item.session_id, "01J8XQ7K3M4N5P6Q7R8S9T0V1W");
    }
    let submitted = ingress.submitted();
    assert_eq!(submitted.len(), 1);
    assert_eq!(
        submitted[0].session_id.as_ref().map(|sid| sid.as_str()),
        Some("01J8XQ7K3M4N5P6Q7R8S9T0V1W")
    );
    assert_eq!(control.cancelled.load(Ordering::Relaxed), 0);

    let status = http_get_voice_status(server.address);
    assert_eq!(status["metrics"]["frontBrainPrewarms"], 1);
    assert_eq!(status["metrics"]["frontBrainCompactions"], 1);
}

#[tokio::test]
async fn query_handoff_must_speak_even_after_front_brain_already_spoke() {
    let ingress = RecordingIngress::idle();
    let control = Arc::new(NoopControl::default());
    let spoken = Arc::new(Mutex::new(Vec::new()));
    let front_brain = RolloverFrontBrain::new(vec![(
        vec!["好，我看看。"],
        vec![FrontBrainToolCall {
            id: "call-q".to_owned(),
            name: TOOL_QUERY_HANDOFF.to_owned(),
            arguments: serde_json::json!({}),
        }],
    )]);
    let (server, _) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        timeouts(),
        stub_host_recording_speaks(Arc::clone(&spoken)),
        Some(Arc::clone(&front_brain) as Arc<dyn VoiceFrontBrain>),
        Some(Arc::clone(&control) as Arc<dyn VoiceSessionControl>),
    );

    let mut socket = connect_start(&server, "ws-must-speak").await;
    send_audio(&mut socket).await;
    drain_turn(&mut socket).await;

    let texts = spoken.lock().unwrap().join(" ");
    assert!(
        texts.contains("好，我看看"),
        "前脑先说出的增量应送达 TTS：{texts}"
    );
    assert!(
        texts.contains("目前没有正在处理中的事项"),
        "P0-11: query_handoff 的 MustSpeak 结果即使用户已听到前导文本也不得被吞掉：{texts}"
    );
}

enum RuntimeFaultMode {
    EmitInsideTokioRuntime(Vec<&'static str>),
    PanicInStream,
}

struct RuntimeFaultFrontBrain {
    mode: RuntimeFaultMode,
}

impl VoiceFrontBrain for RuntimeFaultFrontBrain {
    fn is_available(&self) -> bool {
        true
    }

    fn stream_turn(
        &self,
        _request: FrontBrainRequest,
        mut on_delta: Box<dyn FnMut(&str) + Send>,
    ) -> Result<FrontBrainTurnOutput, String> {
        match &self.mode {
            RuntimeFaultMode::EmitInsideTokioRuntime(deltas) => {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("创建单线程 Tokio runtime");
                let mut spoken = String::new();
                rt.block_on(async {
                    for delta in deltas {
                        spoken.push_str(delta);
                        on_delta(delta);
                    }
                });
                Ok(FrontBrainTurnOutput {
                    spoken_text: spoken,
                    tool_calls: Vec::new(),
                    model_used: "front-mini".to_owned(),
                    ttft_ms: Some(12),
                })
            }
            RuntimeFaultMode::PanicInStream => panic!("模拟前脑线程意外崩溃"),
        }
    }
}

#[tokio::test]
async fn front_brain_delta_emitted_inside_tokio_runtime_does_not_panic() {
    let ingress = RecordingIngress::idle();
    let front_brain = Arc::new(RuntimeFaultFrontBrain {
        mode: RuntimeFaultMode::EmitInsideTokioRuntime(vec!["先生安好。", "我在。"]),
    });
    let spoken = Arc::new(Mutex::new(Vec::new()));
    let (server, _) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        timeouts(),
        stub_host_recording_speaks(Arc::clone(&spoken)),
        Some(front_brain as Arc<dyn VoiceFrontBrain>),
        None,
    );

    let mut socket = connect_start(&server, "ws-tokio-cb").await;
    send_audio(&mut socket).await;
    drain_turn(&mut socket).await;

    assert_eq!(spoken.lock().unwrap().join(""), "先生安好。我在。");
    assert_eq!(ingress.front_completed().len(), 1);
    assert_eq!(ingress.front_completed()[0].1, "先生安好。我在。");
}

#[tokio::test]
async fn front_brain_panic_is_caught_and_recovers_with_apology() {
    let ingress = RecordingIngress::idle();
    let front_brain = Arc::new(RuntimeFaultFrontBrain {
        mode: RuntimeFaultMode::PanicInStream,
    });
    let (server, _) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        timeouts(),
        stub_host(),
        Some(front_brain as Arc<dyn VoiceFrontBrain>),
        None,
    );

    let mut socket = connect_start(&server, "ws-panic-recover").await;
    send_audio(&mut socket).await;
    drain_turn(&mut socket).await;

    assert_eq!(ingress.front_completed().len(), 1);
    assert!(ingress.front_completed()[0].1.contains("抱歉"));
}

#[tokio::test]
async fn unspeakable_front_brain_reply_still_speaks_a_short_notice() {
    let ingress = RecordingIngress::idle();
    let front_brain = Arc::new(RuntimeFaultFrontBrain {
        mode: RuntimeFaultMode::EmitInsideTokioRuntime(vec!["- [ ]"]),
    });
    let spoken = Arc::new(Mutex::new(Vec::new()));
    let (server, _) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        timeouts(),
        stub_host_recording_speaks(Arc::clone(&spoken)),
        Some(front_brain as Arc<dyn VoiceFrontBrain>),
        None,
    );

    let mut socket = connect_start(&server, "ws-unspeakable-reply").await;
    send_audio(&mut socket).await;
    drain_turn(&mut socket).await;

    let texts = spoken.lock().unwrap().join(" ");
    assert!(
        texts.contains("已显示在会话中"),
        "不可朗读正文必须给出可听见的收口提示：{texts}"
    );
    assert_eq!(ingress.front_completed().len(), 1);
}

#[tokio::test]
async fn front_brain_tone_header_is_stripped_and_forwarded_as_tts_style() {
    let ingress = RecordingIngress::idle();
    let front_brain = Arc::new(RuntimeFaultFrontBrain {
        mode: RuntimeFaultMode::EmitInsideTokioRuntime(vec![
            "[to",
            "ne:cheerful]",
            "太好了，",
            "全部通过！",
        ]),
    });
    let spoken = Arc::new(Mutex::new(Vec::new()));
    let styles = Arc::new(Mutex::new(Vec::new()));
    let (server, _) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        timeouts(),
        stub_host_recording_speaks_and_styles(Arc::clone(&spoken), Arc::clone(&styles)),
        Some(front_brain as Arc<dyn VoiceFrontBrain>),
        None,
    );

    let mut socket = connect_start(&server, "ws-tone-style").await;
    send_audio(&mut socket).await;
    drain_turn(&mut socket).await;

    let spoken_joined = spoken.lock().unwrap().join("");
    assert_eq!(spoken_joined, "太好了，全部通过！");
    assert!(!spoken_joined.contains("[tone"));

    let completed = ingress.front_completed();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].1, "太好了，全部通过！");

    let captured_styles = styles.lock().unwrap();
    assert!(!captured_styles.is_empty());
    assert!(
        captured_styles
            .iter()
            .all(|style| style.as_deref().is_some_and(|s| s.contains("轻快愉悦"))),
        "情绪头应映射为轻快语气并透传至全部朗读句：{captured_styles:?}"
    );
}

struct CorrectingFrontBrain {
    captured_correction: Mutex<Vec<crate::infrastructure::gateway_http::AsrCorrectionRequest>>,
    captured_terms: Mutex<Vec<Vec<String>>>,
}

impl VoiceFrontBrain for CorrectingFrontBrain {
    fn is_available(&self) -> bool {
        true
    }

    fn correct_asr_transcript(
        &self,
        request: crate::infrastructure::gateway_http::AsrCorrectionRequest,
    ) -> Option<String> {
        self.captured_correction.lock().unwrap().push(request);
        Some("帮我看下 Axon 的 Cargo 配置".to_owned())
    }

    fn stream_turn(
        &self,
        request: FrontBrainRequest,
        mut on_delta: Box<dyn FnMut(&str) + Send>,
    ) -> Result<FrontBrainTurnOutput, String> {
        self.captured_terms
            .lock()
            .unwrap()
            .push(request.workspace_terms);
        on_delta("好的，我看看。");
        Ok(FrontBrainTurnOutput {
            spoken_text: "好的，我看看。".to_owned(),
            tool_calls: Vec::new(),
            model_used: "front-mini".to_owned(),
            ttft_ms: Some(8),
        })
    }
}

#[tokio::test]
async fn dual_brain_skips_serial_correction_while_dictation_runs_it() {
    let ingress = RecordingIngress::idle();
    let front_brain = Arc::new(CorrectingFrontBrain {
        captured_correction: Mutex::new(Vec::new()),
        captured_terms: Mutex::new(Vec::new()),
    });
    let (server, _) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        timeouts(),
        stub_host(),
        Some(Arc::clone(&front_brain) as Arc<dyn VoiceFrontBrain>),
        None,
    );

    // 1. 双脑对话（submit=true 且前脑可用）：跳过前置串行纠错，直接将 workspace_terms 传给前脑。
    let mut socket = connect_start(&server, "ws-asr-correct").await;
    send_audio(&mut socket).await;
    let mut final_text = String::new();
    loop {
        let frame = next_json(&mut socket).await;
        if frame["type"] == "final" {
            final_text = frame["text"].as_str().unwrap_or_default().to_owned();
        } else if frame["type"] == "stopAudio" {
            let drained = serde_json::json!({ "type": "playbackDrained", "epoch": frame["epoch"] });
            socket
                .send(Message::Text(drained.to_string().into()))
                .await
                .unwrap();
        } else if frame["type"] == "state" && frame["phase"] == "listening" {
            break;
        }
    }
    assert_eq!(final_text, "轮次-1");
    assert_eq!(front_brain.captured_correction.lock().unwrap().len(), 0);
    {
        let terms = front_brain.captured_terms.lock().unwrap();
        assert!(!terms[0].is_empty(), "应向语音前脑注入内置/工作区术语");
        assert!(terms[0].iter().any(|t| t == "Axon"));
    }
    let _ = socket.close(None).await;

    // 2. 听写模式（submit=false）：走前置轻量纠错。
    let mut dictation = connect_start_mode(&server, "ws-asr-dictate", false).await;
    send_audio(&mut dictation).await;
    let mut dictated_final = String::new();
    loop {
        let frame = next_json(&mut dictation).await;
        if frame["type"] == "final" {
            dictated_final = frame["text"].as_str().unwrap_or_default().to_owned();
        } else if frame["type"] == "state" && frame["phase"] == "listening" {
            break;
        }
    }
    assert_eq!(dictated_final, "帮我看下 Axon 的 Cargo 配置");
    assert_eq!(front_brain.captured_correction.lock().unwrap().len(), 1);
}
