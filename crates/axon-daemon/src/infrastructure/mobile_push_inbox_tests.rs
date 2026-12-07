use super::*;

fn draft(id: &str, session: &str) -> MobilePushInboxDraft {
    MobilePushInboxDraft {
        notice_id: id.to_owned(),
        kind: "turn_completed".to_owned(),
        title: "Axon 任务完成".to_owned(),
        body: "本轮任务已有结果，点击回到会话查看。".to_owned(),
        deep_link: format!("axon://session/{session}"),
        privacy_mode: "redacted".to_owned(),
        session_id: session.to_owned(),
    }
}

#[test]
fn caps_at_200_items_preserves_monotonic_seq_across_reopen_and_dedups() {
    let dir = tempfile::TempDir::new().unwrap();
    let inbox = MobilePushInbox::open(dir.path()).unwrap();
    assert_eq!(inbox.latest_seq(), 0);

    let base_now = 1_700_000_000_000_u64;
    for idx in 1..=205 {
        let item = inbox
            .push_at_ms(draft(&format!("n-{idx}"), "sess-a"), None, base_now + idx)
            .unwrap();
        assert_eq!(item.seq, idx);
    }
    assert_eq!(inbox.latest_seq(), 205);

    // 重复写入未过期 notice_id 应幂等返回且不推进 seq
    let dup = inbox
        .push_at_ms(draft("n-200", "sess-a"), None, base_now + 206)
        .unwrap();
    assert_eq!(dup.seq, 200);
    assert_eq!(inbox.latest_seq(), 205);

    let (latest, items) = inbox.list_after_at_ms(0, MAX_INBOX_ITEMS, None, base_now + 206);
    assert_eq!(latest, 205);
    assert_eq!(items.len(), MAX_INBOX_ITEMS);
    assert_eq!(items.first().unwrap().seq, 6);
    assert_eq!(items.last().unwrap().seq, 205);

    // 重新从磁盘打开：seq 继续从 206 递增，严禁回退
    let reopened = MobilePushInbox::open_path(inbox.path().to_path_buf()).unwrap();
    assert_eq!(reopened.latest_seq(), 205);
    let next = reopened
        .push_at_ms(draft("n-206", "sess-a"), None, base_now + 207)
        .unwrap();
    assert_eq!(next.seq, 206);
}

#[test]
fn expires_items_after_24h_ttl_and_isolates_owner_keys() {
    let dir = tempfile::TempDir::new().unwrap();
    let inbox = MobilePushInbox::open(dir.path()).unwrap();
    let t0 = 1_700_000_000_000_u64;

    let shared = inbox
        .push_at_ms(draft("shared-1", "sess-1"), None, t0)
        .unwrap();
    let alice_only = inbox
        .push_at_ms(
            draft("alice-test", "test"),
            Some("key-alice".to_owned()),
            t0 + 10,
        )
        .unwrap();
    let bob_only = inbox
        .push_at_ms(
            draft("bob-test", "test"),
            Some("key-bob".to_owned()),
            t0 + 20,
        )
        .unwrap();
    assert_eq!(shared.seq, 1);
    assert_eq!(alice_only.seq, 2);
    assert_eq!(bob_only.seq, 3);

    // SuperAdmin 可见全部 3 条；Alice 仅见 shared + alice-test；Bob 仅见 shared + bob-test
    let (_, admin_items) = inbox.list_after_at_ms(0, 50, None, t0 + 30);
    assert_eq!(admin_items.len(), 3);
    let (_, alice_items) = inbox.list_after_at_ms(0, 50, Some("key-alice"), t0 + 30);
    assert_eq!(
        alice_items
            .iter()
            .map(|i| i.notice_id.as_str())
            .collect::<Vec<_>>(),
        vec!["shared-1", "alice-test"]
    );
    let (_, bob_items) = inbox.list_after_at_ms(0, 50, Some("key-bob"), t0 + 30);
    assert_eq!(
        bob_items
            .iter()
            .map(|i| i.notice_id.as_str())
            .collect::<Vec<_>>(),
        vec!["shared-1", "bob-test"]
    );

    // 超过 24 小时后过滤掉过期条目，但 latest_seq 仍保持 3 不回退
    let expired_now = t0 + INBOX_ITEM_TTL_MS + 100;
    let (latest_after_ttl, after_ttl) = inbox.list_after_at_ms(0, 50, None, expired_now);
    assert_eq!(latest_after_ttl, 3);
    assert!(after_ttl.is_empty());

    // 过期后再次 push 分配 seq = 4
    let fresh = inbox
        .push_at_ms(draft("fresh-after-ttl", "sess-2"), None, expired_now)
        .unwrap();
    assert_eq!(fresh.seq, 4);
}
