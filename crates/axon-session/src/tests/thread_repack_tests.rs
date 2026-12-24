//! 历史 item 帧合并的回归：重复帧折成一条，投影语义必须逐字段不变。

use super::{root, settings, turn};
use crate::{
    AppendTurnCommand, AppendTurnItemsCommand, FailTurnCommand, JsonlThreadEventStore,
    StartEmptyThreadCommand, StartTurnCommand, ThreadEvent, ThreadEventStore as _,
    ThreadHistoryItem, ThreadHistoryStatus, ThreadItemRepackOutcome, ThreadService, ThreadSource,
    TurnStatus,
};
use axon_domain::RuntimeFailure;

fn tool_call_item(sequence: u64) -> ThreadHistoryItem {
    ThreadHistoryItem::ToolCall {
        sequence,
        provider_turn_id: 0,
        part_id: "tool-part-repack".to_owned(),
        tool_call_id: "1".to_owned(),
        operation_id: "operation-repack".to_owned(),
        provider_call_id: "call-repack".to_owned(),
        tool_name: "builtin.read_file".to_owned(),
        input: r#"{"path":"Cargo.toml"}"#.into(),
        status: ThreadHistoryStatus::Completed,
        provider_metadata: None,
    }
}

#[test]
fn repack_thread_items_folds_duplicate_item_frames_without_changing_projection() {
    let root = root("repack-items");
    let service = ThreadService::new(JsonlThreadEventStore);
    service
        .start_empty_thread(
            &root,
            StartEmptyThreadCommand {
                thread_id: "thread-repack".to_owned(),
                session_root_id: "thread-repack".to_owned(),
                parent_thread_id: None,
                forked_from_thread_id: None,
                source: ThreadSource::CliRun,
                ephemeral: false,
                settings: settings(),
                created_at_ms: 100,
            },
        )
        .unwrap();
    service
        .start_turn(
            &root,
            StartTurnCommand {
                thread_id: "thread-repack".to_owned(),
                recorded_at_ms: 110,
                turn: turn("active-repack", 0, TurnStatus::Active),
            },
        )
        .unwrap();
    assert_eq!(
        service
            .plan_thread_item_repack(&root, "thread-repack")
            .unwrap(),
        ThreadItemRepackOutcome::SkippedActive,
        "仍有 active turn 的 thread 不得重写"
    );
    // 五步反复重发同一身份、只换序号：正是写放大在 thread 里留下的形态。
    for step in 0..5_u64 {
        service
            .append_turn_items(
                &root,
                AppendTurnItemsCommand {
                    thread_id: "thread-repack".to_owned(),
                    turn_id: "active-repack".to_owned(),
                    items: vec![tool_call_item(step + 2)],
                    recorded_at_ms: 120 + step,
                },
            )
            .unwrap();
    }
    let failure = RuntimeFailure::new(
        "provider_protocol",
        "provider_tool_call_incomplete",
        "provider failed",
        140,
    );
    service
        .fail_turn(
            &root,
            FailTurnCommand {
                thread_id: "thread-repack".to_owned(),
                turn_id: "active-repack".to_owned(),
                failure,
                recorded_at_ms: 140,
            },
        )
        .unwrap();

    let before_records = JsonlThreadEventStore.read_all(&root).unwrap();
    assert_eq!(before_records.len(), 2 + 5 + 1);
    let before_detail = service.read_thread(&root, "thread-repack").unwrap();
    assert_eq!(
        service
            .plan_thread_item_repack(&root, "thread-repack")
            .unwrap(),
        ThreadItemRepackOutcome::Candidate(crate::ThreadItemRepackPlan {
            records_before: 8,
            records_after: 4,
            dropped_item_events: 4,
        })
    );
    assert!(service.repack_thread_items(&root, "thread-repack").unwrap());

    let after_records = JsonlThreadEventStore.read_all(&root).unwrap();
    assert_eq!(after_records.len(), 2 + 1 + 1);
    assert_eq!(
        service.read_thread(&root, "thread-repack").unwrap(),
        before_detail,
        "合并只允许改事件形态，投影必须逐字段一致"
    );
    assert_eq!(
        service
            .plan_thread_item_repack(&root, "thread-repack")
            .unwrap(),
        ThreadItemRepackOutcome::Clean
    );
    assert!(!service.repack_thread_items(&root, "thread-repack").unwrap());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn fail_active_turn_writes_pending_items_and_terminal_without_full_reread() {
    let root = root("fail-active-turn");
    let service = ThreadService::new(JsonlThreadEventStore);
    service
        .start_empty_thread(
            &root,
            StartEmptyThreadCommand {
                thread_id: "thread-fail-active".to_owned(),
                session_root_id: "thread-fail-active".to_owned(),
                parent_thread_id: None,
                forked_from_thread_id: None,
                source: ThreadSource::CliRun,
                ephemeral: false,
                settings: settings(),
                created_at_ms: 100,
            },
        )
        .unwrap();
    service
        .start_turn(
            &root,
            StartTurnCommand {
                thread_id: "thread-fail-active".to_owned(),
                recorded_at_ms: 110,
                turn: turn("active-fail", 0, TurnStatus::Active),
            },
        )
        .unwrap();
    let items = vec![ThreadHistoryItem::ToolCall {
        sequence: 2,
        provider_turn_id: 0,
        part_id: "tool-part-fail".to_owned(),
        tool_call_id: "1".to_owned(),
        operation_id: "operation-1".to_owned(),
        provider_call_id: "call-1".to_owned(),
        tool_name: "builtin.read_file".to_owned(),
        input: r#"{"path":"Cargo.toml"}"#.into(),
        status: ThreadHistoryStatus::Completed,
        provider_metadata: None,
    }];
    let failure = RuntimeFailure::new(
        "provider_protocol",
        "provider_tool_call_incomplete",
        "provider failed",
        130,
    );
    service
        .fail_active_turn(
            &root,
            "thread-fail-active",
            "active-fail",
            items,
            failure.clone(),
            140,
        )
        .unwrap();

    let records = JsonlThreadEventStore.read_all(&root).unwrap();
    assert_eq!(records.len(), 4);
    assert!(matches!(
        &records[2].event,
        ThreadEvent::TurnItemsAppended { turn_id, items }
            if turn_id == "active-fail" && items.len() == 1
    ));
    assert!(matches!(
        &records[3].event,
        ThreadEvent::TurnFailed { turn_id, failure: actual }
            if turn_id == "active-fail" && actual == &failure
    ));
    let detail = service.read_thread(&root, "thread-fail-active").unwrap();
    assert_eq!(detail.turns.len(), 1);
    assert_eq!(detail.turns[0].status, TurnStatus::Failed);
    assert_eq!(detail.turns[0].history_items.len(), 3);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn repack_does_not_merge_item_frames_across_turn_started_reset() {
    let root = root("repack-segments");
    let service = ThreadService::new(JsonlThreadEventStore);
    service
        .start_empty_thread(
            &root,
            StartEmptyThreadCommand {
                thread_id: "thread-segments".to_owned(),
                session_root_id: "thread-segments".to_owned(),
                parent_thread_id: None,
                forked_from_thread_id: None,
                source: ThreadSource::CliRun,
                ephemeral: false,
                settings: settings(),
                created_at_ms: 100,
            },
        )
        .unwrap();
    service
        .start_turn(
            &root,
            StartTurnCommand {
                thread_id: "thread-segments".to_owned(),
                recorded_at_ms: 110,
                turn: turn("active-segments", 0, TurnStatus::Active),
            },
        )
        .unwrap();
    for step in 0..3_u64 {
        service
            .append_turn_items(
                &root,
                AppendTurnItemsCommand {
                    thread_id: "thread-segments".to_owned(),
                    turn_id: "active-segments".to_owned(),
                    items: vec![tool_call_item(step + 2)],
                    recorded_at_ms: 111 + step,
                },
            )
            .unwrap();
    }
    // TurnCompleted 会用该 turn 快照整体替换轮次，把前一段 history_items 清空。
    service
        .append_turn(
            &root,
            AppendTurnCommand {
                thread_id: "thread-segments".to_owned(),
                recorded_at_ms: 200,
                turn: turn("active-segments", 0, TurnStatus::Completed),
            },
        )
        .unwrap();
    service
        .start_turn(
            &root,
            StartTurnCommand {
                thread_id: "thread-segments".to_owned(),
                recorded_at_ms: 205,
                turn: turn("active-segments", 0, TurnStatus::Active),
            },
        )
        .unwrap();
    for step in 0..3_u64 {
        service
            .append_turn_items(
                &root,
                AppendTurnItemsCommand {
                    thread_id: "thread-segments".to_owned(),
                    turn_id: "active-segments".to_owned(),
                    items: vec![tool_call_item(step + 12)],
                    recorded_at_ms: 211 + step,
                },
            )
            .unwrap();
    }
    service
        .fail_turn(
            &root,
            FailTurnCommand {
                thread_id: "thread-segments".to_owned(),
                turn_id: "active-segments".to_owned(),
                failure: RuntimeFailure::new(
                    "provider_protocol",
                    "provider_tool_call_incomplete",
                    "provider failed",
                    300,
                ),
                recorded_at_ms: 300,
            },
        )
        .unwrap();
    assert_eq!(
        service
            .plan_thread_item_repack(&root, "thread-segments")
            .unwrap(),
        ThreadItemRepackOutcome::Candidate(crate::ThreadItemRepackPlan {
            records_before: 11,
            records_after: 7,
            dropped_item_events: 4,
        })
    );
    let before = service.read_thread(&root, "thread-segments").unwrap();
    assert_eq!(before.turns[0].history_items.len(), 3);
    assert!(
        service
            .repack_thread_items(&root, "thread-segments")
            .unwrap()
    );
    let after = service.read_thread(&root, "thread-segments").unwrap();
    assert_eq!(after, before);
    let _ = std::fs::remove_dir_all(root);
}
