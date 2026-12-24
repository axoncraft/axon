//! 交互历史页的按键取帧契约：一页只解压目标交互自己的帧。
//!
//! 与 `gateway_replay_tests.rs` 分开成文：那边锁定的是「回放补齐到 durable 尾」与
//! 订阅游标，这里只锁定历史页的取帧范围与续读游标。

use super::*;
use axon_domain::{
    AudienceContext, AudienceKind, DisclosurePolicy, InteractionId, InteractionRecord,
    InteractionSource, ReplyRoute, RuntimeHostId, ScopeRef, SessionRuntimeStatus,
};
use axon_session::{EventLogStore as _, InteractionStore, RuntimeStore, SqliteRuntimeStore};

/// 两个交互共用同一条会话：会话标识由作用域、受众与路由派生，这三项相同即是同一车道。
struct Fixture {
    store: SqliteRuntimeStore,
    host: axon_session::DaemonHostRecord,
    session_id: axon_domain::DaemonSessionId,
    first: InteractionId,
    second: InteractionId,
}

fn fixture(directory: &std::path::Path) -> Fixture {
    let store = SqliteRuntimeStore::new(directory.join("runtime.sqlite3"));
    let host = store
        .claim_host(
            &RuntimeHostId::new("interaction-page-host").expect("Host ID"),
            1,
            None,
            10,
            10_000,
        )
        .expect("注册 Host");
    let first = InteractionId::new("interaction-page-first").expect("首个交互");
    let second = InteractionId::new("interaction-page-second").expect("第二个交互");
    let mut session_id = None;
    for interaction_id in [&first, &second] {
        let record = InteractionRecord::new(
            axon_domain::DaemonSessionId::new("01J8XQ7K3M4N5P6Q7R8S9T0V1W").expect("合法会话 ID"),
            interaction_id.clone(),
            InteractionSource::new("desktop", format!("message-{}", interaction_id.as_str()))
                .expect("有效来源"),
            ScopeRef::workspace("workspace-interaction-page").expect("有效作用域"),
            AudienceContext::new(AudienceKind::Private, DisclosurePolicy::PrivateOnly),
            ReplyRoute::new("desktop", "workbench-interaction-page").expect("有效路由"),
            "按键取帧",
            12,
        )
        .expect("Interaction 有效");
        let derived = crate::application::primary_session_id_for_interaction(&record)
            .expect("由 Interaction 派生会话");
        if session_id.is_none() {
            store
                .create_session(&derived, ".", 10)
                .expect("创建 Session");
            store
                .set_session_status(&derived, &host, SessionRuntimeStatus::Running, 11)
                .expect("启动 Session");
            session_id = Some(derived);
        }
        store.append(&record).expect("写入 Interaction");
    }
    Fixture {
        store,
        host,
        session_id: session_id.expect("会话已创建"),
        first,
        second,
    }
}

/// 领取一次 processing lease：同一交互只有一份租约，交错写入必须复用它。
fn claim_lease(fixture: &Fixture, interaction_id: &InteractionId) -> String {
    fixture
        .store
        .claim_processing_by_id(interaction_id, 20, 10_000)
        .expect("领取不应失败")
        .expect("应有 processing lease")
        .lease_token
        .clone()
}

/// 给一条交互追加 `count` 条事件（每次都带归属列，走真实写入路径）。
fn append_events(
    fixture: &Fixture,
    interaction_id: &InteractionId,
    lease_token: &str,
    count: u64,
    base: u64,
) {
    for offset in 0..count {
        fixture
            .store
            .append_interaction_events(
                &fixture.session_id,
                &fixture.host,
                interaction_id,
                lease_token,
                &[(
                    "wire_event".to_owned(),
                    format!(
                        "{{\"interactionId\":\"{}\",\"offset\":{offset}}}",
                        interaction_id.as_str()
                    ),
                )],
                base.saturating_add(offset),
            )
            .expect("追加目标交互事件");
    }
}

#[test]
fn history_page_pages_only_the_target_interaction() {
    let directory = axon_test_support::test_temp_dir();
    let fixture = fixture(directory.path());
    let first_lease = claim_lease(&fixture, &fixture.first);
    let second_lease = claim_lease(&fixture, &fixture.second);
    // 两条交互交替写入：整条会话里帧是交错的，按键取帧必须仍然只返回目标交互。
    append_events(&fixture, &fixture.first, &first_lease, 6, 30);
    append_events(&fixture, &fixture.second, &second_lease, 6, 40);
    append_events(&fixture, &fixture.first, &first_lease, 6, 50);

    let mut after = 0_u64;
    let mut seen = Vec::new();
    let mut pages = 0_u32;
    loop {
        let page = interaction_history_page(&fixture.store, &fixture.first, after, 5, false)
            .expect("历史页");
        pages = pages.saturating_add(1);
        assert!(pages <= 6, "续读必须有界，实际 {pages} 页");
        let payloads: Vec<&str> = page
            .events
            .iter()
            .map(|event| event.payload_json.as_str())
            .collect();
        for payload in payloads {
            assert!(
                payload.contains(fixture.first.as_str()),
                "历史页不得混入别条交互的帧：{payload}"
            );
            assert!(
                !payload.contains(fixture.second.as_str()),
                "历史页不得混入别条交互的帧：{payload}"
            );
        }
        seen.push(page.events.len());
        after = page.next_after;
        if !page.has_more {
            break;
        }
    }

    assert_eq!(
        seen.iter().sum::<usize>(),
        12,
        "两条交互各写 6 条，目标交互必须恰好翻出 12 条：{seen:?}"
    );
    assert_eq!(
        *seen.last().expect("至少一页"),
        2,
        "最后一页应只剩 2 条，{seen:?}"
    );
}

#[test]
fn history_page_reports_no_more_when_the_interaction_is_short() {
    let directory = axon_test_support::test_temp_dir();
    let fixture = fixture(directory.path());
    let first_lease = claim_lease(&fixture, &fixture.first);
    let second_lease = claim_lease(&fixture, &fixture.second);
    append_events(&fixture, &fixture.first, &first_lease, 3, 30);
    // 别条交互在目标交互之后写了很多帧：整会话尾序号远大于目标交互的末条，
    // 历史页的 has_more 必须按目标交互判断，不能拿整会话尾序号猜。
    append_events(&fixture, &fixture.second, &second_lease, 20, 60);

    let page =
        interaction_history_page(&fixture.store, &fixture.first, 0, 50, false).expect("历史页");
    assert_eq!(page.events.len(), 3);
    assert!(
        !page.has_more,
        "目标交互已经到底，后续帧属于别条交互，不得再要求续读"
    );
    assert_eq!(
        page.next_after, 3,
        "末页不足 limit 条时 next_after 仍须停在本页最后一条事件序号上"
    );
    assert!(
        page.tail_cursor.is_some(),
        "末页不足 limit 条时同样必须给出实时尾游标"
    );
    assert!(
        page.tail_sequence > page.next_after,
        "整会话尾序号确实更大，说明 has_more 不是由它推导的"
    );
}

#[test]
fn tail_page_compacts_thousands_of_usage_updates_in_single_pass() {
    let directory = axon_test_support::test_temp_dir();
    let fixture = fixture(directory.path());
    let lease = claim_lease(&fixture, &fixture.first);
    let mut batch: Vec<(String, String)> = Vec::new();
    batch.push((
        "wire_event".to_owned(),
        format!(
            r#"{{"interactionId":"{}","kind":{{"type":"toolCall","payload":{{"toolName":"shell"}}}}}}"#,
            fixture.first.as_str()
        ),
    ));
    for idx in 0..4_500_u64 {
        batch.push((
            "wire_event".to_owned(),
            format!(
                r#"{{"interactionId":"{}","kind":{{"type":"usageUpdate","payload":{{"inputTokens":{idx},"outputTokens":{idx}}}}}}}"#,
                fixture.first.as_str()
            ),
        ));
    }
    batch.push((
        "wire_event".to_owned(),
        format!(
            r#"{{"interactionId":"{}","kind":{{"type":"assistantMessage","payload":{{"partId":"a1","content":"最终回复","delta":false}}}}}}"#,
            fixture.first.as_str()
        ),
    ));
    batch.push((
        "turn_completed".to_owned(),
        format!(
            r#"{{"interactionId":"{}","response":"最终回复"}}"#,
            fixture.first.as_str()
        ),
    ));
    fixture
        .store
        .append_interaction_events(
            &fixture.session_id,
            &fixture.host,
            &fixture.first,
            &lease,
            &batch,
            100,
        )
        .expect("批量写入万帧冗余用量轮次");

    let page = interaction_history_page(&fixture.store, &fixture.first, 0, 50, true)
        .expect("压缩尾窗应一次读完");
    assert!(
        !page.has_earlier,
        "4500 条冗余 usageUpdate 折叠后远小于 limit=50，不得触发前段翻页"
    );
    assert_eq!(
        page.events.len(),
        4,
        "应精确保留 toolCall + 末条 usageUpdate + assistantMessage + turn_completed"
    );
    assert!(
        page.events[1].payload_json.contains("\"inputTokens\":4499"),
        "连续 usageUpdate 必须保留最后一条：{}",
        page.events[1].payload_json
    );
    assert_eq!(page.next_after, 4_503);
    assert!(page.tail_cursor.is_some());
}

#[test]
fn history_page_compacts_running_tool_snapshots_and_keeps_final_receipt() {
    let directory = axon_test_support::test_temp_dir();
    let fixture = fixture(directory.path());
    let lease = claim_lease(&fixture, &fixture.first);
    let preview = "x".repeat(8 * 1024);
    let part_id = "tool-part:stream:snapshot";
    let mut batch: Vec<(String, String)> = Vec::new();
    batch.push((
        "wire_event".to_owned(),
        serde_json::json!({
            "interactionId": fixture.first.as_str(),
            "kind": {
                "type": "toolCall",
                "payload": {
                    "partId": part_id,
                    "toolCallId": "call-1",
                    "toolName": "builtin.shell_command",
                    "toolKind": "shell",
                    "summary": "跑长命令"
                }
            }
        })
        .to_string(),
    ));
    const SNAPSHOTS: usize = 600;
    for index in 0..SNAPSHOTS {
        batch.push((
            "wire_event".to_owned(),
            serde_json::json!({
                "interactionId": fixture.first.as_str(),
                "kind": {
                    "type": "toolResult",
                    "payload": {
                        "partId": part_id,
                        "toolCallId": "call-1",
                        "toolName": "builtin.shell_command",
                        "toolKind": "shell",
                        "status": "running",
                        "stream": "stdout",
                        "sequence": index,
                        "summary": preview,
                        "outputPreview": preview
                    }
                }
            })
            .to_string(),
        ));
    }
    batch.push((
        "wire_event".to_owned(),
        serde_json::json!({
            "interactionId": fixture.first.as_str(),
            "kind": {
                "type": "toolResult",
                "payload": {
                    "partId": part_id,
                    "toolCallId": "call-1",
                    "toolName": "builtin.shell_command",
                    "toolKind": "shell",
                    "status": "completed",
                    "summary": "命令完成"
                }
            }
        })
        .to_string(),
    ));
    let raw_bytes: usize = batch.iter().map(|(_, payload)| payload.len()).sum();
    fixture
        .store
        .append_interaction_events(
            &fixture.session_id,
            &fixture.host,
            &fixture.first,
            &lease,
            &batch,
            100,
        )
        .expect("写入长输出轮次");

    let page =
        interaction_history_page(&fixture.store, &fixture.first, 0, 2_000, false).expect("历史页");
    assert_eq!(
        page.events.len(),
        2,
        "运行中快照折叠后只剩 toolCall 与完成回执：{:?}",
        page.events
            .iter()
            .map(|event| event.payload_json.len())
            .collect::<Vec<_>>()
    );
    assert!(
        page.events[1]
            .payload_json
            .contains("\"status\":\"completed\""),
        "完成回执必须保留"
    );
    assert!(
        !page
            .events
            .iter()
            .any(|event| event.payload_json.contains("\"status\":\"running\"")),
        "被覆盖的运行中快照不得再下发"
    );
    let emitted_bytes: usize = page
        .events
        .iter()
        .map(|event| event.payload_json.len())
        .sum();
    assert!(
        emitted_bytes.saturating_mul(100) < raw_bytes,
        "压缩必须带来两个数量级的载荷收敛：原始 {raw_bytes} 字节，压缩后 {emitted_bytes} 字节"
    );
    assert!(!page.has_more);

    // 尾窗路径同样折叠；窗口之外仍有更早帧时如实标 has_earlier。
    let tail =
        interaction_history_page(&fixture.store, &fixture.first, 0, 200, true).expect("尾窗");
    assert!(tail.has_earlier, "尾窗切片外仍有更早帧");
    assert!(
        tail.events
            .iter()
            .all(|event| !event.payload_json.contains("\"status\":\"running\"")),
        "尾窗同样不得下发被覆盖的运行中快照"
    );
    assert!(
        tail.events
            .iter()
            .any(|event| event.payload_json.contains("\"status\":\"completed\"")),
        "尾窗必须保留完成回执"
    );
}

#[test]
fn history_page_enforces_byte_budget_and_resumes_without_loss() {
    let directory = axon_test_support::test_temp_dir();
    let fixture = fixture(directory.path());
    let lease = claim_lease(&fixture, &fixture.first);
    const TOTAL: usize = 450;
    let preview = "y".repeat(8 * 1024);
    let batch: Vec<(String, String)> = (0..TOTAL)
        .map(|index| {
            (
                "wire_event".to_owned(),
                serde_json::json!({
                    "interactionId": fixture.first.as_str(),
                    "kind": {
                        "type": "toolResult",
                        "payload": {
                            "partId": format!("tool-part:bulk:{index:04}"),
                            "toolCallId": format!("call-{index:04}"),
                            "status": "completed",
                            "summary": preview
                        }
                    }
                })
                .to_string(),
            )
        })
        .collect();
    fixture
        .store
        .append_interaction_events(
            &fixture.session_id,
            &fixture.host,
            &fixture.first,
            &lease,
            &batch,
            100,
        )
        .expect("写入唯一大帧轮次");

    let mut after = 0_u64;
    let mut sequences = Vec::new();
    let mut pages = 0_usize;
    loop {
        let page = interaction_history_page(&fixture.store, &fixture.first, after, 2_000, false)
            .expect("历史页");
        pages += 1;
        assert!(pages <= 8, "字节预算分页必须有界，实际 {pages} 页");
        let estimated: usize = page
            .events
            .iter()
            .map(|event| {
                super::history_compaction::estimated_history_event_bytes(
                    event.event_type.len(),
                    event.payload_json.len(),
                )
            })
            .sum();
        assert!(
            page.events.len() == 1
                || estimated <= super::history_compaction::MAX_HISTORY_PAGE_BYTES,
            "单页估算字节越出预算（{} 条 / {estimated} 字节）",
            page.events.len()
        );
        for event in &page.events {
            let cursor: serde_json::Value =
                serde_json::from_str(event.cursor.as_deref().expect("事件游标"))
                    .expect("游标应为 JSON");
            sequences.push(cursor["sequence"].as_u64().expect("游标序号"));
        }
        after = page.next_after;
        if !page.has_more {
            break;
        }
    }

    assert!(pages >= 2, "450 条 8KB 帧必须触发字节预算提前封页");
    assert_eq!(
        sequences,
        (1..=TOTAL as u64).collect::<Vec<_>>(),
        "按 nextAfter 续读必须恰好取回全部事件，不重不漏"
    );
    assert_eq!(after, TOTAL as u64);

    // 尾窗路径同样受字节预算约束：保留尾部、裁掉最早若干帧并如实标记 has_earlier。
    let tail =
        interaction_history_page(&fixture.store, &fixture.first, 0, 2_000, true).expect("尾窗");
    assert!(
        tail.events.len() < TOTAL,
        "整段唯一大帧超过单页预算时尾窗必须裁剪"
    );
    assert!(
        tail.has_earlier,
        "尾窗因字节预算裁掉最早帧时必须标记还有更早帧"
    );
    let tail_sequences: Vec<u64> = tail
        .events
        .iter()
        .map(|event| {
            let cursor: serde_json::Value =
                serde_json::from_str(event.cursor.as_deref().expect("事件游标"))
                    .expect("游标应为 JSON");
            cursor["sequence"].as_u64().expect("游标序号")
        })
        .collect();
    assert_eq!(
        tail_sequences.last().copied(),
        Some(TOTAL as u64),
        "尾窗必须保留最后一帧"
    );
    let tail_estimated: usize = tail
        .events
        .iter()
        .map(|event| {
            super::history_compaction::estimated_history_event_bytes(
                event.event_type.len(),
                event.payload_json.len(),
            )
        })
        .sum();
    assert!(
        tail_estimated <= super::history_compaction::MAX_HISTORY_PAGE_BYTES,
        "尾窗估算字节越出预算：{tail_estimated}"
    );
}
