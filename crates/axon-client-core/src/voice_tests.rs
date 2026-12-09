//! 桌面端语音会话帧构造与编码单测（从 `voice.rs` 拆出）。

use super::{
    StartFrameParams, audio_frame, cancel_frame, decode_downlink_audio, is_listening_state_frame,
    playback_drained_frame, start_frame, stop_frame, update_utterance,
};
use crate::voice_transport::{
    VoiceRoute, build_request_with_token, route_for_ws_base, tls_connector,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

#[test]
fn start_frame_carries_the_frozen_protocol_fields() {
    let value: serde_json::Value = serde_json::from_str(&start_frame(StartFrameParams {
        workspace_id: "workspace-a",
        reply_destination: "desktop",
        session_id: "01J8Z0000000000000000000AA",
        client_session_id: "desktop-1",
        tts: true,
        submit: false,
        model: None,
        reasoning_effort: None,
        client_location: None,
    }))
    .expect("首帧应为合法 JSON");
    assert_eq!(value["type"], "start");
    assert_eq!(value["protocolVersion"], 1);
    assert_eq!(value["clientSessionId"], "desktop-1");
    assert_eq!(value["workspaceId"], "workspace-a");
    assert_eq!(value["replyDestination"], "desktop");
    // 目标会话由客户端显式给出：网关缺这一项即拒，因此它永远不会缺席。
    assert_eq!(value["sessionId"], "01J8Z0000000000000000000AA");
    assert_eq!(value["mode"], "push_to_talk");
    assert_eq!(value["lang"], "zh");
    assert_eq!(value["tts"], true);
    assert_eq!(value["submit"], false);

    // 对话入口显式声明提交与全双工模式：同一个首帧构造器覆盖两种模式。
    let dialogue: serde_json::Value = serde_json::from_str(&start_frame(StartFrameParams {
        workspace_id: "workspace-a",
        reply_destination: "desktop",
        session_id: "01J8Z0000000000000000000AB",
        client_session_id: "desktop-2",
        tts: true,
        submit: true,
        model: Some("gpt-5.4"),
        reasoning_effort: Some("low"),
        client_location: None,
    }))
    .expect("对话模式首帧");
    assert_eq!(dialogue["sessionId"], "01J8Z0000000000000000000AB");
    assert_eq!(dialogue["mode"], "full_duplex");
    assert_eq!(dialogue["submit"], true);
    assert_eq!(dialogue["model"], "gpt-5.4");
    assert_eq!(dialogue["reasoningEffort"], "low");
}

#[test]
fn stop_frame_carries_the_current_utterance_sequence() {
    let value: serde_json::Value = serde_json::from_str(&stop_frame(3)).expect("stop 帧");
    assert_eq!(value["type"], "stop");
    assert_eq!(value["utteranceSeq"], 3);
}

#[test]
fn cancel_and_drained_frames_match_gateway_wire_contract() {
    let cancel: serde_json::Value =
        serde_json::from_str(&cancel_frame("user_cancel")).expect("cancel 帧");
    assert_eq!(cancel["type"], "cancel");
    assert_eq!(cancel["reason"], "user_cancel");

    let drained: serde_json::Value =
        serde_json::from_str(&playback_drained_frame(2)).expect("playbackDrained 帧");
    assert_eq!(drained["type"], "playbackDrained");
    assert_eq!(drained["epoch"], 2);
}

#[test]
fn downlink_audio_frame_decodes_epoch_seq_and_pcm() {
    let mut raw = vec![0x02];
    raw.extend_from_slice(&3u32.to_be_bytes());
    raw.extend_from_slice(&7u32.to_be_bytes());
    raw.extend_from_slice(&[0x10, 0x20, 0x30, 0x40]);
    let decoded = decode_downlink_audio(&raw).expect("合法 0x02 音频帧应能解码");
    assert_eq!(decoded["type"], "audio");
    assert_eq!(decoded["epoch"], 3);
    assert_eq!(decoded["seq"], 7);
    assert_eq!(decoded["pcmBase64"], "ECAwQA==");

    // 非 0x02、空载荷或奇数长度字节一律拒绝。
    assert!(decode_downlink_audio(&[0x01, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0]).is_none());
    assert!(decode_downlink_audio(&[0x02, 0, 0, 0, 1, 0, 0, 0, 1]).is_none());
    assert!(decode_downlink_audio(&[0x02, 0, 0, 0, 1, 0, 0, 0, 1, 0x10]).is_none());
}

#[test]
fn audio_frame_prefixes_the_protocol_kind() {
    let frame = audio_frame(&[1, 2, 3, 4]);
    assert_eq!(frame[0], 0x01);
    assert_eq!(&frame[1..], &[1, 2, 3, 4]);
    assert_eq!(frame.len(), 5);
}

#[test]
fn final_sequence_advances_and_saturates() {
    let current = Arc::new(AtomicU32::new(1));
    update_utterance(&current, 4);
    assert_eq!(current.load(Ordering::Relaxed), 5);
    update_utterance(&current, u64::MAX);
    assert_eq!(current.load(Ordering::Relaxed), u32::MAX);
}

#[test]
fn websocket_request_sends_token_in_header_not_url_and_builds_tls_connector() {
    let url = crate::gateway_voice::voice_websocket_url().expect("语音地址应可构造");
    assert!(!url.contains("api_token"), "URL 不得包含 api_token：{url}");

    let req = build_request_with_token(&url, Some("secret-token-123")).expect("请求构造成功");
    assert!(!req.uri().to_string().contains("api_token"));
    assert_eq!(
        req.headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok()),
        Some("Bearer secret-token-123")
    );
    assert!(tls_connector().is_ok(), "平台 TLS 连接器应可构造");
}

#[test]
fn tunnel_websocket_root_selects_the_tunnel_voice_transport() {
    assert_eq!(route_for_ws_base("axon-tunnel://node"), VoiceRoute::Tunnel);
    assert_eq!(
        route_for_ws_base("wss://axon.example.com"),
        VoiceRoute::Direct
    );
    assert_eq!(route_for_ws_base("ws://127.0.0.1:3143"), VoiceRoute::Direct);
}

#[test]
fn listening_state_frame_matches_phase_and_legacy_state_field() {
    assert!(is_listening_state_frame(
        &serde_json::json!({ "type": "state", "phase": "listening" })
    ));
    assert!(is_listening_state_frame(
        &serde_json::json!({ "type": "state", "state": "listening" })
    ));
    assert!(!is_listening_state_frame(
        &serde_json::json!({ "type": "state", "phase": "thinking" })
    ));
    assert!(!is_listening_state_frame(
        &serde_json::json!({ "type": "ready", "phase": "listening" })
    ));
}
