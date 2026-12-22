//! 窗口轮转边界：起跑占位轮的序号，以及「边界被写成 0」的存量快照。

use super::*;

/// 占位轮把换窗边界写成 0 的存量快照：0 等价于「无边界」，已归档轮次会被整段装回来。
///
/// 反向判据：摘掉 `effective_through_sequence` 的反推，这条用例立刻失败。
#[test]
fn zero_through_sequence_does_not_reload_archived_turns() {
    let records = vec![
        session_record("archived-user", "archived-assistant", 100),
        session_record("recent-user", "recent-assistant", 200),
    ];
    let mut detail = thread_detail_from_records(&records).unwrap();
    detail.compacted_history = Some(ThreadCompaction {
        history_json: serde_json::json!([
            {"role": "user", "content": "checkpoint", "cache_excluded": true}
        ])
        .to_string(),
        through_sequence: 0,
        checkpoint_text: "checkpoint".to_owned(),
        // 换窗发生在第二轮进行中：两轮都已起跑，只有第二轮留在窗口里。
        recorded_at_ms: 300,
        boundary: None,
    });

    let history = thread_model_history_json(&detail).unwrap();

    assert!(
        !history.contains("archived-user"),
        "已归档轮次不得重新装回窗口"
    );
    assert!(history.contains("recent-user"), "换窗那轮必须留在窗口里");
}

/// 首轮换窗后追加后续轮次：合法边界 0 不得被当成「无边界」而修正掉。
#[test]
fn zero_through_sequence_stays_valid_when_the_first_turn_opened_the_window() {
    let records = vec![
        session_record("first-user", "first-assistant", 100),
        session_record("later-user", "later-assistant", 300),
    ];
    let mut detail = thread_detail_from_records(&records).unwrap();
    detail.compacted_history = Some(ThreadCompaction {
        history_json: serde_json::json!([
            {"role": "user", "content": "checkpoint", "cache_excluded": true}
        ])
        .to_string(),
        through_sequence: 0,
        checkpoint_text: "checkpoint".to_owned(),
        // 换窗发生在第一轮进行中：第一轮是首个可见轮次，后续轮次本来就该可见。
        recorded_at_ms: 150,
        boundary: None,
    });

    let history = thread_model_history_json(&detail).unwrap();

    assert!(
        history.contains("first-user"),
        "首轮换窗时第一轮必须保留，不得被当成无边界修正掉"
    );
    assert!(
        history.contains("later-user"),
        "换窗之后产生的轮次必须继续可见"
    );
}

/// 整条 thread 只有一轮时，边界 0 是合法值：那一轮自己就是首个可见轮次。
#[test]
fn zero_through_sequence_stays_valid_for_single_turn_thread() {
    let record = session_record("only-user", "only-assistant", 100);
    let mut detail = thread_detail_from_records(&[record]).unwrap();
    detail.compacted_history = Some(ThreadCompaction {
        history_json: serde_json::json!([
            {"role": "user", "content": "checkpoint", "cache_excluded": true}
        ])
        .to_string(),
        through_sequence: 0,
        checkpoint_text: "checkpoint".to_owned(),
        recorded_at_ms: 200,
        boundary: None,
    });

    let history = thread_model_history_json(&detail).unwrap();

    assert!(
        history.contains("only-user"),
        "单轮会话的边界 0 必须保留该轮"
    );
}

/// 换窗安装的边界必须等于本轮收口时会拿到的轮序，而不是占位轮上的 0。
///
/// 反向判据：把 `install_active_compaction_projection` 改回 `current.sequence` 即失败。
#[test]
fn compaction_projection_writes_the_sequence_the_turn_will_close_with() {
    let root = temp_root("compaction-boundary");
    std::fs::create_dir_all(&root).unwrap();
    let service = ThreadService::new(JsonlThreadEventStore);
    let thread_id = "thread-boundary";
    let record = session_record("历史提问", "历史回答", 400);
    service
        .start_empty_thread(
            &root,
            StartEmptyThreadCommand {
                thread_id: thread_id.to_owned(),
                session_root_id: thread_id.to_owned(),
                parent_thread_id: None,
                forked_from_thread_id: None,
                source: ThreadSource::CliRun,
                ephemeral: false,
                settings: settings_from_record(&record),
                created_at_ms: 400,
            },
        )
        .unwrap();

    // 两条已收口轮次：序号 0、1。
    for sequence in 0..2_u64 {
        let turn = Turn {
            turn_id: format!("{thread_id}-turn-assistant:{sequence}"),
            ..turn_from_record(&record, sequence).unwrap()
        };
        service
            .append_turn_at_tail(
                &root,
                AppendTurnCommand {
                    thread_id: thread_id.to_owned(),
                    recorded_at_ms: 500 + sequence,
                    turn,
                },
            )
            .unwrap();
    }

    // 起跑占位轮：序号恒为 0，与已收口的 Turn 0 撞号。
    let placeholder = Turn {
        turn_id: format!("{thread_id}-turn-assistant-job-1"),
        status: TurnStatus::Active,
        ..turn_from_record(&record, 0).unwrap()
    };
    let placeholder_item_count = u64::try_from(placeholder.history_items.len()).unwrap();
    service
        .append_turn_at_tail(
            &root,
            AppendTurnCommand {
                thread_id: thread_id.to_owned(),
                recorded_at_ms: 600,
                turn: placeholder,
            },
        )
        .unwrap();

    let expected_sequence = thread_event_sequence_snapshot(&root, thread_id).unwrap();
    let through_sequence = install_active_compaction_projection(
        &root,
        thread_id,
        "assistant-job-1",
        expected_sequence,
        ThreadCompaction {
            history_json: "[]".to_owned(),
            through_sequence: 0,
            checkpoint_text: "checkpoint".to_owned(),
            recorded_at_ms: 700,
            boundary: None,
        },
    )
    .unwrap();

    assert_eq!(
        through_sequence, 2,
        "边界必须是本轮收口后的轮序（max+1），而不是占位轮的 0"
    );

    // 轮内断点必须随投影一起落盘：恢复侧靠它只接续快照之后的部分，而不是整轮重放。
    let detail = service.read_thread(&root, thread_id).unwrap();
    let boundary = detail
        .compacted_history
        .expect("压缩投影必须落盘")
        .boundary
        .expect("换窗投影必须写入轮内断点");
    assert_eq!(
        boundary.turn_id,
        format!("{thread_id}-turn-assistant-job-1")
    );
    assert_eq!(boundary.item_count, placeholder_item_count);
    assert_eq!(boundary.provider_turn_id, None);
}

/// 起跑镜像必须当场定序：占位轮不再是 0，换窗边界因此有既成事实可引用。
///
/// 反向判据：把起跑分支改回原样（不赋 sequence），这条用例立刻失败。
#[test]
fn start_mirror_assigns_the_turn_sequence_up_front() {
    let root = temp_root("start-sequence");
    std::fs::create_dir_all(&root).unwrap();
    let service = ThreadService::new(JsonlThreadEventStore);
    let thread_id = "thread-start-seq";
    let record = session_record("历史提问", "历史回答", 400);
    service
        .start_empty_thread(
            &root,
            StartEmptyThreadCommand {
                thread_id: thread_id.to_owned(),
                session_root_id: thread_id.to_owned(),
                parent_thread_id: None,
                forked_from_thread_id: None,
                source: ThreadSource::CliRun,
                ephemeral: false,
                settings: settings_from_record(&record),
                created_at_ms: 400,
            },
        )
        .unwrap();
    let done = Turn {
        turn_id: format!("{thread_id}-turn-assistant:done"),
        ..turn_from_record(&record, 0).unwrap()
    };
    service
        .append_turn_at_tail(
            &root,
            AppendTurnCommand {
                thread_id: thread_id.to_owned(),
                recorded_at_ms: 500,
                turn: done,
            },
        )
        .unwrap();

    let detail = service.read_thread(&root, thread_id).unwrap();
    let running = Turn {
        turn_id: format!("{thread_id}-turn-assistant:running"),
        status: TurnStatus::Active,
        ..turn_from_record(&record, 0).unwrap()
    };
    mirror_existing_turn(&service, &root, thread_id, &detail, running, &record).unwrap();

    let after = service.read_thread(&root, thread_id).unwrap();
    let started = after
        .turns
        .iter()
        .find(|turn| turn.turn_id.ends_with("assistant:running"))
        .expect("起跑镜像必须写入本轮");
    assert_eq!(
        started.sequence, 1,
        "起跑镜像必须当场把轮序定成 max+1，不能留 0"
    );
}

/// 边界越过全部轮次时回退到最新轮：换窗那轮没收口，照边界过滤会清空整条历史。
///
/// 反向判据：去掉 `effective_through_sequence` 的越界回退，这条用例立刻失败
/// （真机现场：边界 40 而最大轮序 39，可见轮次 0 条，模型把已经做过的事重做一遍）。
#[test]
fn boundary_beyond_every_turn_falls_back_to_the_latest_turn() {
    let records = vec![
        session_record("archived-user", "archived-assistant", 100),
        session_record("latest-user", "latest-assistant", 200),
    ];
    let mut detail = thread_detail_from_records(&records).unwrap();
    detail.compacted_history = Some(ThreadCompaction {
        history_json: serde_json::json!([
            {"role": "user", "content": "checkpoint", "cache_excluded": true}
        ])
        .to_string(),
        through_sequence: 5,
        checkpoint_text: "checkpoint".to_owned(),
        recorded_at_ms: 300,
        boundary: None,
    });

    let history = thread_model_history_json(&detail).unwrap();

    assert!(
        history.contains("latest-user"),
        "边界越过全部轮次时必须保留最新一轮，不能把窗口交接到空历史"
    );
}

/// 未定序残留轮必须补号并收口，否则换窗边界永远比真实轮次差一拍。
///
/// 反向判据：去掉 `number_unnumbered_turns` 的调用，这条用例拿到的仍是 seq=0。
#[test]
fn unnumbered_residual_turns_get_sequenced_and_settled() {
    let root = temp_root("unnumbered-turns");
    std::fs::create_dir_all(&root).unwrap();
    let service = ThreadService::new(JsonlThreadEventStore);
    let thread_id = "thread-unnumbered";
    let record = session_record("问题", "回答", 400);
    service
        .start_empty_thread(
            &root,
            StartEmptyThreadCommand {
                thread_id: thread_id.to_owned(),
                session_root_id: thread_id.to_owned(),
                parent_thread_id: None,
                forked_from_thread_id: None,
                source: ThreadSource::CliRun,
                ephemeral: false,
                settings: settings_from_record(&record),
                created_at_ms: 400,
            },
        )
        .unwrap();

    let first = Turn {
        turn_id: format!("{thread_id}-turn-assistant:first"),
        ..turn_from_record(&record, 0).unwrap()
    };
    service
        .append_turn_at_tail(
            &root,
            AppendTurnCommand {
                thread_id: thread_id.to_owned(),
                recorded_at_ms: 500,
                turn: first,
            },
        )
        .unwrap();

    // 残留：起跑写了但没收口，序号仍是 0，与首轮撞号。
    let orphan = Turn {
        turn_id: format!("{thread_id}-turn-assistant:orphan"),
        status: TurnStatus::Active,
        ..turn_from_record(&record, 0).unwrap()
    };
    service
        .append_turn_at_tail(
            &root,
            AppendTurnCommand {
                thread_id: thread_id.to_owned(),
                recorded_at_ms: 600,
                turn: orphan,
            },
        )
        .unwrap();

    let detail = service.read_thread(&root, thread_id).unwrap();
    let numbered = number_unnumbered_turns(&service, &root, thread_id, &detail).unwrap();
    assert_eq!(numbered, 1, "只给首轮之外的未定序轮补号");

    let after = service.read_thread(&root, thread_id).unwrap();
    let settled = after
        .turns
        .iter()
        .find(|turn| turn.turn_id.ends_with("assistant:orphan"))
        .expect("残留轮仍在");
    assert_eq!(settled.sequence, 1, "补号从 max+1 开始");
    assert_eq!(
        settled.status,
        TurnStatus::Interrupted,
        "停在 Active 的残留必须收成 Interrupted"
    );
}

/// 起跑占位轮（序号恒为 0）不参与轮序计算：换窗边界不会因此退化成 0。
///
/// 这是 `next_sequence` 自身的口径；接线层的反向判据在
/// `compaction_projection_writes_the_sequence_the_turn_will_close_with`。
#[test]
fn next_sequence_skips_the_placeholder_turn() {
    let records = vec![
        session_record("第一轮", "答完了", 100),
        session_record("第二轮", "答完了", 200),
    ];
    let mut detail = thread_detail_from_records(&records).unwrap();
    assert_eq!(detail.turns.len(), 2);
    assert_eq!(detail.turns[1].sequence, 1);

    let mut placeholder = detail.turns[0].clone();
    placeholder.turn_id = "thread-turn-placeholder".to_owned();
    placeholder.sequence = 0;
    detail.turns.push(placeholder);

    assert_eq!(
        super::super::mirror_turn::next_sequence(&detail, Some("thread-turn-placeholder")),
        2,
        "占位轮必须被排除，边界取本轮收口后的轮序"
    );
}

/// CAS 冲突重试不得把轮内断点前移：并发追加的项必须留在断点之后可重放。
#[test]
fn cas_retry_keeps_the_boundary_pinned_to_the_first_snapshot() {
    let root = temp_root("cas-pinned-boundary");
    std::fs::create_dir_all(&root).unwrap();
    let service = ThreadService::new(JsonlThreadEventStore);
    let thread_id = "thread-cas-boundary";
    let record = session_record("历史提问", "历史回答", 400);
    service
        .start_empty_thread(
            &root,
            StartEmptyThreadCommand {
                thread_id: thread_id.to_owned(),
                session_root_id: thread_id.to_owned(),
                parent_thread_id: None,
                forked_from_thread_id: None,
                source: ThreadSource::CliRun,
                ephemeral: false,
                settings: settings_from_record(&record),
                created_at_ms: 400,
            },
        )
        .unwrap();
    let turn_id = format!("{thread_id}-turn-assistant-job-1");
    let placeholder = Turn {
        turn_id: turn_id.clone(),
        status: TurnStatus::Active,
        ..turn_from_record(&record, 0).unwrap()
    };
    let original_items = placeholder.history_items.len();
    service
        .append_turn_at_tail(
            &root,
            AppendTurnCommand {
                thread_id: thread_id.to_owned(),
                recorded_at_ms: 500,
                turn: placeholder,
            },
        )
        .unwrap();

    let prepared = prepare_active_compaction_projection(
        &root,
        thread_id,
        "assistant-job-1",
        ThreadCompaction {
            history_json: "[]".to_owned(),
            through_sequence: 0,
            checkpoint_text: "checkpoint".to_owned(),
            recorded_at_ms: 700,
            boundary: None,
        },
    )
    .unwrap();
    let pinned_item_count = prepared
        .compaction
        .boundary
        .as_ref()
        .expect("首份快照必须写入断点")
        .item_count;
    assert_eq!(pinned_item_count, u64::try_from(original_items).unwrap());
    let pinned_compaction = prepared.compaction.clone();
    let through_sequence = prepared.through_sequence;

    // 快照读取后并发追加一项：旧序号安装必冲突，重试必须沿用首份断点。
    service
        .append_turn_items(
            &root,
            axon_session::AppendTurnItemsCommand {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.clone(),
                items: vec![axon_session::ThreadHistoryItem::InjectedContext {
                    sequence: 99,
                    part_id: "ctx-after-snapshot".to_owned(),
                    message_json: "{}".to_owned(),
                }],
                recorded_at_ms: 800,
            },
        )
        .unwrap();
    assert!(
        install_prepared_active_compaction(&root, thread_id, prepared.expected_sequence, prepared,)
            .is_err(),
        "过期序号安装必须触发 CAS 冲突"
    );
    let retry_sequence = thread_event_sequence_snapshot(&root, thread_id).unwrap();
    install_pinned_active_compaction(
        &root,
        thread_id,
        retry_sequence,
        pinned_compaction,
        through_sequence,
    )
    .unwrap();

    let detail = service.read_thread(&root, thread_id).unwrap();
    let compaction = detail.compacted_history.expect("压缩投影必须落盘");
    assert_eq!(
        compaction.boundary.expect("断点必须落盘").item_count,
        pinned_item_count,
        "重试不得把并发追加项标进已覆盖范围"
    );
    let turn = detail
        .turns
        .iter()
        .find(|turn| turn.turn_id == turn_id)
        .expect("边界轮仍在");
    assert_eq!(turn.history_items.len(), original_items + 1);
    assert!(turn.history_items.iter().any(|item| matches!(
        item,
        axon_session::ThreadHistoryItem::InjectedContext { part_id, .. }
            if part_id == "ctx-after-snapshot"
    )));
    let _ = std::fs::remove_dir_all(root);
}

/// 崩溃续跑复用同一 turn 时，起跑必须把下一个 provider 轮号接在既有历史之后，避免撞号。
#[test]
fn resumed_active_turn_exposes_next_provider_turn_epoch() {
    let root = temp_root("resume-provider-epoch");
    std::fs::create_dir_all(&root).unwrap();
    let config_path = root.join("config.toml");
    let service = ThreadService::new(JsonlThreadEventStore);
    let mut record = session_record_with_tools();
    // 清掉回执让该轮仍处于 Active（存在未结算工具调用），模拟崩溃后续跑同一 turn。
    record.tool_receipts.clear();
    record.turn_events = vec![tool_started_event_for_turn(
        7,
        "tool-part:search",
        "call-search",
    )];
    let existing = turn_from_record(&record, 0).unwrap();
    assert_eq!(existing.status, axon_session::TurnStatus::Active);
    assert_eq!(
        existing
            .history_items
            .iter()
            .filter_map(|item| item.provider_turn_id())
            .max(),
        Some(7)
    );
    service
        .start_empty_thread(
            &root,
            StartEmptyThreadCommand {
                thread_id: record.session_id.clone(),
                session_root_id: record.session_id.clone(),
                parent_thread_id: None,
                forked_from_thread_id: None,
                source: ThreadSource::CliRun,
                ephemeral: false,
                settings: settings_from_record(&record),
                created_at_ms: record.created_at_ms,
            },
        )
        .unwrap();
    service
        .start_turn(
            &root,
            StartTurnCommand {
                thread_id: record.session_id.clone(),
                recorded_at_ms: record.created_at_ms,
                turn: existing,
            },
        )
        .unwrap();

    let next = mirror_session_started(&config_path, &record).unwrap();
    assert_eq!(next, Some(8), "续跑必须从既有最大轮号之后编号");
    let _ = std::fs::remove_dir_all(root);
}
