//! 阿里百炼双向流式识别单元测试：双工参数、连续多句递增句序号与事件解析。

use std::collections::VecDeque;
use std::time::Duration;

use axon_voice_bridge::HostTransport;
use axon_voice_bridge::axon_voice_protocol::{Control, Frame, UtteranceEnd};
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;

use super::*;

#[test]
fn dashscope_asr_run_task_and_finish_task_payloads_match_duplex_protocol() {
    let run: serde_json::Value = serde_json::from_str(&run_task_payload(
        "t-1",
        "paraformer-realtime-v2",
        "zh",
        1_100,
        Some("vocab-123"),
    ))
    .expect("合法 JSON");
    assert_eq!(run["header"]["action"], "run-task");
    assert_eq!(run["header"]["task_id"], "t-1");
    assert_eq!(run["header"]["streaming"], "duplex");
    assert_eq!(run["payload"]["model"], "paraformer-realtime-v2");
    assert_eq!(run["payload"]["parameters"]["sample_rate"], 16_000);
    assert_eq!(
        run["payload"]["parameters"]["language_hints"],
        serde_json::json!(["zh", "en"])
    );
    assert_eq!(
        run["payload"]["parameters"]["semantic_punctuation_enabled"],
        false
    );
    assert_eq!(
        run["payload"]["parameters"]["disfluency_removal_enabled"],
        true
    );
    assert_eq!(run["payload"]["parameters"]["max_sentence_silence"], 1_100);
    assert_eq!(run["payload"]["parameters"]["vocabulary_id"], "vocab-123");

    for zh_variant in ["zh-CN", "zh_CN"] {
        let variant: serde_json::Value = serde_json::from_str(&run_task_payload(
            "t-var",
            "paraformer-realtime-v2",
            zh_variant,
            1_100,
            None,
        ))
        .expect("合法 JSON");
        assert_eq!(
            variant["payload"]["parameters"]["language_hints"],
            serde_json::json!(["zh", "en"]),
            "{zh_variant} 应启用中英双语提示"
        );
    }

    let finish: serde_json::Value =
        serde_json::from_str(&finish_task_payload("t-1")).expect("合法 JSON");
    assert_eq!(finish["header"]["action"], "finish-task");
    assert_eq!(finish["header"]["task_id"], "t-1");
    assert_eq!(finish["header"]["streaming"], "duplex");
}

#[test]
fn dashscope_asr_decodes_partial_final_and_failure_events() {
    assert_eq!(
        parse_server_event(r#"{"header":{"event":"task-started"}}"#),
        ServerEvent::TaskStarted
    );
    assert_eq!(
        parse_server_event(
            r#"{"header":{"event":"result-generated"},"payload":{"output":{"sentence":{"text":"你好","sentence_end":false,"begin_time":100,"end_time":300}}}}"#
        ),
        ServerEvent::Sentence {
            text: "你好".to_owned(),
            is_final: false,
            begin_ms: 100,
            end_ms: 300,
        }
    );
    assert_eq!(
        parse_server_event(
            r#"{"header":{"event":"result-generated"},"payload":{"output":{"sentence":{"text":"你好世界","sentence_end":true,"begin_time":100,"end_time":900}}}}"#
        ),
        ServerEvent::Sentence {
            text: "你好世界".to_owned(),
            is_final: true,
            begin_ms: 100,
            end_ms: 900,
        }
    );
    assert_eq!(
        parse_server_event(
            r#"{"header":{"event":"task-failed","error_code":"InvalidApiKey","error_message":"invalid key"}}"#
        ),
        ServerEvent::TaskFailed("asr_InvalidApiKey".to_owned())
    );
}

#[test]
fn dashscope_asr_handshake_attaches_bearer_authorization() {
    let req = build_handshake_request(DEFAULT_DASHSCOPE_ASR_ENDPOINT, "secret-token")
        .expect("构造握手请求成功");
    assert_eq!(
        req.headers()
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok()),
        Some("bearer secret-token")
    );
}

#[test]
fn continuous_sentences_advance_utterance_seq_monotonically() {
    let mut transport = DashscopeAsrTransport {
        runtime: tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
        config: DashscopeAsrConfig::new("", "k", "paraformer-realtime-v2", "zh"),
        socket: None,
        task_id: None,
        pending: VecDeque::new(),
        next_utterance_seq: 1,
        pending_stop_seq: None,
        language: "zh".to_owned(),
        last_partial: String::new(),
        has_uncommitted_audio: true,
        emitted_final_for_utterance: false,
        request_open: true,
        closed: false,
    };

    transport.ingest_event(ServerEvent::Sentence {
        text: "你好".to_owned(),
        is_final: false,
        begin_ms: 10,
        end_ms: 80,
    });
    assert!(matches!(
        transport.recv(Duration::from_millis(10)),
        Ok(Frame::Control(Control::Partial(p))) if p.utterance_seq == 1 && p.text == "你好"
    ));

    // 第 1 句自然判停 -> seq = 1
    transport.ingest_event(ServerEvent::Sentence {
        text: "你好。".to_owned(),
        is_final: true,
        begin_ms: 10,
        end_ms: 400,
    });
    assert!(matches!(
        transport.recv(Duration::from_millis(10)),
        Ok(Frame::Control(Control::Final(f))) if f.utterance_seq == 1 && f.text == "你好。"
    ));

    // 第 2 句自然判停 -> seq = 2（不得停留在 0）
    transport.ingest_event(ServerEvent::Sentence {
        text: "帮我查看日志。".to_owned(),
        is_final: true,
        begin_ms: 500,
        end_ms: 1200,
    });
    assert!(matches!(
        transport.recv(Duration::from_millis(10)),
        Ok(Frame::Control(Control::Final(f))) if f.utterance_seq == 2 && f.text == "帮我查看日志。"
    ));

    // 显式 UtteranceEnd(5) 沿用 5 并推动下一句到 6
    transport.request_open = false;
    transport
        .send_control(&Control::UtteranceEnd(UtteranceEnd { utterance_seq: 5 }))
        .unwrap();
    transport.ingest_event(ServerEvent::Sentence {
        text: "手停一句。".to_owned(),
        is_final: true,
        begin_ms: 1300,
        end_ms: 1800,
    });
    assert!(matches!(
        transport.recv(Duration::from_millis(10)),
        Ok(Frame::Control(Control::Final(f))) if f.utterance_seq == 5
    ));
    assert_eq!(transport.next_utterance_seq, 6);
}
