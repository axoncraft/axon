//! 会话级双向流式 TTS 本地回环 WS 测试：验证多句复用、24k->16k 重采样、打断与 cue 缓存。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use super::{TtsStreamEvent, TtsStreamHandle};
use crate::infrastructure::gateway_http::{DashscopeTtsConfig, VoiceTtsConfig, VolcTtsConfig};

fn volc_event_frame(message_type: u8, flags: u8, event: i32, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x11, (message_type << 4) | flags, 0x10, 0x00];
    frame.extend_from_slice(&event.to_be_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn volc_audio_frame(session_id: &str, pcm: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x11, 0xB4, 0x10, 0x00];
    frame.extend_from_slice(&352i32.to_be_bytes());
    frame.extend_from_slice(&(session_id.len() as u32).to_be_bytes());
    frame.extend_from_slice(session_id.as_bytes());
    frame.extend_from_slice(&(pcm.len() as u32).to_be_bytes());
    frame.extend_from_slice(pcm);
    frame
}

fn parse_client_volc_event(frame: &[u8]) -> (i32, String) {
    let event = i32::from_be_bytes(frame[4..8].try_into().unwrap());
    if event == 1 || event == 2 {
        return (event, String::new());
    }
    let sid_len = u32::from_be_bytes(frame[8..12].try_into().unwrap()) as usize;
    let sid = String::from_utf8(frame[12..12 + sid_len].to_vec()).unwrap();
    (event, sid)
}

#[test]
fn volc_duplex_tts_reuses_warm_connection_streams_multiple_sentences_and_resamples() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let conn_count = Arc::new(AtomicUsize::new(0));
    let session_count = Arc::new(AtomicUsize::new(0));
    let conn_count_srv = Arc::clone(&conn_count);
    let session_count_srv = Arc::clone(&session_count);

    let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();

    std::thread::spawn(move || {
        rt.block_on(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let conn_c = Arc::clone(&conn_count_srv);
                let sess_c = Arc::clone(&session_count_srv);
                conn_c.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    while let Some(Ok(Message::Binary(bytes))) = ws.next().await {
                        let (ev, sid) = parse_client_volc_event(&bytes);
                        match ev {
                            1 => {
                                let _ = ws
                                    .send(Message::Binary(
                                        volc_event_frame(0x09, 0x04, 50, b"{}").into(),
                                    ))
                                    .await;
                            }
                            100 => {
                                sess_c.fetch_add(1, Ordering::SeqCst);
                                let _ = ws
                                    .send(Message::Binary(
                                        volc_event_frame(0x09, 0x04, 150, b"{}").into(),
                                    ))
                                    .await;
                            }
                            200 => {
                                // 300 个 24 kHz 样本（600 B）-> 经重采样产出 200 个 16 kHz 样本（400 B）。
                                let pcm_24k = vec![0x10u8; 600];
                                let _ = ws
                                    .send(Message::Binary(volc_audio_frame(&sid, &pcm_24k).into()))
                                    .await;
                            }
                            102 => {
                                let _ = ws
                                    .send(Message::Binary(
                                        volc_event_frame(0x09, 0x04, 152, b"{}").into(),
                                    ))
                                    .await;
                            }
                            2 => break,
                            _ => {}
                        }
                    }
                });
            }
        });
    });

    let cfg = VolcTtsConfig {
        endpoint: format!("ws://{addr}/tts"),
        api_key: "test-key".to_owned(),
        resource_id: "seed-tts-2.0".to_owned(),
        speaker: "speaker-1".to_owned(),
        speech_rate: 0,
    };
    let handle = TtsStreamHandle::spawn(VoiceTtsConfig::Volc(cfg));
    assert!(handle.warmup(Duration::from_secs(2)).is_ok());

    // 第 1 轮：连发两句 + FinishTurn
    handle.speak(1, "第一句。".to_owned(), None);
    handle.speak(1, "第二句。".to_owned(), None);
    handle.finish_turn(1);

    let mut turn1_pcm = 0usize;
    let mut got_end_1 = false;
    while let Some(ev) = handle.recv_timeout(Duration::from_secs(2)) {
        match ev {
            TtsStreamEvent::Audio { epoch: 1, pcm, .. } => turn1_pcm += pcm.len(),
            TtsStreamEvent::AudioEnd { epoch: 1 } => {
                got_end_1 = true;
                break;
            }
            _ => {}
        }
    }
    assert!(got_end_1);
    assert_eq!(
        turn1_pcm, 800,
        "两句共 1200 B 24kHz 必须重采样为 800 B 16kHz"
    );

    // 第 2 轮：复用同一热连接再说一句
    handle.speak(2, "第二轮。".to_owned(), None);
    handle.finish_turn(2);
    let mut turn2_pcm = 0usize;
    let mut got_end_2 = false;
    while let Some(ev) = handle.recv_timeout(Duration::from_secs(2)) {
        match ev {
            TtsStreamEvent::Audio { epoch: 2, pcm, .. } => turn2_pcm += pcm.len(),
            TtsStreamEvent::AudioEnd { epoch: 2 } => {
                got_end_2 = true;
                break;
            }
            _ => {}
        }
    }
    assert!(got_end_2);
    assert_eq!(turn2_pcm, 400);
    assert_eq!(conn_count.load(Ordering::SeqCst), 1, "两轮应复用单条热连接");
    assert_eq!(session_count.load(Ordering::SeqCst), 2, "两轮各开一次会话");
    handle.shutdown();
}

#[test]
fn dashscope_duplex_tts_streams_audio_and_caches_cue() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let task_count = Arc::new(AtomicUsize::new(0));
    let task_count_srv = Arc::clone(&task_count);

    let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();

    std::thread::spawn(move || {
        rt.block_on(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let task_c = Arc::clone(&task_count_srv);
                tokio::spawn(async move {
                    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    while let Some(Ok(Message::Text(raw))) = ws.next().await {
                        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
                        let action = v["header"]["action"].as_str().unwrap_or_default();
                        let tid = v["header"]["task_id"].as_str().unwrap_or_default();
                        match action {
                            "run-task" => {
                                task_c.fetch_add(1, Ordering::SeqCst);
                                let _ = ws
                                    .send(Message::Text(
                                        serde_json::json!({
                                            "header": {"event": "task-started", "task_id": tid}
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                            }
                            "continue-task" => {
                                let _ = ws.send(Message::Binary(vec![0x22u8; 300].into())).await;
                            }
                            "finish-task" => {
                                let _ = ws
                                    .send(Message::Text(
                                        serde_json::json!({
                                            "header": {"event": "task-finished", "task_id": tid}
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                                break;
                            }
                            _ => {}
                        }
                    }
                });
            }
        });
    });

    let cfg = DashscopeTtsConfig::new(
        format!("ws://{addr}/ds"),
        "sk-ds",
        "qwen-audio-3.1-tts-plus",
        "Cherry",
        0,
    );
    let handle = TtsStreamHandle::spawn(VoiceTtsConfig::Dashscope(cfg));
    assert!(handle.warmup(Duration::from_secs(2)).is_ok());

    // 两次同一 kind 的 cue：第一次走云端并缓存，第二次直接命中内存缓存。
    handle.cue_speak(1, "thinking".to_owned(), "稍等，我处理一下".to_owned());
    let mut got_status = false;
    let mut cue1_bytes = 0usize;
    while let Some(ev) = handle.recv_timeout(Duration::from_secs(2)) {
        match ev {
            TtsStreamEvent::CueStatus { cached } => {
                assert_eq!(cached, 1);
                got_status = true;
            }
            TtsStreamEvent::CueAudio { cue_id: 1, pcm, .. } => {
                cue1_bytes += pcm.len();
                break;
            }
            _ => {}
        }
    }
    assert!(got_status);
    assert_eq!(cue1_bytes, 200);

    handle.cue_speak(2, "thinking".to_owned(), "稍等，我处理一下".to_owned());
    let mut cue2_bytes = 0usize;
    while let Some(ev) = handle.recv_timeout(Duration::from_secs(2)) {
        if let TtsStreamEvent::CueAudio { cue_id: 2, pcm, .. } = ev {
            cue2_bytes += pcm.len();
            break;
        }
    }
    assert_eq!(cue2_bytes, 200);
    assert_eq!(
        task_count.load(Ordering::SeqCst),
        1,
        "第二次同一 cue 必须命中内存缓存，不得再次建连合成"
    );

    // 正常两句对话 + Cancel 中断。
    handle.speak(1, "你好。".to_owned(), None);
    handle.speak(1, "世界。".to_owned(), None);
    handle.finish_turn(1);
    let mut pcm_bytes = 0usize;
    let mut ended = false;
    while let Some(ev) = handle.recv_timeout(Duration::from_secs(2)) {
        match ev {
            TtsStreamEvent::Audio { epoch: 1, pcm, .. } => pcm_bytes += pcm.len(),
            TtsStreamEvent::AudioEnd { epoch: 1 } => {
                ended = true;
                break;
            }
            _ => {}
        }
    }
    assert!(ended);
    assert_eq!(pcm_bytes, 400);
    handle.cancel();
    handle.shutdown();
}

#[test]
fn shutdown_does_not_deadlock_when_speak_queue_is_saturated() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let _accept_guard = std::thread::spawn(move || {
        let mut sockets = Vec::new();
        while let Ok((stream, _)) = listener.accept() {
            sockets.push(stream);
        }
    });

    let cfg = VolcTtsConfig {
        endpoint: format!("ws://{addr}/hang"),
        api_key: "k".to_owned(),
        resource_id: "r".to_owned(),
        speaker: "s".to_owned(),
        speech_rate: 0,
    };
    let handle = TtsStreamHandle::spawn(VoiceTtsConfig::Volc(cfg));
    for i in 0..320 {
        handle.speak(1, format!("饱和测试句子 {i}"), None);
    }
    handle.finish_turn(1);

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        handle.shutdown();
        let _ = done_tx.send(());
    });
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("满队列下的 shutdown 必须在 2 秒内完成，绝不死锁");
}

#[test]
fn control_audio_end_is_never_dropped_when_audio_queue_is_full() {
    use super::queues::{StreamEmit, TtsOutQueue};

    let out = Arc::new(TtsOutQueue::new());
    let dropped = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut emit = StreamEmit::new(Arc::clone(&out), Arc::clone(&dropped));

    let raw_24k = vec![0x11u8; 20_000];
    let mut seq = 0u32;
    for _ in 0..80 {
        emit.push_pcm(1, &raw_24k, &mut seq);
    }
    emit.send_control(TtsStreamEvent::AudioEnd { epoch: 1 });

    assert!(
        dropped.load(Ordering::Relaxed) > 0,
        "超出 64 槽音频应触发丢帧计数"
    );
    let mut got_audio_end = false;
    let mut got_failure = false;
    while let Some(ev) = out.try_recv() {
        if matches!(ev, TtsStreamEvent::AudioEnd { epoch: 1 }) {
            got_audio_end = true;
        } else if matches!(ev, TtsStreamEvent::Error { ref code, .. } if code == "tts_failed") {
            got_failure = true;
        }
    }
    assert!(
        got_failure,
        "对话音频因下行队列满被丢弃时必须显式上报 tts_failed"
    );
    assert!(
        got_audio_end,
        "AudioEnd 控制帧即使在音频满队列后也绝不可丢失"
    );
}

#[test]
fn cancel_promptly_aborts_stalled_connect_without_waiting_for_timeout() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let _hold_open = std::thread::spawn(move || {
        let mut sockets = Vec::new();
        while let Ok((stream, _)) = listener.accept() {
            sockets.push(stream);
        }
    });

    let cfg = VolcTtsConfig {
        endpoint: format!("ws://{addr}/stall"),
        api_key: "k".to_owned(),
        resource_id: "r".to_owned(),
        speaker: "s".to_owned(),
        speech_rate: 0,
    };
    let handle = TtsStreamHandle::spawn(VoiceTtsConfig::Volc(cfg));
    handle.speak(1, "挂起握手测试。".to_owned(), None);
    std::thread::sleep(Duration::from_millis(80));
    handle.cancel();

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        handle.shutdown();
        let _ = done_tx.send(());
    });
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("cancel 与 shutdown 必须立即打断挂起的握手建连");
}

#[test]
fn out_queue_clear_pending_drops_audio_and_errors() {
    use std::sync::atomic::AtomicU64;

    use super::queues::TtsOutQueue;

    let dropped = AtomicU64::new(0);
    let out = TtsOutQueue::new();
    out.push_audio(
        TtsStreamEvent::Audio {
            epoch: 1,
            seq: 1,
            pcm: vec![1, 2],
        },
        &dropped,
    );
    out.push_control(TtsStreamEvent::Error {
        code: "provider_error".to_owned(),
        stage: "speaking",
    });
    out.push_control(TtsStreamEvent::CueStatus { cached: 3 });

    out.clear_pending();
    assert!(out.try_recv().is_none(), "clear_pending 后队列应彻底排空");
}

#[test]
fn dashscope_turn_without_pcm_reports_tts_failed_before_audio_end() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();

    std::thread::spawn(move || {
        rt.block_on(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    while let Some(Ok(Message::Text(raw))) = ws.next().await {
                        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
                        let action = value["header"]["action"].as_str().unwrap_or_default();
                        let task_id = value["header"]["task_id"].as_str().unwrap_or_default();
                        match action {
                            "run-task" => {
                                let _ = ws
                                    .send(Message::Text(
                                        serde_json::json!({
                                            "header": {"event": "task-started", "task_id": task_id}
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                            }
                            "continue-task" => {}
                            "finish-task" => {
                                let _ = ws
                                    .send(Message::Text(
                                        serde_json::json!({
                                            "header": {"event": "task-finished", "task_id": task_id}
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                                break;
                            }
                            _ => {}
                        }
                    }
                });
            }
        });
    });

    let cfg = DashscopeTtsConfig::new(
        format!("ws://{addr}/empty-tts"),
        "sk-empty",
        "qwen-audio-3.1-tts-plus",
        "Cherry",
        0,
    );
    let handle = TtsStreamHandle::spawn(VoiceTtsConfig::Dashscope(cfg));
    assert!(handle.warmup(Duration::from_secs(2)).is_ok());
    assert!(handle.speak(1, "这段文本没有任何音频。".to_owned(), None));
    assert!(handle.finish_turn(1));

    let mut order = Vec::new();
    while let Some(event) = handle.recv_timeout(Duration::from_secs(2)) {
        match event {
            TtsStreamEvent::Error { code, stage } => {
                assert_eq!(code, "tts_failed");
                assert_eq!(stage, "speaking");
                order.push("error");
            }
            TtsStreamEvent::AudioEnd { epoch: 1 } => {
                order.push("end");
                break;
            }
            TtsStreamEvent::Audio { .. } => order.push("audio"),
            _ => {}
        }
    }

    assert_eq!(
        order,
        vec!["error", "end"],
        "零 PCM 必须先报 tts_failed 再收口 AudioEnd，不能只发 AudioEnd"
    );
    handle.shutdown();
}

#[test]
fn style_directive_is_forwarded_to_volc_and_dashscope_tts_sessions() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1) 火山回环：校验 StartSession (ev=100) 中的 req_params.additions JSON 字符串携带 context_texts
    let volc_additions = Arc::new(std::sync::Mutex::new(None::<String>));
    let volc_additions_srv = Arc::clone(&volc_additions);
    let volc_listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let volc_addr = volc_listener.local_addr().unwrap();
    std::thread::spawn(move || {
        rt.block_on(async move {
            if let Ok((stream, _)) = volc_listener.accept().await {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Binary(bytes))) = ws.next().await {
                    let (ev, sid) = parse_client_volc_event(&bytes);
                    match ev {
                        1 => {
                            let _ = ws
                                .send(Message::Binary(
                                    volc_event_frame(0x09, 0x04, 50, b"{}").into(),
                                ))
                                .await;
                        }
                        100 => {
                            let sid_len =
                                u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
                            let payload_start = 12 + sid_len + 4;
                            let v: serde_json::Value =
                                serde_json::from_slice(&bytes[payload_start..]).unwrap();
                            *volc_additions_srv.lock().unwrap() =
                                v["req_params"]["additions"].as_str().map(str::to_owned);
                            let _ = ws
                                .send(Message::Binary(
                                    volc_event_frame(0x09, 0x04, 150, b"{}").into(),
                                ))
                                .await;
                        }
                        200 => {
                            let _ = ws
                                .send(Message::Binary(volc_audio_frame(&sid, &[0u8; 600]).into()))
                                .await;
                        }
                        102 => {
                            let _ = ws
                                .send(Message::Binary(
                                    volc_event_frame(0x09, 0x04, 152, b"{}").into(),
                                ))
                                .await;
                        }
                        2 => break,
                        _ => {}
                    }
                }
            }
        });
    });

    let volc_handle = TtsStreamHandle::spawn(VoiceTtsConfig::Volc(VolcTtsConfig {
        endpoint: format!("ws://{volc_addr}/tts"),
        api_key: "k".to_owned(),
        resource_id: "seed-tts-2.0".to_owned(),
        speaker: "speaker-1".to_owned(),
        speech_rate: 0,
    }));
    volc_handle.speak(
        1,
        "太好了！".to_owned(),
        Some("请用轻快愉悦的口吻回答".to_owned()),
    );
    volc_handle.finish_turn(1);
    while let Some(ev) = volc_handle.recv_timeout(Duration::from_secs(2)) {
        if matches!(ev, TtsStreamEvent::AudioEnd { epoch: 1 }) {
            break;
        }
    }
    volc_handle.shutdown();

    let additions_raw = volc_additions
        .lock()
        .unwrap()
        .clone()
        .expect("火山 StartSession 必须携带 additions JSON 字符串");
    let parsed: serde_json::Value = serde_json::from_str(&additions_raw).expect("合法 JSON");
    assert_eq!(parsed["context_texts"][0], "请用轻快愉悦的口吻回答");

    // 2) 百炼回环：校验 run-task 中的 payload.parameters.instruction
    let ds_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let ds_instruction = Arc::new(std::sync::Mutex::new(None::<String>));
    let ds_instruction_srv = Arc::clone(&ds_instruction);
    let ds_listener = ds_rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let ds_addr = ds_listener.local_addr().unwrap();
    std::thread::spawn(move || {
        ds_rt.block_on(async move {
            if let Ok((stream, _)) = ds_listener.accept().await {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(raw))) = ws.next().await {
                    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
                    let action = v["header"]["action"].as_str().unwrap_or_default();
                    let tid = v["header"]["task_id"].as_str().unwrap_or_default();
                    match action {
                        "run-task" => {
                            *ds_instruction_srv.lock().unwrap() =
                                v["payload"]["parameters"]["instruction"]
                                    .as_str()
                                    .map(str::to_owned);
                            let _ = ws
                                .send(Message::Text(
                                    serde_json::json!({
                                        "header": {"event": "task-started", "task_id": tid}
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                        "continue-task" => {
                            let _ = ws.send(Message::Binary(vec![0x11u8; 300].into())).await;
                        }
                        "finish-task" => {
                            let _ = ws
                                .send(Message::Text(
                                    serde_json::json!({
                                        "header": {"event": "task-finished", "task_id": tid}
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        });
    });

    let ds_handle = TtsStreamHandle::spawn(VoiceTtsConfig::Dashscope(DashscopeTtsConfig {
        endpoint: format!("ws://{ds_addr}/ds"),
        api_key: "k".to_owned(),
        model: "qwen-audio-3.1-tts-plus".to_owned(),
        speaker: "longanlingxin_v3.1".to_owned(),
        speech_rate: 0,
    }));
    ds_handle.speak(
        1,
        "放心吧。".to_owned(),
        Some("请用温和亲切的口吻回答".to_owned()),
    );
    ds_handle.finish_turn(1);
    while let Some(ev) = ds_handle.recv_timeout(Duration::from_secs(2)) {
        if matches!(ev, TtsStreamEvent::AudioEnd { epoch: 1 }) {
            break;
        }
    }
    ds_handle.shutdown();

    assert_eq!(
        ds_instruction.lock().unwrap().as_deref(),
        Some("请用温和亲切的口吻回答")
    );
}
