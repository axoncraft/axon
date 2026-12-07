use super::*;
use crate::infrastructure::mobile_push_inbox::MobilePushInbox;
use axon_domain::DaemonSessionId;

#[test]
fn dispatches_push_even_when_active_subscribers_present() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(MobilePushStore::open(dir.path()).unwrap());
    let inbox = Arc::new(MobilePushInbox::open(dir.path()).unwrap());
    let dispatcher = MobilePushDispatcher::new_with_store_and_inbox(
        store,
        MobilePushDispatcherConfig {
            enabled: true,
            ..MobilePushDispatcherConfig::default()
        },
        None,
        Some(Arc::clone(&inbox)),
    );
    let record = SessionEventRecord {
        session_id: DaemonSessionId::new("sess-active-desktop").unwrap(),
        sequence: 1,
        generation: "gen-1".to_owned(),
        event_type: "turn_completed".to_owned(),
        payload_json: json!({
            "interactionId": "int-1",
            "status": "completed",
            "response": "机密正文不应在 redacted 模式外泄"
        })
        .to_string(),
        emitted_at_ms: 1,
    };
    dispatcher.on_session_event(&record, 2);
    assert!(
        !dispatcher
            .dedup
            .lock()
            .unwrap()
            .accept_if_new("turn:sess-active-desktop:int-1:completed")
    );
    let (latest, items) = inbox.list_after(0, 10, None);
    assert_eq!(latest, 1);
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].notice_id,
        "turn:sess-active-desktop:int-1:completed"
    );
    assert_eq!(items[0].privacy_mode, "redacted");
    assert!(!items[0].body.contains("机密正文"));
}

#[test]
fn reconfigure_hot_reloads_enabled_and_privacy_mode() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(MobilePushStore::open(dir.path()).unwrap());
    let inbox = Arc::new(MobilePushInbox::open(dir.path()).unwrap());
    let dispatcher = MobilePushDispatcher::new_with_store_and_inbox(
        store,
        MobilePushDispatcherConfig::default(),
        None,
        Some(Arc::clone(&inbox)),
    );
    assert!(!dispatcher.enabled());
    assert_eq!(dispatcher.default_privacy_mode(), PushPrivacyMode::Redacted);

    let before = SessionEventRecord {
        session_id: DaemonSessionId::new("sess-hot").unwrap(),
        sequence: 1,
        generation: "gen-1".to_owned(),
        event_type: "turn_completed".to_owned(),
        payload_json: json!({
            "interactionId": "int-before",
            "status": "completed"
        })
        .to_string(),
        emitted_at_ms: 1,
    };
    dispatcher.on_session_event(&before, 0);
    assert_eq!(inbox.latest_seq(), 0);

    dispatcher.reconfigure(MobilePushDispatcherConfig {
        enabled: true,
        default_privacy_mode: PushPrivacyMode::Summary,
        ..MobilePushDispatcherConfig::default()
    });
    assert!(dispatcher.enabled());
    assert_eq!(dispatcher.default_privacy_mode(), PushPrivacyMode::Summary);

    let after = SessionEventRecord {
        session_id: DaemonSessionId::new("sess-hot").unwrap(),
        sequence: 2,
        generation: "gen-1".to_owned(),
        event_type: "turn_completed".to_owned(),
        payload_json: json!({
            "interactionId": "int-after",
            "status": "completed",
            "response": "热更新后支持摘要"
        })
        .to_string(),
        emitted_at_ms: 2,
    };
    dispatcher.on_session_event(&after, 1);
    let (_, items) = inbox.list_after(0, 10, None);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].privacy_mode, "summary");
    assert!(items[0].body.contains("热更新后支持摘要"));
}

#[test]
fn send_test_push_for_actor_writes_scoped_inbox_item() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(MobilePushStore::open(dir.path()).unwrap());
    let inbox = Arc::new(MobilePushInbox::open(dir.path()).unwrap());
    let dispatcher = MobilePushDispatcher::new_with_store_and_inbox(
        store,
        MobilePushDispatcherConfig {
            enabled: true,
            default_privacy_mode: PushPrivacyMode::Redacted,
            ..MobilePushDispatcherConfig::default()
        },
        None,
        Some(Arc::clone(&inbox)),
    );

    let (notice_id, inbox_seq, outcomes) = dispatcher.send_test_push_for_actor(
        Some("key-alice"),
        &[],
        Some("测试标题"),
        Some("敏感测试正文"),
    );
    assert!(notice_id.starts_with("test:"));
    assert_eq!(inbox_seq, Some(1));
    assert!(outcomes.is_empty());

    let (_, alice_items) = inbox.list_after(0, 10, Some("key-alice"));
    assert_eq!(alice_items.len(), 1);
    assert_eq!(alice_items[0].kind, "test");
    assert_eq!(alice_items[0].title, "测试标题");
    assert!(!alice_items[0].body.contains("敏感测试正文"));

    let (_, bob_items) = inbox.list_after(0, 10, Some("key-bob"));
    assert!(bob_items.is_empty());
}

#[test]
fn dedup_ring_and_hmac_signature_work_deterministically() {
    let mut ring = NoticeDedupRing::default();
    assert!(ring.accept_if_new("turn:s:1:completed"));
    assert!(!ring.accept_if_new("turn:s:1:completed"));

    let sig = compute_hmac_sha256_header("top-secret", br#"{"hello":"world"}"#);
    assert!(sig.starts_with("sha256="));
    assert_eq!(sig.len(), 7 + 64);
}

#[test]
fn disabled_dispatcher_ignores_events_and_blocks_ssrf_targets() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(MobilePushStore::open(dir.path()).unwrap());
    let dispatcher = MobilePushDispatcher::new(store, MobilePushDispatcherConfig::default());
    assert!(!dispatcher.enabled());

    let record = SessionEventRecord {
        session_id: DaemonSessionId::new("sess-disabled").unwrap(),
        sequence: 1,
        generation: "gen-1".to_owned(),
        event_type: "turn_completed".to_owned(),
        payload_json: json!({
            "interactionId": "int-off",
            "status": "completed"
        })
        .to_string(),
        emitted_at_ms: 1,
    };
    dispatcher.on_session_event(&record, 0);
    assert!(
        dispatcher
            .dedup
            .lock()
            .unwrap()
            .accept_if_new("turn:sess-disabled:int-off:completed")
    );

    let internal_device = MobilePushDeviceRecord {
        device_id: "ssrf-test".to_owned(),
        device_name: "SSRF".to_owned(),
        platform: "webhook".to_owned(),
        provider: PushProvider::Webhook,
        token: "https://169.254.169.254/latest/meta-data".to_owned(),
        webhook_secret: None,
        privacy_mode: None,
        owner_key_id: None,
        registered_at_ms: 1,
        updated_at_ms: 1,
    };
    let (_, outcomes) = dispatcher.send_test_push(&[internal_device], None, None);
    assert_eq!(outcomes.len(), 1);
    assert!(!outcomes[0].ok);
    assert!(
        !outcomes[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("169.254.169.254")
    );
}
