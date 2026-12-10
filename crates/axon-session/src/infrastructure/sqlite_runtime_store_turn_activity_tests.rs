//! 逐轮事实投影：收口批次一次投影出一行，读侧按交互主键取回。
//!
//! 固定三件事：终态里的答案与指标同批落一行、缺行按缺失返回（由读侧回落尾扫）、
//! 同一轮重复投影只更新不重复插入。

use std::sync::atomic::{AtomicU64, Ordering};

use axon_domain::{DaemonSessionId, InteractionId};

use super::SqliteRuntimeStore;
use crate::ports::RuntimeStore as _;

static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn fixture() -> (SqliteRuntimeStore, DaemonSessionId) {
    let directory = axon_test_support::test_temp_path(&format!(
        "turn-activity-{}",
        FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let store = SqliteRuntimeStore::new(directory.join("runtime.sqlite3"));
    store.initialize().expect("初始化");
    let session_id = DaemonSessionId::new("session-turn-activity").expect("session id");
    store
        .create_session(&session_id, ".", 10)
        .expect("create session");
    (store, session_id)
}

fn terminal(interaction_id: &str, answer: &str) -> (String, String) {
    (
        "turn_completed".to_owned(),
        serde_json::json!({
            "interactionId": interaction_id,
            "response": answer,
            "status": "completed",
        })
        .to_string(),
    )
}

fn metrics(interaction_id: &str) -> (String, String) {
    (
        "turn_metrics".to_owned(),
        serde_json::json!({
            "interactionId": interaction_id,
            "activeMs": 1_234,
            "inputTokens": 10,
            "outputTokens": 20,
            "toolCalls": 1,
        })
        .to_string(),
    )
}

#[test]
fn terminal_batch_projects_answer_and_metrics_into_one_row() {
    let (store, session_id) = fixture();
    let interaction_id = InteractionId::new("01TURNACTIVITY000000000001").expect("interaction id");
    let events = [
        terminal(interaction_id.as_str(), "  收口答案  "),
        metrics(interaction_id.as_str()),
    ];
    super::turn_activity_projection::project_turn_activity(&store, &session_id, &events, 42)
        .expect("投影必须成功");

    let found = store
        .turn_activities_for(session_id.as_str(), &[interaction_id.as_str()])
        .expect("读投影");
    let row = found.get(interaction_id.as_str()).expect("必须有一行");
    assert_eq!(
        row.answer_text.as_deref(),
        Some("收口答案"),
        "答案应去首尾空白"
    );
    assert!(row.metrics_json.is_some(), "读数与终态同批落库");
}

#[test]
fn repeated_projection_updates_in_place_and_missing_reads_as_absent() {
    let (store, session_id) = fixture();
    let interaction_id = InteractionId::new("01TURNACTIVITY000000000002").expect("interaction id");
    let events = [
        terminal(interaction_id.as_str(), "第一次"),
        metrics(interaction_id.as_str()),
    ];
    super::turn_activity_projection::project_turn_activity(&store, &session_id, &events, 43)
        .expect("投影必须成功");
    // 同一轮再投影一次（重放、重试）：只更新，不新增行。
    super::turn_activity_projection::project_turn_activity(&store, &session_id, &events, 44)
        .expect("重放必须成功");

    let found = store
        .turn_activities_for(session_id.as_str(), &[interaction_id.as_str(), "01UNKNOWN"])
        .expect("读投影");
    assert_eq!(found.len(), 1, "同一轮只能有一行");
    assert!(!found.contains_key("01UNKNOWN"), "缺行必须显式缺失");
}

#[test]
fn explicit_empty_tool_names_skips_event_log_rescan_and_marks_finalized() {
    let (store, session_id) = fixture();
    let interaction_id = InteractionId::new("01TURNACTIVITY000000000003").expect("interaction id");
    // 在日志里塞入一条 toolCall：如果投影误把 `"toolNames": []` 当成缺失，会回扫日志并读出该工具。
    let mut writer = store.event_log(&session_id).writer().expect("日志写句柄");
    let seq = writer.next_sequence();
    let record = axon_eventlog::RuntimeEventRecord::new(
        seq,
        10,
        axon_eventlog::RuntimeEventKind::Other("wire_event".to_owned()),
        serde_json::json!({
            "interactionId": interaction_id.as_str(),
            "kind": { "type": "toolCall", "payload": { "toolName": "should_not_scan" } }
        }),
    )
    .with_interaction(interaction_id.as_str());
    writer.append_batch(&[record]).expect("写入工具帧");

    let events = [(
        "turn_completed".to_owned(),
        serde_json::json!({
            "interactionId": interaction_id.as_str(),
            "response": "纯文本回复",
            "toolNames": [],
        })
        .to_string(),
    )];
    super::turn_activity_projection::project_turn_activity_at(&store, &session_id, 2, &events, 50)
        .expect("零工具轮投影必须成功");

    let found = store
        .turn_activities_for(session_id.as_str(), &[interaction_id.as_str()])
        .expect("读投影");
    let row = found.get(interaction_id.as_str()).expect("必须有一行");
    assert!(row.tool_names.is_empty(), "显式空数组不得回扫事件日志");
    assert!(row.finalized, "终态必须标记 finalized");
    assert_eq!(
        row.first_seq,
        Some(2),
        "本批覆盖到的序号必须落库：读侧只用它裁剪无归属帧"
    );
    assert_eq!(row.last_seq, Some(2));
}

#[test]
fn standalone_turn_metrics_batch_merges_by_turn_id_and_preserves_answer_and_bounds() {
    let (store, session_id) = fixture();
    let interaction_id = InteractionId::new("01TURNACTIVITY000000000004").expect("interaction id");

    let completed = [(
        "turn_completed".to_owned(),
        serde_json::json!({
            "interactionId": interaction_id.as_str(),
            "response": "已处理",
            "toolNames": ["read_file"],
        })
        .to_string(),
    )];
    super::turn_activity_projection::project_turn_activity_at(
        &store,
        &session_id,
        15,
        &completed,
        65,
    )
    .expect("终态投影");

    // 生产链路里 turn_metrics 独立成批且载荷字段为 turnId。
    let standalone_metrics = [(
        "turn_metrics".to_owned(),
        serde_json::json!({
            "turnId": interaction_id.as_str(),
            "activeMs": 888,
            "inputTokens": 12,
            "outputTokens": 34,
            "toolCalls": 1,
        })
        .to_string(),
    )];
    super::turn_activity_projection::project_turn_activity_at(
        &store,
        &session_id,
        16,
        &standalone_metrics,
        66,
    )
    .expect("独立指标批投影");

    let found = store
        .turn_activities_for(session_id.as_str(), &[interaction_id.as_str()])
        .expect("读投影");
    let row = found.get(interaction_id.as_str()).expect("必须有一行");
    assert_eq!(row.answer_text.as_deref(), Some("已处理"));
    assert_eq!(row.tool_names, vec!["read_file".to_owned()]);
    assert!(
        row.metrics_json.is_some(),
        "独立批次的 turn_metrics 必须合并落库"
    );
    assert!(row.finalized, "收口标记来自终态批，指标批不得清掉它");
    assert_eq!(row.first_seq, Some(15), "跨批边界按 MIN 合并");
    assert_eq!(row.last_seq, Some(16), "跨批边界按 MAX 合并");
}

#[test]
fn incremental_turn_projection_never_truncates_earlier_wire_events_on_replay_or_tail() {
    use crate::ports::EventLogStore as _;

    let (store, session_id) = fixture();
    let host = store
        .claim_host(
            &axon_domain::RuntimeHostId::new("turn-replay-audit").expect("host"),
            1,
            None,
            1,
            60_000,
        )
        .expect("host lease");
    let interaction_id = InteractionId::new("01TURNACTIVITY000000000009").expect("interaction id");

    // 模拟真实生产轮次：无 turn_started，先写 5 条 wire_event，再写 turn_completed，最后独立写 turn_metrics。
    for step in 0..5_u64 {
        store
            .append_attributed_events(
                &session_id,
                &host,
                &interaction_id,
                &[(
                    "wire_event".to_owned(),
                    serde_json::json!({
                        "interactionId": interaction_id.as_str(),
                        "kind": { "type": "toolCall", "payload": { "step": step } },
                    })
                    .to_string(),
                )],
                10 + step,
            )
            .expect("写入过程帧");
    }
    store
        .append_attributed_events(
            &session_id,
            &host,
            &interaction_id,
            &[(
                "turn_completed".to_owned(),
                serde_json::json!({
                    "interactionId": interaction_id.as_str(),
                    "response": "已完成",
                    "toolNames": ["read_file"],
                })
                .to_string(),
            )],
            20,
        )
        .expect("写入终态帧");
    store
        .append_attributed_events(
            &session_id,
            &host,
            &interaction_id,
            &[(
                "turn_metrics".to_owned(),
                serde_json::json!({
                    "turnId": interaction_id.as_str(),
                    "activeMs": 120,
                    "inputTokens": 10,
                    "outputTokens": 20,
                    "toolCalls": 1,
                })
                .to_string(),
            )],
            21,
        )
        .expect("写入指标帧");
    store.drain_for_tests();

    // 正向回放与尾窗都必须完整读到全部 7 条事件（绝不可被 first_seq 截断）。
    let forward = store
        .replay_interaction_events(&session_id, &interaction_id, 0, 100)
        .expect("正向回放");
    assert_eq!(forward.len(), 7, "正向回放不得丢失任何早期 wire_event");
    let tail = store
        .interaction_tail_window(&session_id, &interaction_id, 100)
        .expect("尾窗读取");
    assert_eq!(tail.len(), 7, "尾窗读取不得丢失任何早期 wire_event");

    // 即使表里被写入了偏窄的旧边界 (6, 7)，带标签帧依然受保护、不得被裁剪。
    store
        .with_read_connection(|connection| {
            connection.execute(
                "UPDATE turn_activity SET first_seq = 6, last_seq = 7
                  WHERE session_id = ?1 AND interaction_id = ?2",
                rusqlite::params![session_id.as_str(), interaction_id.as_str()],
            )
        })
        .expect("写入偏窄边界");
    let guarded = store
        .replay_interaction_events(&session_id, &interaction_id, 0, 100)
        .expect("偏窄边界下带标签帧回放");
    assert_eq!(
        guarded.len(),
        7,
        "seq_bounds 只裁无标签帧，带标签帧绝不可被裁掉"
    );
}

#[test]
fn turn_failed_marks_activity_finalized() {
    let (store, session_id) = fixture();
    let interaction_id = InteractionId::new("01TURNACTIVITY000000000005").expect("interaction id");
    let failed = [(
        "turn_failed".to_owned(),
        serde_json::json!({ "interactionId": interaction_id.as_str(), "error": "timeout" })
            .to_string(),
    )];
    super::turn_activity_projection::project_turn_activity_at(&store, &session_id, 30, &failed, 70)
        .expect("失败轮投影");

    let found = store
        .turn_activities_for(session_id.as_str(), &[interaction_id.as_str()])
        .expect("读投影");
    let row = found.get(interaction_id.as_str()).expect("必须有一行");
    assert!(row.finalized, "失败轮必须标记 finalized");
    assert_eq!(row.first_seq, Some(30));
    assert_eq!(row.last_seq, Some(30));
}
