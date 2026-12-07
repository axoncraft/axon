use super::*;
use std::io::{Read, Write};
use std::net::TcpListener as StdTcpListener;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::Message as ServerWsMessage;

fn sample_item(seq: u64, notice_id: &str) -> MobilePushInboxItem {
    MobilePushInboxItem {
        seq,
        notice_id: notice_id.to_owned(),
        kind: "turn_completed".to_owned(),
        title: "Axon 任务完成".to_owned(),
        body: "点击查看".to_owned(),
        deep_link: format!("axon://session/s1?seq={seq}"),
        privacy_mode: "redacted".to_owned(),
        session_id: "s1".to_owned(),
        created_at_ms: 1000 + seq,
    }
}

#[test]
fn backoff_schedule_clamps_to_120_seconds() {
    assert_eq!(backoff_duration(1), Duration::from_secs(2));
    assert_eq!(backoff_duration(2), Duration::from_secs(5));
    assert_eq!(backoff_duration(3), Duration::from_secs(15));
    assert_eq!(backoff_duration(4), Duration::from_secs(30));
    assert_eq!(backoff_duration(5), Duration::from_secs(60));
    assert_eq!(backoff_duration(6), Duration::from_secs(120));
    assert_eq!(backoff_duration(10), Duration::from_secs(120));
}

#[tokio::test]
async fn push_ws_handshake_maps_409_and_401_immediately() {
    for (status, expected) in [
        (409_u16, PushWsSessionOutcome::PushDisabled),
        (401_u16, PushWsSessionOutcome::Unauthorized),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ = tokio_tungstenite::accept_hdr_async(
                stream,
                |_req: &Request, _resp: Response| -> Result<Response, ErrorResponse> {
                    let mut err = ErrorResponse::new(Some("rejected".to_owned()));
                    *err.status_mut() = StatusCode::from_u16(status).unwrap();
                    Err(err)
                },
            )
            .await;
        });

        let (_tx, rx) = watch::channel(false);
        let outcome = run_push_ws_session(
            &format!("ws://{addr}"),
            Some("secret"),
            0,
            PushStreamConfig::production(),
            rx,
            |_| {},
        )
        .await;
        assert_eq!(outcome, expected);
    }
}

#[tokio::test]
async fn push_ws_receives_notice_exchanges_ping_pong_and_exits_on_push_disabled_frame() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_query = Arc::new(Mutex::new(String::new()));
    let seen_query_srv = Arc::clone(&seen_query);

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_hdr_async(
            stream,
            move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                *seen_query_srv.lock().unwrap() = req.uri().to_string();
                Ok(resp)
            },
        )
        .await
        .unwrap();

        let notice = json!({
            "type": "notice",
            "notice": sample_item(42, "turn:s1:i9:completed"),
        })
        .to_string();
        ws.send(ServerWsMessage::Text(notice.into())).await.unwrap();

        let ping = ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert!(ping.contains("\"type\":\"ping\""));
        let pong = json!({
            "type": "pong",
            "latestSeq": 42,
            "serverAtMs": 2000,
        })
        .to_string();
        ws.send(ServerWsMessage::Text(pong.into())).await.unwrap();

        let disabled = json!({
            "type": "error",
            "code": "push_disabled",
            "error": "disabled",
        })
        .to_string();
        ws.send(ServerWsMessage::Text(disabled.into()))
            .await
            .unwrap();
    });

    let (_tx, rx) = watch::channel(false);
    let mut received = Vec::new();
    let cfg = PushStreamConfig {
        connect_timeout: Duration::from_secs(3),
        ping_interval: Duration::from_millis(30),
        pong_deadline: Duration::from_secs(3),
    };
    let outcome = run_push_ws_session(
        &format!("ws://{addr}"),
        Some("tok-1"),
        41,
        cfg,
        rx,
        |item| received.push(item),
    )
    .await;

    assert_eq!(outcome, PushWsSessionOutcome::PushDisabled);
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].seq, 42);
    assert_eq!(
        *seen_query.lock().unwrap(),
        "/api/v1/mobile/push/ws?afterSeq=41"
    );
}

#[tokio::test]
async fn push_ws_disconnects_when_pong_deadline_expires() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        // Keep connection open and silent without replying pong.
        while let Some(Ok(_)) = ws.next().await {}
    });

    let (_tx, rx) = watch::channel(false);
    let cfg = PushStreamConfig {
        connect_timeout: Duration::from_secs(3),
        ping_interval: Duration::from_millis(30),
        pong_deadline: Duration::from_millis(160),
    };
    let outcome = run_push_ws_session(&format!("ws://{addr}"), None, 0, cfg, rx, |_| {}).await;
    assert!(matches!(outcome, PushWsSessionOutcome::Disconnected(_)));
}

#[test]
fn sync_push_inbox_once_dedups_and_advances_cursor() {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let body = json!({
        "pushEnabled": true,
        "latestSeq": 9,
        "items": [
            sample_item(7, "notice-7"),
            sample_item(8, "notice-8"),
        ]
    })
    .to_string();

    std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0_u8; 1024];
            let _ = stream.read(&mut req_buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
        }
    });

    let dir = std::env::temp_dir().join(format!("axon-push-sync-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let store = MobilePushCursorStore::open(dir.join("mobile-push-state.json"));
    assert!(store.record_consumed("prof-1", Some(6), "notice-7"));

    let mut emitted = Vec::new();
    let out1 = sync_push_inbox_once(
        &format!("http://{addr}"),
        Some("tok"),
        "prof-1",
        &store,
        |item| emitted.push(item.notice_id.clone()),
    );
    assert_eq!(
        out1,
        PushInboxSyncOutcome::Synced {
            received: 2,
            newly_seen: 1,
            latest_seq: 9
        }
    );
    assert_eq!(emitted, vec!["notice-8".to_owned()]);
    assert_eq!(store.last_acked_seq("prof-1"), 9);

    let mut emitted2 = Vec::new();
    let out2 = sync_push_inbox_once(
        &format!("http://{addr}"),
        Some("tok"),
        "prof-1",
        &store,
        |item| emitted2.push(item.notice_id.clone()),
    );
    assert_eq!(
        out2,
        PushInboxSyncOutcome::Synced {
            received: 2,
            newly_seen: 0,
            latest_seq: 9
        }
    );
    assert!(emitted2.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}
