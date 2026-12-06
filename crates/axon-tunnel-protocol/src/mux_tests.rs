use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use super::error::ProtocolError;
use super::mux::{
    DEFAULT_STREAM_WINDOW, FlowControlWindow, FrameKind, MAX_MUX_PAYLOAD_LEN, MuxFrame,
    PriorityScheduler, StreamKind, StreamOpenRequest, StreamPriority,
};
use super::relay_wire::{
    RelayControlMessage, decode_relay_data_frame, decode_udp_reflect_request,
    decode_udp_reflect_response, encode_relay_data_frame, encode_udp_reflect_request,
    encode_udp_reflect_response,
};

#[test]
fn mux_frame_roundtrip_and_chunking_work() {
    let open = MuxFrame::open_stream(
        1,
        &StreamOpenRequest {
            kind: StreamKind::Http,
            method: "POST".to_owned(),
            path: "/api/v1/sessions".to_owned(),
            headers: vec![(
                "authorization".to_owned(),
                "Bearer axon_key_demo".to_owned(),
            )],
        },
    )
    .expect("构造开流帧");
    assert_eq!(open.priority, StreamPriority::Interactive);
    let wire = open.encode().expect("编码");
    let decoded = MuxFrame::decode(&wire).expect("解码");
    assert_eq!(decoded, open);

    let big_payload = vec![0xAB_u8; MAX_MUX_PAYLOAD_LEN + 256];
    let chunks = MuxFrame::chunk_stream_data(7, StreamPriority::Bulk, 0, &big_payload);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].payload.len(), MAX_MUX_PAYLOAD_LEN);
    assert_eq!(chunks[1].payload.len(), 256);

    let wu = MuxFrame::window_update(7, 32_768);
    assert_eq!(wu.parse_window_update().expect("解析窗口增量"), 32_768);

    assert!(matches!(
        MuxFrame::decode(b"BAD!"),
        Err(ProtocolError::InvalidFormat(_))
    ));
}

#[test]
fn voice_open_stream_uses_the_realtime_priority() {
    let open = MuxFrame::open_stream(
        3,
        &StreamOpenRequest {
            kind: StreamKind::Voice,
            method: "GET".to_owned(),
            path: "/api/v1/voice".to_owned(),
            headers: vec![("authorization".to_owned(), "Bearer voice-key".to_owned())],
        },
    )
    .expect("构造语音开流帧");
    assert_eq!(open.priority, StreamPriority::Voice);
}

#[test]
fn priority_scheduler_preempts_bulk_and_enforces_backpressure() {
    let mut scheduler = PriorityScheduler::new(1024 * 1024, DEFAULT_STREAM_WINDOW);
    scheduler.register_stream(1);
    scheduler.register_stream(2);

    scheduler
        .enqueue(MuxFrame {
            kind: FrameKind::StreamData,
            priority: StreamPriority::Bulk,
            flags: 0,
            stream_id: 1,
            payload: b"upload-chunk".to_vec(),
        })
        .expect("bulk");
    scheduler
        .enqueue(MuxFrame {
            kind: FrameKind::StreamData,
            priority: StreamPriority::Interactive,
            flags: 0,
            stream_id: 2,
            payload: b"chat-msg".to_vec(),
        })
        .expect("interactive");
    scheduler
        .enqueue(MuxFrame {
            kind: FrameKind::StreamData,
            priority: StreamPriority::Voice,
            flags: 0,
            stream_id: 2,
            payload: b"pcm-frame".to_vec(),
        })
        .expect("voice");
    scheduler
        .enqueue(MuxFrame {
            kind: FrameKind::Ping,
            priority: StreamPriority::Control,
            flags: 0,
            stream_id: 0,
            payload: Vec::new(),
        })
        .expect("control");

    assert_eq!(
        scheduler.pop_next().expect("1st").priority,
        StreamPriority::Control
    );
    assert_eq!(
        scheduler.pop_next().expect("2nd").priority,
        StreamPriority::Voice
    );
    assert_eq!(
        scheduler.pop_next().expect("3rd").priority,
        StreamPriority::Interactive
    );
    assert_eq!(
        scheduler.pop_next().expect("4th").priority,
        StreamPriority::Bulk
    );
    assert!(scheduler.pop_next().is_none());

    // 耗尽单流发送窗口后应立即触发 BackpressureExceeded，直到对端回送 WindowUpdate。
    let mut small_sched = PriorityScheduler::new(4 * 1024 * 1024, MAX_MUX_PAYLOAD_LEN as u32);
    small_sched.register_stream(9);
    small_sched
        .enqueue(MuxFrame {
            kind: FrameKind::StreamData,
            priority: StreamPriority::Bulk,
            flags: 0,
            stream_id: 9,
            payload: vec![1_u8; MAX_MUX_PAYLOAD_LEN],
        })
        .expect("填满初始窗口");
    let overflow = small_sched.enqueue(MuxFrame {
        kind: FrameKind::StreamData,
        priority: StreamPriority::Bulk,
        flags: 0,
        stream_id: 9,
        payload: vec![2_u8; 64],
    });
    assert!(matches!(overflow, Err(ProtocolError::BackpressureExceeded)));

    small_sched.credit_stream(9, 1024);
    small_sched
        .enqueue(MuxFrame {
            kind: FrameKind::StreamData,
            priority: StreamPriority::Bulk,
            flags: 0,
            stream_id: 9,
            payload: vec![2_u8; 64],
        })
        .expect("补充信用后放行");

    let mut recv_win = FlowControlWindow::new(MAX_MUX_PAYLOAD_LEN as u32);
    assert!(recv_win.record_recv_consumed(1024).is_none());
    let delta = recv_win
        .record_recv_consumed(MAX_MUX_PAYLOAD_LEN / 2)
        .expect("达到半窗触发 WindowUpdate");
    assert!(delta >= MAX_MUX_PAYLOAD_LEN as u32 / 2);
}

#[test]
fn relay_wire_and_udp_reflection_roundtrip() {
    let sid = "0123456789abcdef0123456789abcdef";
    let packet = encode_relay_data_frame(sid, b"opaque-ciphertext").expect("编码 Relay 数据帧");
    let (decoded_sid, ciphertext) = decode_relay_data_frame(&packet).expect("解码 Relay 数据帧");
    assert_eq!(decoded_sid, sid);
    assert_eq!(ciphertext, b"opaque-ciphertext");

    let msg = RelayControlMessage::Connect {
        target_node_id: "node-abc".to_owned(),
    };
    let json = serde_json::to_string(&msg).expect("序列化");
    let back: RelayControlMessage = serde_json::from_str(&json).expect("反序列化");
    assert_eq!(back, msg);

    let nonce = [1, 2, 3, 4, 5, 6, 7, 8];
    let req = encode_udp_reflect_request(nonce);
    assert_eq!(decode_udp_reflect_request(&req), Some(nonce));

    let v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42)), 54321);
    let resp4 = encode_udp_reflect_response(nonce, v4);
    assert_eq!(decode_udp_reflect_response(&resp4, nonce), Some(v4));
    assert_eq!(decode_udp_reflect_response(&resp4, [9; 8]), None);

    let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 61234);
    let resp6 = encode_udp_reflect_response(nonce, v6);
    assert_eq!(decode_udp_reflect_response(&resp6, nonce), Some(v6));
}
