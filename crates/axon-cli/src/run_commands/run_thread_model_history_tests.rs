use super::*;

fn user_value(text: &str) -> serde_json::Value {
    serde_json::json!({"role": "user", "content": text})
}

/// 多步 turn 中途换窗后，续接部分的首条提问与摘要尾部同文时只保留一条。
#[test]
fn repeated_leading_user_is_dropped_once() {
    let previous = vec![user_value("同一句提问")];
    let recent = vec![
        AgentModelMessage::text("user", "同一句提问"),
        AgentModelMessage::text("assistant", "回答"),
    ];
    let kept = drop_repeated_leading_user(&previous, recent);
    assert_eq!(kept.len(), 1, "重复的用户提问必须只留一条");
    assert_eq!(kept[0].role, "assistant");
}

/// 不同提问、非 user 开头、或空内容都不判重，宁可保留也不误删用户输入。
#[test]
fn non_matching_leading_message_is_kept() {
    let previous = vec![user_value("另一句提问")];
    let different = vec![AgentModelMessage::text("user", "新提问")];
    assert_eq!(
        drop_repeated_leading_user(&previous, different).len(),
        1,
        "内容不同的提问不得被丢弃"
    );

    let assistant_first = vec![AgentModelMessage::text("assistant", "继续")];
    assert_eq!(
        drop_repeated_leading_user(&previous, assistant_first).len(),
        1,
        "首条不是 user 时不得丢弃"
    );

    let empty = vec![AgentModelMessage::text("user", "")];
    assert_eq!(
        drop_repeated_leading_user(&[user_value("")], empty).len(),
        1,
        "空内容不得参与判重"
    );
}

/// 换窗那轮的注入块与提问已经进了摘要尾部时，续接部分必须整段剔除。
#[test]
fn repeated_leading_injected_context_and_user_are_dropped_together() {
    let injected = AgentModelMessage::context(
        "developer",
        "<clock-context>2026-12-10 22:00:00</clock-context>",
    );
    let user = AgentModelMessage::text("user", "同一句提问");
    let previous = vec![
        serde_json::to_value(&injected).expect("注入块序列化"),
        serde_json::to_value(&user).expect("提问序列化"),
    ];
    let recent = vec![injected, user, AgentModelMessage::text("assistant", "回答")];

    let kept = drop_repeated_leading_user(&previous, recent);

    assert_eq!(kept.len(), 1, "重复的注入块与提问必须整段剔除");
    assert_eq!(kept[0].role, "assistant");
}

/// 注入块字节不同（时钟戳变化）时不得整段剔除：新注入是这一轮的真实输入。
#[test]
fn changed_injected_context_bytes_are_kept() {
    let previous = vec![
        serde_json::to_value(AgentModelMessage::context(
            "developer",
            "<clock-context>2026-12-10 21:00:00</clock-context>",
        ))
        .expect("注入块序列化"),
        serde_json::to_value(AgentModelMessage::text("user", "同一句提问")).expect("提问序列化"),
    ];
    let recent = vec![
        AgentModelMessage::context(
            "developer",
            "<clock-context>2026-12-10 22:00:00</clock-context>",
        ),
        AgentModelMessage::text("user", "同一句提问"),
    ];

    assert_eq!(
        drop_repeated_leading_user(&previous, recent).len(),
        2,
        "注入块字节不同时不得整体剔除"
    );
}

/// 无工具轮次的推理块不得被重建成 assistant 正文。
#[test]
fn reasoning_without_tool_batch_is_not_projected_as_assistant_message() {
    let turn = Turn {
        turn_id: "turn-reasoning".to_owned(),
        sequence: 0,
        started_at_ms: 1_000,
        completed_at_ms: Some(2_000),
        interrupted_at_ms: None,
        status: axon_session::TurnStatus::Completed,
        failure: None,
        token_usage_json: None,
        history_items: vec![
            ThreadHistoryItem::UserMessage {
                sequence: 0,
                part_id: "u-0".to_owned(),
                content: "看一下这个模块".to_owned(),
                local_images: Vec::new(),
                local_files: Vec::new(),
                provider_metadata: None,
            },
            ThreadHistoryItem::Reasoning {
                sequence: 1,
                provider_turn_id: 7,
                part_id: "r-0".to_owned(),
                reasoning_id: "rs-0".to_owned(),
                content: "轮内推理，从未作为正文发出".to_owned(),
                provider_metadata: None,
            },
            ThreadHistoryItem::AssistantMessage {
                sequence: 2,
                part_id: "a-0".to_owned(),
                content: "最终答复".to_owned(),
                provider_metadata: None,
            },
        ],
    };

    let messages = model_messages_from_turn(&turn);

    assert_eq!(
        messages.len(),
        2,
        "重建条数必须与轮内实际发送一致：user + 最终答复"
    );
    assert_eq!(messages[1].content, "最终答复");
    assert!(
        messages
            .iter()
            .all(|message| !message.content.contains("轮内推理")),
        "推理块不得伪造成 assistant 正文"
    );
}

#[test]
fn collect_turn_model_messages_never_folds_across_turns() {
    let make_turn = |seq: u64| Turn {
        turn_id: format!("turn-{seq}"),
        sequence: seq,
        started_at_ms: seq * 1000,
        completed_at_ms: Some(seq * 1000 + 10),
        interrupted_at_ms: None,
        status: axon_session::TurnStatus::Completed,
        failure: None,
        token_usage_json: None,
        history_items: vec![
            ThreadHistoryItem::UserMessage {
                sequence: 0,
                part_id: format!("u-{seq}"),
                content: format!("第 {seq} 轮"),
                local_images: Vec::new(),
                local_files: Vec::new(),
                provider_metadata: None,
            },
            ThreadHistoryItem::ToolCall {
                sequence: 1,
                provider_turn_id: 1,
                part_id: format!("tc-{seq}"),
                tool_call_id: format!("call-{seq}"),
                operation_id: format!("op-{seq}"),
                provider_call_id: format!("call-{seq}"),
                tool_name: "builtin.read_file".to_owned(),
                input: axon_domain::ToolCallInput::json(serde_json::json!({"path": "src/lib.rs"})),
                status: ThreadHistoryStatus::Completed,
                provider_metadata: None,
            },
            ThreadHistoryItem::ToolResult {
                sequence: 2,
                provider_turn_id: 1,
                part_id: format!("tc-{seq}"),
                tool_call_id: format!("call-{seq}"),
                operation_id: format!("op-{seq}"),
                provider_call_id: format!("call-{seq}"),
                tool_name: "builtin.read_file".to_owned(),
                content: String::new(),
                status: ThreadHistoryStatus::Completed,
                receipt: Some(Box::new(axon_session::ThreadHistoryReceipt {
                    status: ThreadHistoryStatus::Completed,
                    summary: "x".repeat(900),
                    metadata: Some(serde_json::json!({
                        "path": "src/lib.rs",
                        "page": {"lineStart": 1, "lineEnd": 40}
                    })),
                    output_ref: None,
                    error_type: None,
                    remote_trigger_allowed: false,
                    filesystem_write_performed: false,
                    duration_ms: None,
                })),
                provider_metadata: None,
            },
            ThreadHistoryItem::AssistantMessage {
                sequence: 3,
                part_id: format!("a-{seq}"),
                content: format!("答复 {seq}"),
                provider_metadata: None,
            },
        ],
    };

    let six_turns: Vec<Turn> = (0..6).map(make_turn).collect();
    let seven_turns: Vec<Turn> = (0..7).map(make_turn).collect();
    let empty = BTreeSet::new();
    let six_msgs = collect_turn_model_messages(&six_turns, &empty);
    let seven_msgs = collect_turn_model_messages(&seven_turns, &empty);

    assert_eq!(six_msgs.len(), 24);
    assert_eq!(
        &seven_msgs[..24],
        &six_msgs[..],
        "续接一轮只能追加：上一轮消息必须逐字节留作前缀"
    );
    for turn_idx in 0..6 {
        let tool_msg = &six_msgs[turn_idx * 4 + 2];
        let output = &tool_msg
            .provider_metadata
            .as_ref()
            .unwrap()
            .tool_result
            .as_ref()
            .unwrap()
            .output;
        assert!(
            !output.contains("\"folded\":true"),
            "会话内不得折叠任何轮次的工具回执：第 {turn_idx} 轮被折叠了"
        );
    }
}

#[test]
fn in_turn_folded_call_ids_replay_byte_identically_on_next_turn() {
    let mut history_items = vec![ThreadHistoryItem::UserMessage {
        sequence: 0,
        part_id: "u-0".to_owned(),
        content: "检查所有模块".to_owned(),
        local_images: Vec::new(),
        local_files: Vec::new(),
        provider_metadata: None,
    }];
    let mut seq = 1_u64;
    for step in 0..10_u64 {
        let call_id = format!("call-{step}");
        history_items.push(ThreadHistoryItem::ToolCall {
            sequence: seq,
            provider_turn_id: step + 1,
            part_id: format!("tc-{step}"),
            tool_call_id: format!("{step}"),
            operation_id: format!("op-{step}"),
            provider_call_id: call_id.clone(),
            tool_name: "builtin.read_file".to_owned(),
            input: axon_domain::ToolCallInput::json(serde_json::json!({
                "path": format!("src/f{step}.rs")
            })),
            status: ThreadHistoryStatus::Completed,
            provider_metadata: None,
        });
        seq += 1;
        history_items.push(ThreadHistoryItem::ToolResult {
            sequence: seq,
            provider_turn_id: step + 1,
            part_id: format!("tc-{step}"),
            tool_call_id: format!("{step}"),
            operation_id: format!("op-{step}"),
            provider_call_id: call_id,
            tool_name: "builtin.read_file".to_owned(),
            content: String::new(),
            status: ThreadHistoryStatus::Completed,
            receipt: Some(Box::new(axon_session::ThreadHistoryReceipt {
                status: ThreadHistoryStatus::Completed,
                summary: "x".repeat(5_000),
                metadata: Some(serde_json::json!({
                    "path": format!("src/f{step}.rs"),
                    "page": {"lineStart": 1, "lineEnd": 100}
                })),
                output_ref: None,
                error_type: None,
                remote_trigger_allowed: false,
                filesystem_write_performed: false,
                duration_ms: None,
            })),
            provider_metadata: None,
        });
        seq += 1;
    }
    let turn = Turn {
        turn_id: "turn-0".to_owned(),
        sequence: 0,
        started_at_ms: 1_000,
        completed_at_ms: Some(2_000),
        interrupted_at_ms: None,
        status: axon_session::TurnStatus::Completed,
        failure: None,
        token_usage_json: None,
        history_items,
    };
    let mut in_turn_msgs = model_messages_from_turn(&turn);
    let fold_report = axon_agent_runtime::fold_stale_tool_results_batch(&mut in_turn_msgs, 1_000);
    assert_eq!(fold_report.folded_count, 4);

    let folded_ids: BTreeSet<String> = fold_report.folded_call_ids.into_iter().collect();
    let replayed = collect_turn_model_messages(&[turn], &folded_ids);
    assert_eq!(
        replayed, in_turn_msgs,
        "跨轮重建历史必须与轮内半程折叠后的字节前缀完全一致，不得回弹原文"
    );
}

#[test]
fn compacted_history_strips_leading_stable_prefix_to_prevent_post_rollover_duplication() {
    let compacted_msgs = vec![
        AgentModelMessage::context("system", "基础系统指令"),
        AgentModelMessage::context(
            "developer",
            "# AGENTS.md instructions\n\n<INSTRUCTIONS>rules</INSTRUCTIONS>",
        ),
        AgentModelMessage::context(
            "developer",
            "<available-skills-context>skill-a</available-skills-context>",
        ),
        AgentModelMessage::conversation_checkpoint("交接摘要"),
        AgentModelMessage::text("user", "继续任务"),
    ];
    let history_json = serde_json::to_string(&compacted_msgs).unwrap();
    let detail = ThreadDetail {
        thread: axon_session::Thread {
            thread_id: "thread-rollover".to_owned(),
            session_root_id: "thread-rollover".to_owned(),
            parent_thread_id: None,
            forked_from_thread_id: None,
            name: Some("rollover".to_owned()),
            status: axon_session::ThreadStatus::Idle,
            source: axon_session::ThreadSource::CliRun,
            ephemeral: false,
            settings: axon_session::ThreadSettings {
                cwd: ".".to_owned(),
                provider: "p".to_owned(),
                model: "m".to_owned(),
                selected_skill_name: None,
            },
            child_origin: None,
            created_at_ms: 1,
            updated_at_ms: 2,
            archived_at_ms: None,
        },
        turns: Vec::new(),
        compacted_history: Some(ThreadCompaction {
            history_json,
            through_sequence: 1,
            checkpoint_text: "交接摘要".to_owned(),
            recorded_at_ms: 2,
            boundary: None,
        }),
        folded_tool_call_ids: BTreeSet::new(),
    };

    let json = thread_model_history_json(&detail).unwrap();
    let parsed: Vec<AgentModelMessage> = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(
        parsed[0].kind,
        axon_agent_runtime::AgentModelMessageKind::ConversationCheckpoint
    );
    assert!(parsed[0].content.contains("交接摘要"));
    assert_eq!(parsed[1].content, "继续任务");
}

pub(super) fn text_turn(sequence: u64, question: &str, answer: &str) -> Turn {
    Turn {
        turn_id: format!("turn-{sequence}"),
        sequence,
        started_at_ms: sequence * 1_000,
        completed_at_ms: Some(sequence * 1_000 + 10),
        interrupted_at_ms: None,
        status: axon_session::TurnStatus::Completed,
        failure: None,
        token_usage_json: None,
        history_items: vec![
            ThreadHistoryItem::UserMessage {
                sequence: 0,
                part_id: format!("u-{sequence}"),
                content: question.to_owned(),
                local_images: Vec::new(),
                local_files: Vec::new(),
                provider_metadata: None,
            },
            ThreadHistoryItem::AssistantMessage {
                sequence: 1,
                part_id: format!("a-{sequence}"),
                content: answer.to_owned(),
                provider_metadata: None,
            },
        ],
    }
}

pub(super) fn thread_detail(
    turns: Vec<Turn>,
    compaction: Option<ThreadCompaction>,
) -> ThreadDetail {
    ThreadDetail {
        thread: axon_session::Thread {
            thread_id: "thread-prefix".to_owned(),
            session_root_id: "thread-prefix".to_owned(),
            parent_thread_id: None,
            forked_from_thread_id: None,
            name: Some("prefix".to_owned()),
            status: axon_session::ThreadStatus::Idle,
            source: axon_session::ThreadSource::CliRun,
            ephemeral: false,
            settings: axon_session::ThreadSettings {
                cwd: ".".to_owned(),
                provider: "p".to_owned(),
                model: "m".to_owned(),
                selected_skill_name: None,
            },
            child_origin: None,
            created_at_ms: 1,
            updated_at_ms: 2,
            archived_at_ms: None,
        },
        turns,
        compacted_history: compaction,
        folded_tool_call_ids: BTreeSet::new(),
    }
}

pub(super) fn model_history_values(detail: &ThreadDetail) -> Vec<serde_json::Value> {
    serde_json::from_str(&thread_model_history_json(detail).expect("历史应可装配"))
        .expect("历史应为 JSON 数组")
}

/// 续接一轮只能追加：既有轮次的消息必须逐字节留在前缀里，否则整段缓存作废。
#[test]
fn appending_a_turn_keeps_previous_model_history_as_prefix() {
    let mut detail = thread_detail(
        vec![
            text_turn(0, "第一问", "第一答"),
            text_turn(1, "第二问", "第二答"),
        ],
        None,
    );
    let before = model_history_values(&detail);

    detail.turns.push(text_turn(2, "第三问", "第三答"));
    let after = model_history_values(&detail);

    assert_eq!(after.len(), before.len() + 2);
    assert_eq!(
        &after[..before.len()],
        &before[..],
        "上一轮已装配的消息必须逐字节不变，只允许尾部追加"
    );
}

/// 换窗那轮的注入块与提问已经进了摘要尾部时，重新投影不得再追加一份。
#[test]
fn rollover_replay_does_not_duplicate_the_repeated_injected_question() {
    let injected =
        AgentModelMessage::injected_context("developer", "<clock-context>t1</clock-context>");
    let question = AgentModelMessage::text("user", "同一句提问");
    let history_json =
        serde_json::to_string(&vec![injected.clone(), question]).expect("摘要序列化");
    let mut turn = text_turn(1, "同一句提问", "答复");
    turn.history_items.insert(
        0,
        ThreadHistoryItem::InjectedContext {
            sequence: 0,
            part_id: "ctx-1".to_owned(),
            message_json: serde_json::to_string(&injected).expect("注入块序列化"),
        },
    );
    let detail = thread_detail(
        vec![turn],
        Some(ThreadCompaction {
            history_json,
            through_sequence: 1,
            checkpoint_text: "交接摘要".to_owned(),
            recorded_at_ms: 5,
            boundary: None,
        }),
    );

    let messages = model_history_values(&detail);

    assert_eq!(
        messages.len(),
        3,
        "换窗那轮的注入块与提问不得重复写入：{messages:?}"
    );
    assert_eq!(
        messages
            .iter()
            .filter(|message| message["role"] == "user" && message["content"] == "同一句提问")
            .count(),
        1,
        "同一句提问只能出现一次"
    );
}

/// 换窗发生在轮次中途时，恢复只重放断点之后的项：断点前该轮已积累的多个窗口历史不得回到上下文。
#[test]
fn boundary_turn_replays_only_items_after_the_rollover_cut() {
    let before = AgentModelMessage::injected_context("developer", "<before-cut/>");
    let after = AgentModelMessage::injected_context("developer", "<after-cut/>");
    let turn = Turn {
        turn_id: "turn-boundary".to_owned(),
        sequence: 12,
        started_at_ms: 1_000,
        completed_at_ms: None,
        interrupted_at_ms: None,
        status: axon_session::TurnStatus::Failed,
        failure: None,
        token_usage_json: None,
        history_items: vec![
            ThreadHistoryItem::InjectedContext {
                sequence: 0,
                part_id: "ctx-before".to_owned(),
                message_json: serde_json::to_string(&before).unwrap(),
            },
            ThreadHistoryItem::InjectedContext {
                sequence: 1,
                part_id: "ctx-after".to_owned(),
                message_json: serde_json::to_string(&after).unwrap(),
            },
        ],
    };
    let detail = thread_detail(
        vec![turn],
        Some(ThreadCompaction {
            history_json: "[]".to_owned(),
            through_sequence: 12,
            checkpoint_text: "摘要".to_owned(),
            recorded_at_ms: 5,
            boundary: Some(ThreadCompactionBoundary {
                turn_id: "turn-boundary".to_owned(),
                item_count: 1,
                provider_turn_id: None,
            }),
        }),
    );

    let values = model_history_values(&detail);

    assert_eq!(values.len(), 1, "断点前的项不得重放：{values:?}");
    assert!(
        values[0]["content"]
            .as_str()
            .is_some_and(|content| content.contains("<after-cut/>"))
    );
}

/// 断点越界（项数超过轮次快照）不能把窗口截空，必须回退整轮口径。
#[test]
fn boundary_outside_turn_snapshot_falls_back_to_whole_turn() {
    let before = AgentModelMessage::injected_context("developer", "<before-cut/>");
    let after = AgentModelMessage::injected_context("developer", "<after-cut/>");
    let turn = Turn {
        turn_id: "turn-boundary".to_owned(),
        sequence: 12,
        started_at_ms: 1_000,
        completed_at_ms: None,
        interrupted_at_ms: None,
        status: axon_session::TurnStatus::Failed,
        failure: None,
        token_usage_json: None,
        history_items: vec![
            ThreadHistoryItem::InjectedContext {
                sequence: 0,
                part_id: "ctx-before".to_owned(),
                message_json: serde_json::to_string(&before).unwrap(),
            },
            ThreadHistoryItem::InjectedContext {
                sequence: 1,
                part_id: "ctx-after".to_owned(),
                message_json: serde_json::to_string(&after).unwrap(),
            },
        ],
    };
    let detail = thread_detail(
        vec![turn],
        Some(ThreadCompaction {
            history_json: "[]".to_owned(),
            through_sequence: 12,
            checkpoint_text: "摘要".to_owned(),
            recorded_at_ms: 5,
            boundary: Some(ThreadCompactionBoundary {
                turn_id: "turn-boundary".to_owned(),
                item_count: 99,
                provider_turn_id: None,
            }),
        }),
    );

    let values = model_history_values(&detail);

    assert_eq!(
        values.len(),
        2,
        "越界断点必须回退整轮口径而不是截空或错配：{values:?}"
    );
}

/// 断点判定：有 provider 轮号的项按轮号切，无轮号的项按项位置切。
#[test]
fn boundary_cut_prefers_provider_turn_id_over_item_position() {
    let boundary = ThreadCompactionBoundary {
        turn_id: "turn-x".to_owned(),
        item_count: 3,
        provider_turn_id: Some(7),
    };
    let injected = ThreadHistoryItem::InjectedContext {
        sequence: 99,
        part_id: "ctx".to_owned(),
        message_json: "{}".to_owned(),
    };
    let old_reasoning = ThreadHistoryItem::Reasoning {
        sequence: 50,
        provider_turn_id: 7,
        part_id: "reasoning-7".to_owned(),
        reasoning_id: "provider-reasoning:7".to_owned(),
        content: "旧轮推理".to_owned(),
        provider_metadata: None,
    };
    let new_reasoning = ThreadHistoryItem::Reasoning {
        sequence: 51,
        provider_turn_id: 8,
        part_id: "reasoning-8".to_owned(),
        reasoning_id: "provider-reasoning:8".to_owned(),
        content: "新轮推理".to_owned(),
        provider_metadata: None,
    };

    assert!(!item_is_after_boundary(2, &injected, &boundary));
    assert!(item_is_after_boundary(3, &injected, &boundary));
    assert!(!item_is_after_boundary(50, &old_reasoning, &boundary));
    assert!(item_is_after_boundary(51, &new_reasoning, &boundary));
}
