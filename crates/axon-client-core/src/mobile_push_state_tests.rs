use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_state_path(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "axon-push-state-{tag}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let _ = fs::create_dir_all(&dir);
    dir.join(PUSH_STATE_FILE_NAME)
}

#[test]
fn cursor_store_isolates_profiles_and_persists_across_reopen() {
    let path = temp_state_path("isolate");
    let store = MobilePushCursorStore::open(path.clone());

    assert_eq!(store.last_acked_seq("host-a"), 0);
    assert!(store.record_consumed("host-a", Some(12), "turn:s1:i1:completed"));
    assert!(!store.record_consumed("host-a", Some(12), "turn:s1:i1:completed"));
    assert!(store.record_consumed("host-b", Some(3), "turn:s1:i1:completed"));

    assert_eq!(store.last_acked_seq("host-a"), 12);
    assert_eq!(store.last_acked_seq("host-b"), 3);

    store.advance_seq("host-a", 19);
    let reopened = MobilePushCursorStore::open(path.clone());
    assert_eq!(reopened.last_acked_seq("host-a"), 19);
    assert_eq!(reopened.last_acked_seq("host-b"), 3);
    assert!(reopened.has_delivered("host-a", "turn:s1:i1:completed"));
    assert!(reopened.has_delivered("host-b", "turn:s1:i1:completed"));

    reopened.clear_profile("host-b");
    assert_eq!(reopened.last_acked_seq("host-b"), 0);
    assert!(!reopened.has_delivered("host-b", "turn:s1:i1:completed"));
    assert_eq!(reopened.last_acked_seq("host-a"), 19);

    let _ = fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn cursor_store_evicts_oldest_notice_ids_beyond_cap() {
    let path = temp_state_path("fifo");
    let store = MobilePushCursorStore::open(path.clone());

    for index in 0..(MAX_DELIVERED_NOTICE_IDS_PER_PROFILE + 10) {
        let seq = u64::try_from(index + 1).unwrap_or(1);
        assert!(store.record_consumed("host-a", Some(seq), &format!("notice-{index}")));
    }

    assert!(!store.has_delivered("host-a", "notice-0"));
    assert!(!store.has_delivered("host-a", "notice-9"));
    assert!(store.has_delivered("host-a", "notice-10"));
    assert!(store.has_delivered(
        "host-a",
        &format!("notice-{}", MAX_DELIVERED_NOTICE_IDS_PER_PROFILE + 9)
    ));
    assert_eq!(
        store.last_acked_seq("host-a"),
        u64::try_from(MAX_DELIVERED_NOTICE_IDS_PER_PROFILE + 10).unwrap_or(0)
    );

    let _ = fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn cursor_store_recovers_safely_from_corrupt_json() {
    let path = temp_state_path("corrupt");
    fs::write(&path, "{not valid json").unwrap();

    let store = MobilePushCursorStore::open(path.clone());
    assert_eq!(store.last_acked_seq("host-a"), 0);
    assert!(store.record_consumed("host-a", Some(5), "notice-5"));
    assert_eq!(store.last_acked_seq("host-a"), 5);

    let backup = PathBuf::from(format!("{}.corrupt", path.display()));
    assert!(backup.exists());

    let _ = fs::remove_dir_all(path.parent().unwrap());
}
