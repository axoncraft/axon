//! 语音前脑适配器运行时单测：连接预热、可用性探测、口语作答映射与流式补发收口。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

use axon_domain::UserQuestionOption;

use super::tests::sample_config_with_protocol;
use super::*;

#[test]
fn prewarm_sends_head_with_auth_respects_cooldown_and_resets_on_reload() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 1024];
            let mut req = Vec::new();
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            stream
                .write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            tx.send(String::from_utf8_lossy(&req).into_owned()).unwrap();
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let cfg = sample_config_with_protocol("openai-chatcompletions", format!("http://{addr}/v1"));
    std::fs::write(&cfg_path, toml::to_string(&cfg).unwrap()).unwrap();

    let brain = CliVoiceFrontBrain::new(cfg_path, cfg);
    brain.prewarm("简练科技助手", &[]);
    brain.prewarm("简练科技助手", &[]);

    let first = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert!(first.starts_with("HEAD /v1/chat/completions HTTP/1.1"));
    assert!(
        first
            .to_ascii_lowercase()
            .contains("authorization: bearer test-key")
    );
    assert!(rx.try_recv().is_err(), "冷却期内不得发送第二次预热请求");

    brain.reload();
    brain.prewarm("简练科技助手", &[]);
    let second = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert!(second.starts_with("HEAD /v1/chat/completions HTTP/1.1"));
    server.join().unwrap();
}

#[test]
fn spoken_answer_maps_matching_option_or_custom_text() {
    let questions = vec![UserQuestionItem {
        id: "q1".to_owned(),
        question: "是否继续?".to_owned(),
        header: None,
        detail: None,
        options: vec![
            UserQuestionOption {
                label: "确认覆盖".to_owned(),
                description: None,
            },
            UserQuestionOption {
                label: "取消".to_owned(),
                description: None,
            },
        ],
        multi_select: false,
    }];
    let matched = map_spoken_answer_to_items(&questions, "确认覆盖").expect("matched");
    assert_eq!(matched[0].selected, vec!["确认覆盖".to_owned()]);
    assert_eq!(matched[0].custom, None);

    let custom = map_spoken_answer_to_items(&questions, "先保留备份再继续").expect("custom");
    assert!(custom[0].selected.is_empty());
    assert_eq!(custom[0].custom.as_deref(), Some("先保留备份再继续"));
}

#[test]
fn is_available_requires_supported_protocol_and_credentials_except_loopback() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");

    // 1. 不受支持的协议（如 dashscope 文本模型）即使校验通过也不可用作前脑。
    let unsupported =
        sample_config_with_protocol("dashscope", "https://dashscope.aliyuncs.com/v1".to_owned());
    let brain_unsupported = CliVoiceFrontBrain::new(cfg_path.clone(), unsupported);
    assert!(!brain_unsupported.is_available());

    // 2. 非回环地址缺失凭据时不可用。
    let mut no_cred = sample_config_with_protocol("openai", "https://api.openai.com/v1".to_owned());
    no_cred.providers[0].api_key = None;
    no_cred.providers[0].api_key_env = None;
    assert!(!CliVoiceFrontBrain::new(cfg_path.clone(), no_cred).is_available());

    // 3. 本地回环地址免密可用。
    let mut loopback = sample_config_with_protocol(
        "openai-chatcompletions",
        "http://127.0.0.1:11434/v1".to_owned(),
    );
    loopback.providers[0].api_key = None;
    loopback.providers[0].api_key_env = None;
    assert!(CliVoiceFrontBrain::new(cfg_path.clone(), loopback).is_available());

    // 4. 远端有有效凭据且协议支持时可用。
    let valid = sample_config_with_protocol("openai", "https://api.openai.com/v1".to_owned());
    assert!(CliVoiceFrontBrain::new(cfg_path, valid).is_available());
}

#[test]
fn spoken_answer_guards_multi_question_negation_and_cross_session_lookup() {
    use axon_domain::{UserQuestionRecord, UserQuestionState};
    use axon_session::{SqliteRuntimeStore, UserQuestionStore};

    // 1. 否定词与多问拒签防护
    let yes_no = vec![UserQuestionItem {
        id: "q1".to_owned(),
        question: "是否继续?".to_owned(),
        header: None,
        detail: None,
        options: vec![
            UserQuestionOption {
                label: "是".to_owned(),
                description: None,
            },
            UserQuestionOption {
                label: "继续".to_owned(),
                description: None,
            },
            UserQuestionOption {
                label: "方案B".to_owned(),
                description: None,
            },
        ],
        multi_select: false,
    }];
    let negated_yes = map_spoken_answer_to_items(&yes_no, "不是").expect("不应报错");
    assert!(
        negated_yes[0].selected.is_empty(),
        "「不是」绝不可误选「是」"
    );
    assert_eq!(negated_yes[0].custom.as_deref(), Some("不是"));

    let negated_cont = map_spoken_answer_to_items(&yes_no, "不要继续").expect("不应报错");
    assert!(
        negated_cont[0].selected.is_empty(),
        "「不要继续」绝不可误选「继续」"
    );

    let chosen_b = map_spoken_answer_to_items(&yes_no, "我选方案B").expect("应当命中");
    assert_eq!(chosen_b[0].selected, vec!["方案B".to_owned()]);

    let multi = vec![yes_no[0].clone(), yes_no[0].clone()];
    let err = map_spoken_answer_to_items(&multi, "方案B").unwrap_err();
    assert!(err.contains("2 个子问题"), "多问卡片必须拒签并返回明确提示");

    // 2. 跨会话 callId 与已结算提问隔离（使用真实 SqliteRuntimeStore）
    let store = SqliteRuntimeStore::from_root(axon_test_support::test_temp_root());
    store
        .insert_question(&UserQuestionRecord {
            question_id: "uq-other".to_owned(),
            idempotency_key: "idem-other".to_owned(),
            session_id: "secret-other-session".to_owned(),
            interaction_id: "int-other".to_owned(),
            turn_id: "turn-other".to_owned(),
            tool_call_id: "call-other".to_owned(),
            questions_json: "[]".to_owned(),
            handoff_text: None,
            state: UserQuestionState::Pending,
            deadline_at_ms: 99_999,
            answer_json: None,
            answered_at_ms: None,
            answered_channel: None,
            delivered: false,
            delivery_mode: None,
            created_at_ms: 1_000,
            expires_at_ms: 86_400_000,
        })
        .unwrap();
    store
        .insert_question(&UserQuestionRecord {
            question_id: "uq-done".to_owned(),
            idempotency_key: "idem-done".to_owned(),
            session_id: "sess-current".to_owned(),
            interaction_id: "int-done".to_owned(),
            turn_id: "turn-done".to_owned(),
            tool_call_id: "call-done".to_owned(),
            questions_json: "[]".to_owned(),
            handoff_text: None,
            state: UserQuestionState::Answered,
            deadline_at_ms: 99_999,
            answer_json: Some("[]".to_owned()),
            answered_at_ms: Some(123),
            answered_channel: None,
            delivered: false,
            delivery_mode: None,
            created_at_ms: 1_000,
            expires_at_ms: 86_400_000,
        })
        .unwrap();

    let cross_err =
        resolve_target_question(&store, "sess-current", Some("call-other")).unwrap_err();
    assert!(
        !cross_err.contains("secret-other-session"),
        "跨会话拒绝时绝不可泄露他会话 ID：{cross_err}"
    );
    let settled_err =
        resolve_target_question(&store, "sess-current", Some("call-done")).unwrap_err();
    assert!(settled_err.contains("已结束"), "已结算提问不得重复作答");
}

#[test]
fn prewarm_failure_does_not_lock_cooldown() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_addr = listener.local_addr().unwrap();
    drop(listener);

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let cfg =
        sample_config_with_protocol("openai-chatcompletions", format!("https://{dead_addr}/v1"));
    std::fs::write(&cfg_path, toml::to_string(&cfg).unwrap()).unwrap();

    let brain = CliVoiceFrontBrain::new(cfg_path, cfg);
    brain.prewarm("简练科技助手", &[]);
    assert!(
        brain.last_prewarm.lock().unwrap().is_none(),
        "预热失败时不得写入冷却时间窗，以免锁死 25 秒重暖"
    );
}

#[test]
fn front_spoken_text_prefers_complete_report_over_partial_stream() {
    assert_eq!(
        select_front_spoken_text(
            "好，我看看。".to_owned(),
            "好，我看看。结果已经完成。".to_owned()
        ),
        "好，我看看。结果已经完成。",
        "完成报告包含流式增量未覆盖的末段时必须采用完整文本"
    );
    assert_eq!(
        select_front_spoken_text("只有流式增量。".to_owned(), "  ".to_owned()),
        "只有流式增量。",
        "报告为空时才回退到流式聚合"
    );
}

#[test]
fn missing_report_tail_is_backfilled_as_a_delta() {
    let mut aggregated = "好，我看看。".to_owned();
    let mut emitted = Vec::new();

    emit_missing_stream_tail(
        &mut aggregated,
        "好，我看看。结果已经完成。",
        &mut |piece| emitted.push(piece.to_owned()),
    );

    assert_eq!(aggregated, "好，我看看。结果已经完成。");
    assert_eq!(
        emitted,
        vec!["结果已经完成。"],
        "报告末段未进入增量时必须补发，确保时间线与 TTS 同步收口"
    );
}

#[test]
fn complete_stream_does_not_repeat_the_report_tail() {
    let mut aggregated = "完整内容。".to_owned();
    let mut emitted = 0usize;

    emit_missing_stream_tail(&mut aggregated, "完整内容。", &mut |_| emitted += 1);

    assert_eq!(emitted, 0, "增量已覆盖完整报告时不得重复朗读");
}
