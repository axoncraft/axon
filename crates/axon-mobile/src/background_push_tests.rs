use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_store(tag: &str) -> (PathBuf, MobilePushCursorStore) {
    let dir = std::env::temp_dir().join(format!(
        "axon-bg-push-{tag}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let store = MobilePushCursorStore::open(dir.join("mobile-push-state.json"));
    (dir, store)
}

fn make_item(seq: u64, notice_id: &str) -> MobilePushInboxItem {
    MobilePushInboxItem {
        seq,
        notice_id: notice_id.to_owned(),
        kind: "turn_completed".to_owned(),
        title: "Axon 任务完成".to_owned(),
        body: "有新回复，点击查看".to_owned(),
        deep_link: format!("axon://session/s1?seq={seq}"),
        privacy_mode: "redacted".to_owned(),
        session_id: "s1".to_owned(),
        created_at_ms: 10_000 + seq,
    }
}

#[test]
fn process_inbox_item_suppresses_foreground_dedups_and_isolates_profiles() {
    let (dir, store) = temp_store("foreground-dedup");
    let emitted = AtomicUsize::new(0);

    let item1 = make_item(10, "turn:bg-test:i1:completed");
    let out1 = process_inbox_item_with_state(&item1, "profile-a", &store, true, true, |_| {
        emitted.fetch_add(1, Ordering::Relaxed);
    });
    assert_eq!(out1, BackgroundItemOutcome::SuppressedForeground);
    assert_eq!(emitted.load(Ordering::Relaxed), 0);
    assert_eq!(store.last_acked_seq("profile-a"), 10);

    // 同一 noticeId 切回后台再次到达不得重弹。
    let out_dup = process_inbox_item_with_state(&item1, "profile-a", &store, false, true, |_| {
        emitted.fetch_add(1, Ordering::Relaxed);
    });
    assert_eq!(out_dup, BackgroundItemOutcome::Duplicate);
    assert_eq!(emitted.load(Ordering::Relaxed), 0);

    // 后台且开启开关时正常下发原生通知。
    let item2 = make_item(11, "turn:bg-test:i2:completed");
    let out2 = process_inbox_item_with_state(&item2, "profile-a", &store, false, true, |_| {
        emitted.fetch_add(1, Ordering::Relaxed);
    });
    assert_eq!(out2, BackgroundItemOutcome::Dispatched);
    assert_eq!(emitted.load(Ordering::Relaxed), 1);
    assert_eq!(store.last_acked_seq("profile-a"), 11);

    // 关闭开关时推进游标但不弹窗，且不影响另一个档案游标。
    let item3 = make_item(12, "turn:bg-test:i3:completed");
    let out3 = process_inbox_item_with_state(&item3, "profile-b", &store, false, false, |_| {
        emitted.fetch_add(1, Ordering::Relaxed);
    });
    assert_eq!(out3, BackgroundItemOutcome::SuppressedDisabled);
    assert_eq!(emitted.load(Ordering::Relaxed), 1);
    assert_eq!(store.last_acked_seq("profile-b"), 12);
    assert_eq!(store.last_acked_seq("profile-a"), 11);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn network_switched_forces_reconnect_without_waking_push_disabled_quiet() {
    assert!(is_force_reconnect_reason("network_switched"));
    assert!(is_force_reconnect_reason("network_available"));
    assert!(!is_wake_reason("network_switched"));
    assert!(!is_wake_reason("network_available"));

    assert!(is_wake_reason("app_foregrounded"));
    assert!(!is_force_reconnect_reason("app_foregrounded"));
}
