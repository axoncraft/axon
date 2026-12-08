//! 识别通道的单元用例：协议编解码、序号语义与一次真实链路冒烟。
//!
//! 冒烟用例需要 ARK_KEY 与网络，手动执行：
//! `cargo test -p axon-daemon --lib live_recognition -- --ignored`

use std::time::Duration;

use axon_voice_bridge::HostTransport;
use axon_voice_bridge::axon_voice_protocol::{
    Control, Frame, SessionStart, UtteranceEnd, Warmup, encode_audio_in,
};

use super::super::voice_tts_volc::{
    DEFAULT_TTS_ENDPOINT, DEFAULT_TTS_RESOURCE_ID, DEFAULT_TTS_SPEAKER, VolcTtsConfig, synth_wav,
};
use super::{
    COMPRESSION_GZIP, COMPRESSION_NONE, FLAG_LAST_WITH_SEQ, FLAG_POSITIVE_SEQ, MT_SERVER_ERROR,
    MT_SERVER_RESPONSE, SERIALIZATION_JSON, VolcAsrConfig, audio_frame, gzip, header,
    utterance_span,
};

#[test]
fn config_falls_back_to_chinese() {
    let config = VolcAsrConfig::new("wss://example.invalid/asr", "key", "res", "", "  ");
    assert_eq!(config.language, "zh");
    assert_eq!(config.model, super::DEFAULT_ASR_MODEL, "模型名缺省产品口径");
    let auto = VolcAsrConfig::new("wss://example.invalid/asr", "key", "res", "m", "auto");
    assert_eq!(auto.language, "auto", "auto 要原样保留");
}

#[test]
fn header_carries_protocol_bits() {
    let frame = header(
        MT_SERVER_RESPONSE,
        FLAG_LAST_WITH_SEQ,
        SERIALIZATION_JSON,
        COMPRESSION_GZIP,
    );
    assert_eq!(frame[0], 0x11, "版本 1 + 4 字节头");
    assert_eq!(frame[1], 0x93, "server response + last with seq");
    assert_eq!(frame[2], 0x11, "json + gzip");
    assert_eq!(frame[3], 0x00);
}

#[test]
fn positive_sequence_flag_is_distinct_from_last() {
    assert_ne!(FLAG_POSITIVE_SEQ, FLAG_LAST_WITH_SEQ);
}

#[test]
fn gzip_round_trips() {
    let raw = b"hello";
    let compressed = gzip(raw).expect("压缩应成功");
    assert_ne!(compressed.as_slice(), raw, "压缩后应当变化");
}

#[test]
fn empty_audio_frame_skips_gzip_flag() {
    // 空载荷若仍标 gzip，服务端会解压空 body 失败并整条拒单（asr_45000000）。
    let frame = audio_frame(&[], -3, true).expect("空末帧应能组装");
    assert_eq!(frame[1] & 0x0F, FLAG_LAST_WITH_SEQ, "末帧标志");
    assert_eq!(frame[2] & 0x0F, COMPRESSION_NONE, "空载荷不标 gzip");
    let size = u32::from_be_bytes([frame[8], frame[9], frame[10], frame[11]]);
    assert_eq!(size, 0, "空载荷长度为 0");
    assert_eq!(frame.len(), 12, "头 4 + 序号 4 + 长度 4");

    let frame = audio_frame(&[1u8; 32], 2, false).expect("音频帧应能组装");
    assert_eq!(frame[1] & 0x0F, FLAG_POSITIVE_SEQ, "普通帧标志");
    assert_eq!(frame[2] & 0x0F, COMPRESSION_GZIP, "非空载荷走 gzip");
}

#[test]
fn utterance_span_reads_first_and_last() {
    let value = serde_json::json!({
        "result": {
            "utterances": [
                { "start_time": 120, "end_time": 800 },
                { "start_time": 900, "end_time": 1500 }
            ]
        }
    });
    assert_eq!(utterance_span(&value), (120, 1500));
    assert_eq!(utterance_span(&serde_json::json!({})), (0, 0));
}

#[test]
fn streaming_definite_utterances_increment_sequence_without_closing() {
    let mut transport = super::VolcAsrTransport {
        runtime: tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
        config: VolcAsrConfig::new("wss://example.invalid/asr", "k", "r", "m", "zh"),
        socket: None,
        pending: std::collections::VecDeque::new(),
        next_seq: 2,
        next_utterance_seq: 1,
        pending_stop_seq: None,
        committed_utterances: 0,
        last_partial: String::new(),
        has_uncommitted_audio: true,
        frame_buf: Vec::new(),
        language: "zh".to_owned(),
        hot_words: Vec::new(),
        request_open: true,
        socket_finalized: false,
        closed: false,
    };

    // 第 1 句中间态
    transport.ingest_server_json(
        &serde_json::json!({
            "result": {
                "text": "打开",
                "utterances": [{ "text": "打开", "definite": false }]
            }
        }),
        false,
    );
    assert!(matches!(
        transport.recv(Duration::from_millis(10)),
        Ok(Frame::Control(Control::Partial(p))) if p.utterance_seq == 1 && p.text == "打开"
    ));

    // 第 1 句服务端自动判停定稿，保持 request_open=true 等待下一句
    transport.ingest_server_json(
        &serde_json::json!({
            "result": {
                "text": "打开设置。",
                "utterances": [{ "text": "打开设置。", "definite": true, "start_time": 100, "end_time": 900 }]
            }
        }),
        false,
    );
    assert!(matches!(
        transport.recv(Duration::from_millis(10)),
        Ok(Frame::Control(Control::Final(f))) if f.utterance_seq == 1 && f.text == "打开设置。"
    ));
    assert!(transport.request_open, "连续对话首句定稿不得关闭识别流");

    // 第 2 句在同一连接内继续自动判停，utterance_seq 单调递增到 2
    transport.ingest_server_json(
        &serde_json::json!({
            "result": {
                "text": "打开设置。检查网关状态。",
                "utterances": [
                    { "text": "打开设置。", "definite": true, "start_time": 100, "end_time": 900 },
                    { "text": "检查网关状态。", "definite": true, "start_time": 1100, "end_time": 2100 }
                ]
            }
        }),
        false,
    );
    assert!(matches!(
        transport.recv(Duration::from_millis(10)),
        Ok(Frame::Control(Control::Final(f))) if f.utterance_seq == 2 && f.text == "检查网关状态。"
    ));
}

/// 从 16 kHz 单声道 16 bit WAV 里取 PCM 数据块。
fn wav_pcm(wav: &[u8]) -> Vec<u8> {
    let mut offset = 12;
    while offset + 8 <= wav.len() {
        let id = &wav[offset..offset + 4];
        let size = u32::from_le_bytes([
            wav[offset + 4],
            wav[offset + 5],
            wav[offset + 6],
            wav[offset + 7],
        ]) as usize;
        let start = offset + 8;
        if id == b"data" {
            let end = start.saturating_add(size).min(wav.len());
            return wav[start..end].to_vec();
        }
        offset = start.saturating_add(size).saturating_add(size & 1);
    }
    Vec::new()
}

#[test]
#[ignore = "需要 ARK_KEY 与网络，按需手动执行"]
fn live_recognition_returns_expected_text() {
    let Ok(api_key) = std::env::var("ARK_KEY") else {
        return;
    };
    // 用同一把方舟凭据合成参考音频，再把 PCM 喂给识别通道。
    let tts = VolcTtsConfig {
        endpoint: DEFAULT_TTS_ENDPOINT.to_owned(),
        api_key: api_key.clone(),
        resource_id: DEFAULT_TTS_RESOURCE_ID.to_owned(),
        speaker: DEFAULT_TTS_SPEAKER.to_owned(),
        speech_rate: 0,
    };
    let synth_runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("合成运行时");
    let wav = synth_runtime
        .block_on(synth_wav(&tts, "你好，这是语音识别测试。"))
        .expect("合成应成功");
    // 必须先释放合成运行时：识别通道内部会自己 block_on。
    drop(synth_runtime);
    let pcm = wav_pcm(&wav);
    assert!(!pcm.is_empty(), "合成音频应带 PCM 数据");

    let config = VolcAsrConfig::new(
        super::DEFAULT_ASR_ENDPOINT,
        api_key,
        super::DEFAULT_ASR_RESOURCE_ID,
        "",
        "zh",
    );
    let mut transport = super::VolcAsrTransport::open(&config).expect("识别建连应成功");
    transport
        .send_control(&Control::Warmup(Warmup {
            family: "asr".to_owned(),
            model: config.model.clone(),
        }))
        .expect("预热应成功");
    match transport.recv(Duration::from_secs(2)) {
        Ok(Frame::Control(Control::Warm(_))) => {}
        other => panic!("预热回执异常：{other:?}"),
    }
    transport
        .send_control(&Control::SessionStart(SessionStart {
            session_id: "live-test".to_owned(),
            mode: "full_duplex".to_owned(),
            lang: "zh".to_owned(),
            hot_words: Vec::new(),
            sample_rate: 16_000,
        }))
        .expect("首帧应成功");
    for chunk in pcm.chunks(3_200) {
        let frame = encode_audio_in(chunk).expect("管道帧应编码成功");
        transport.send_bytes(&frame).expect("音频上行应成功");
        std::thread::sleep(Duration::from_millis(20));
    }
    transport
        .send_control(&Control::UtteranceEnd(UtteranceEnd { utterance_seq: 1 }))
        .expect("末帧应成功");
    let mut final_text = None;
    for _ in 0..60 {
        match transport.recv(Duration::from_secs(5)) {
            Ok(Frame::Control(Control::Final(message))) => {
                final_text = Some(message.text);
                break;
            }
            Ok(Frame::Control(Control::Error(error))) => {
                panic!("服务端拒绝：{error:?}");
            }
            Ok(_) => {}
            Err(error) => panic!("识别失败：{error:?}"),
        }
    }
    transport.shutdown();
    let text = final_text.expect("必须收到定稿");
    assert!(!text.trim().is_empty(), "识别结果不应为空");
    assert!(text.contains("语音"), "识别文本应包含参考词，实际：{text}");
}

#[test]
fn audio_after_utterance_end_opens_fresh_connection_instead_of_reusing_finalized_socket() {
    use futures_util::StreamExt;
    use tokio::net::TcpListener;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let conn_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let conn_count_srv = std::sync::Arc::clone(&conn_count);

    let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();

    std::thread::spawn(move || {
        rt.block_on(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let c = std::sync::Arc::clone(&conn_count_srv);
                tokio::spawn(async move {
                    let idx = c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let mut full_requests = 0usize;
                    while let Some(Ok(tokio_tungstenite::tungstenite::Message::Binary(bytes))) =
                        ws.next().await
                    {
                        if bytes.len() >= 2 && (bytes[1] >> 4) == 0b0001 {
                            full_requests += 1;
                            assert_eq!(
                                full_requests, 1,
                                "连接 #{idx} 已收尾后不得被复用再发第二次 FullRequest"
                            );
                        }
                        if bytes.len() >= 2 && (bytes[1] & 0x0F) == 0b0011 {
                            tokio::time::sleep(Duration::from_millis(200)).await;
                            break;
                        }
                    }
                });
            }
        });
    });

    let config = VolcAsrConfig::new(format!("ws://{addr}/asr"), "k", "r", "m", "zh");
    let mut transport =
        super::VolcAsrTransport::open(&config).expect("应成功连上本地回环 ASR 服务");
    transport
        .send_control(&Control::SessionStart(SessionStart {
            session_id: "s-1".to_owned(),
            mode: "full_duplex".to_owned(),
            lang: "zh".to_owned(),
            hot_words: Vec::new(),
            sample_rate: 16_000,
        }))
        .unwrap();
    let frame = encode_audio_in(&[1u8; 320]).unwrap();
    transport.send_bytes(&frame).unwrap();
    transport
        .send_control(&Control::UtteranceEnd(UtteranceEnd { utterance_seq: 1 }))
        .unwrap();
    // 末帧刚发完、旧连接尚未返回结果期间立刻开启第二轮说话。
    transport.send_bytes(&frame).unwrap();
    assert_eq!(
        conn_count.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "UtteranceEnd 后立即上行必须新建第 2 条连接，而非向已结单 socket 复发首帧"
    );
    transport.shutdown();
}

fn idle_transport(has_uncommitted_audio: bool) -> super::VolcAsrTransport {
    super::VolcAsrTransport {
        runtime: tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
        config: VolcAsrConfig::new("wss://example.invalid/asr", "k", "r", "m", "zh"),
        socket: None,
        pending: std::collections::VecDeque::new(),
        next_seq: 2,
        next_utterance_seq: 2,
        pending_stop_seq: None,
        committed_utterances: 1,
        last_partial: String::new(),
        has_uncommitted_audio,
        frame_buf: Vec::new(),
        language: "zh".to_owned(),
        hot_words: Vec::new(),
        request_open: true,
        socket_finalized: false,
        closed: false,
    }
}

fn server_error_frame(code: u32, message: &str) -> Vec<u8> {
    let mut frame = header(MT_SERVER_ERROR, 0, SERIALIZATION_JSON, COMPRESSION_NONE);
    frame.extend_from_slice(&code.to_be_bytes());
    frame.extend_from_slice(&(message.len() as u32).to_be_bytes());
    frame.extend_from_slice(message.as_bytes());
    frame
}

#[test]
fn idle_wait_packet_timeout_retires_connection_without_failing_the_session() {
    // 助手思考与播报期间客户端不上行麦克风，服务端等包超时是正常静默间隙。
    let mut transport = idle_transport(false);
    let parsed = transport
        .parse_server(&server_error_frame(
            45_000_081,
            "waiting next packet timeout",
        ))
        .expect("解析不应失败");
    assert!(parsed.is_none(), "静默间隙的等包超时不得上报为会话错误");
    assert!(!transport.request_open, "连接必须退役，下一句开口时重连");
    assert!(!transport.closed, "传输本身仍可继续服务下一句");
}

#[test]
fn wait_packet_timeout_is_benign_even_with_trailing_audio_but_other_errors_stay_fatal() {
    // 定稿与客户端停止上行之间会夹着几帧尾音，has_uncommitted_audio 此时为真，
    // 随后到达的等包超时依然只是静默间隙。
    let mut trailing = idle_transport(true);
    let parsed = trailing
        .parse_server(&server_error_frame(
            45_000_081,
            "waiting next packet timeout",
        ))
        .expect("解析不应失败");
    assert!(parsed.is_none(), "带尾音的等包超时同样不得上报：{parsed:?}");
    assert!(!trailing.request_open, "连接必须退役");
    assert!(!trailing.has_uncommitted_audio, "退役后不再有未定稿音频");

    let mut denied = idle_transport(false);
    let parsed = denied
        .parse_server(&server_error_frame(45_000_001, "invalid params"))
        .expect("解析不应失败");
    assert!(
        matches!(&parsed, Some(Frame::Control(Control::Error(error))) if error.code == "asr_45000001"),
        "其他服务端错误不得被吞掉：{parsed:?}"
    );
}

#[test]
fn full_request_payload_enables_nonstream_corpus_and_mixed_lang_auto() {
    let hot_words = vec!["Axon".to_owned(), "Tauri".to_owned(), "知微".to_owned()];
    let payload = super::codec::build_full_request_payload(
        "zh",
        1_250,
        &hot_words,
        Some("boost-1"),
        Some("correct-2"),
    );
    assert_eq!(payload["request"]["enable_nonstream"], true);
    assert_eq!(payload["request"]["end_window_size"], 1_250);
    assert!(
        payload["request"].get("language").is_none(),
        "zh 下省略 language 以开启中英混合自动识别"
    );
    assert_eq!(payload["request"]["corpus"]["boosting_table_id"], "boost-1");
    assert_eq!(
        payload["request"]["corpus"]["correct_table_id"],
        "correct-2"
    );
    let ctx: serde_json::Value = serde_json::from_str(
        payload["request"]["corpus"]["context"]
            .as_str()
            .expect("context 为 JSON 字符串"),
    )
    .unwrap();
    assert_eq!(ctx["hotwords"][0]["word"], "Axon");
    assert_eq!(ctx["hotwords"][2]["word"], "知微");

    let en_payload = super::codec::build_full_request_payload("en", 900, &[], None, None);
    assert_eq!(en_payload["request"]["language"], "en");
    assert!(en_payload["request"].get("corpus").is_none());

    let many_words: Vec<String> = (0..120)
        .map(|i| format!("LongTechTermName_{i:03}"))
        .collect();
    let bounded = super::codec::build_full_request_payload("zh", 1_100, &many_words, None, None);
    let ctx_str = bounded["request"]["corpus"]["context"].as_str().unwrap();
    assert!(
        ctx_str.len() <= 1_500,
        "内联热词必须有字节上限，实际 {}",
        ctx_str.len()
    );
    let parsed_bounded: serde_json::Value = serde_json::from_str(ctx_str).unwrap();
    assert!(
        parsed_bounded["hotwords"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );

    for zh_variant in ["zh-CN", "zh_CN", "ZH-Hans"] {
        let variant_payload =
            super::codec::build_full_request_payload(zh_variant, 1_100, &[], None, None);
        assert!(
            variant_payload["request"].get("language").is_none(),
            "{zh_variant} 同样应省略 language 以开启中英混合识别"
        );
    }
}
