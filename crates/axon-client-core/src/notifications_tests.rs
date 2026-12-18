use super::*;

fn frame(
    subscribe_id: &str,
    event_type: &str,
    payload: serde_json::Value,
    replay: bool,
) -> StreamEvent {
    StreamEvent::Frame {
        subscribe_id: subscribe_id.to_owned(),
        event_type: event_type.to_owned(),
        payload_json: payload.to_string(),
        cursor: None,
        replay,
    }
}

fn terminal(id: &str, replay: bool) -> StreamEvent {
    frame(
        &format!("interaction:{id}"),
        EVENT_TURN_COMPLETED,
        serde_json::json!({"interactionId": id, "status": "completed", "response": "本轮结果"}),
        replay,
    )
}

fn reply(id: &str, content: &str, replay: bool) -> StreamEvent {
    frame(
        &format!("interaction:{id}"),
        EVENT_WIRE,
        serde_json::json!({"kind": {"type": "assistantMessage", "payload": {"content": content}}}),
        replay,
    )
}

fn notice(status: &str, title: &str, body: &str) -> TurnNotice {
    TurnNotice {
        id: "i-1".to_owned(),
        status: status.to_owned(),
        title: title.to_owned(),
        body: body.to_owned(),
    }
}

#[test]
fn notification_body_is_flattened_and_bounded() {
    assert_eq!(
        compact_body("第一行\n\n第二行\t 第三行"),
        "第一行 第二行 第三行"
    );
    assert_eq!(compact_body("   "), "");
    let long = compact_body(&"长".repeat(BODY_LIMIT + 10));
    assert_eq!(long.chars().count(), BODY_LIMIT + 1);
    assert!(long.ends_with(ELLIPSIS));
}

#[test]
fn clip_prefers_clause_breaks_and_never_doubles_the_ellipsis() {
    assert_eq!(clip("简短结论", BODY_LIMIT), "简短结论");

    // 超长时在句读处收口，截断点之后的句子不进入摘要。
    let sentence = "第一句话说得足够长以便越过句读下限。第二句话不应该出现在摘要里。";
    let clipped = clip(sentence, 20);
    assert!(clipped.starts_with("第一句话"), "应在句读处收口：{clipped}");
    assert!(
        !clipped.contains("第二句"),
        "截断点之后的内容不得混入：{clipped}"
    );
    assert!(clipped.ends_with(ELLIPSIS), "截断必须补省略号：{clipped}");

    // 没有句读可依时硬切，并收掉悬空标点。
    assert_eq!(
        clip(&"无".repeat(BODY_LIMIT + 10), BODY_LIMIT)
            .chars()
            .count(),
        BODY_LIMIT + 1
    );
    assert_eq!(clip("一，二，三", 2), "一…");

    // 原文截断处已经是省略号：不叠加第二个。
    assert_eq!(clip("结论……", 3), "结论…");
}

#[test]
fn completed_notification_carries_session_title_and_reply_summary() {
    let completed = notice("completed", "本轮已完成", "三条门禁都跑完了");
    let (title, body) = notification_copy(&completed, Some("梳理设计规范")).expect("应发通知");
    assert_eq!(title, "梳理设计规范");
    assert_eq!(body, "三条门禁都跑完了");

    // 没有会话名时标题回落到状态标签，正文不变。
    let (title, _) = notification_copy(&completed, None).expect("应发通知");
    assert_eq!(title, "本轮已完成");
}

#[test]
fn redacted_preview_hides_reply_and_question_text() {
    // 成功轮次即使没有正文，隐藏模式也要提示「有新回复」。
    let empty = notice("completed", "本轮已完成", "");
    let (title, body) =
        notification_copy_with_preview(&empty, Some("会话甲"), NotificationPreview::Redacted)
            .expect("隐藏模式仍应提示状态");
    assert_eq!(title, "会话甲");
    assert_eq!(body, "有新回复，点击查看");

    let completed = notice("completed", "本轮已完成", "三条门禁都跑完了");
    let (_, body) =
        notification_copy_with_preview(&completed, Some("会话甲"), NotificationPreview::Redacted)
            .expect("应发通知");
    assert!(!body.contains("门禁"), "隐藏模式不得泄露回复正文：{body}");

    let question = notice(
        "question_pending",
        "模型需要您的确认",
        "是否部署到生产环境？",
    );
    let (_, body) =
        notification_copy_with_preview(&question, Some("部署会话"), NotificationPreview::Redacted)
            .expect("提问必须通知");
    assert_eq!(body, "请回到 Axon 作答");
    assert!(!body.contains("部署"), "隐藏模式不得泄露问题原文：{body}");

    // 未知取值按隐藏正文兜底，避免配置漂移时误泄内容。
    assert_eq!(
        NotificationPreview::parse("unexpected"),
        NotificationPreview::Redacted
    );
    assert_eq!(
        NotificationPreview::parse("SUMMARY"),
        NotificationPreview::Summary
    );
}

#[test]
fn completed_turn_without_reply_stays_silent_but_failures_speak() {
    let silent = notice("completed", "本轮已完成", "");
    assert!(
        notification_copy(&silent, Some("会话甲")).is_none(),
        "没有回复正文的成功轮次不得弹空通知"
    );

    let failed = notice("failed", "本轮执行失败", "");
    let (_, body) = notification_copy(&failed, Some("会话甲")).expect("失败必须通知");
    assert_eq!(body, "本轮执行失败，可在 Axon 中查看详情");

    let interrupted = notice("interrupted", "本轮已中断", "");
    let (_, body) = notification_copy(&interrupted, Some("会话甲")).expect("中断必须通知");
    assert_eq!(body, "本轮已中断，可在 Axon 中查看详情");
}

#[test]
fn failure_prefix_survives_truncation() {
    let failed = notice("failed", "本轮执行失败", &"错".repeat(BODY_LIMIT + 20));
    let (_, body) = notification_copy(&failed, Some("会话甲")).expect("失败必须通知");
    assert!(
        body.starts_with("本轮执行失败："),
        "状态说明先于摘要：{body}"
    );
    assert_eq!(body.chars().count(), BODY_LIMIT + 1);
    assert!(body.ends_with(ELLIPSIS));
}

#[test]
fn question_notification_uses_session_title_and_question_body() {
    let question = notice("question_pending", "模型需要您的确认", "");
    let (title, body) = notification_copy(&question, Some("会话甲")).expect("提问必须通知");
    assert_eq!(title, "会话甲");
    assert_eq!(body, "请回到 Axon 作答");

    let with_question = notice(
        "question_pending",
        "模型需要您的确认",
        "是否部署到生产环境？",
    );
    let (title, body) = notification_copy(&with_question, Some("部署会话")).expect("提问必须通知");
    assert_eq!(title, "部署会话");
    assert_eq!(body, "是否部署到生产环境？");

    // 没有会话名时标题回落到状态标签，不让通知没有标题。
    let (title, _) = notification_copy(&with_question, None).expect("提问必须通知");
    assert_eq!(title, "模型需要您的确认");
}

#[test]
fn repeated_history_never_notifies_or_overwrites_live_reply() {
    let mut state = NotificationState::default();
    state.observe(&reply("live", "实时结果", false));
    for _ in 0..3 {
        for id in ["old-1", "old-2"] {
            assert!(state.observe(&reply(id, "历史结果", true)).is_none());
            assert!(state.observe(&terminal(id, true)).is_none());
        }
    }
    assert_eq!(
        state
            .observe(&terminal("live", false))
            .expect("实时完成应通知")
            .body,
        "实时结果"
    );
}

#[test]
fn replaying_a_running_turn_does_not_suppress_its_live_completion() {
    let mut state = NotificationState::default();
    state.observe(&reply("running", "旧片段", true));
    assert!(state.observe(&terminal("running", false)).is_some());
}

#[test]
fn interleaved_subscriptions_keep_their_own_reply() {
    let mut state = NotificationState::default();
    state.observe(&reply("first", "第一条回复", false));
    state.observe(&reply("second", "第二条回复", false));
    assert_eq!(
        state
            .observe(&terminal("first", false))
            .expect("第一条通知")
            .body,
        "第一条回复"
    );
    assert_eq!(
        state
            .observe(&terminal("second", false))
            .expect("第二条通知")
            .body,
        "第二条回复"
    );
}

#[test]
fn lifecycle_and_completion_are_deduplicated_even_when_interleaved() {
    let mut state = NotificationState::default();
    let lifecycle = frame(
        "interaction:first",
        EVENT_WIRE,
        serde_json::json!({"interactionId": "first", "kind": {"type": "turnLifecycle", "payload": {
            "kind": "RunLifecycle", "phase": "regularTurn", "status": "completed", "turnId": "turn-1"
        }}}),
        false,
    );
    assert!(state.observe(&lifecycle).is_some());
    assert!(state.observe(&terminal("second", false)).is_some());
    assert!(state.observe(&terminal("first", false)).is_none());
    assert!(state.observe(&lifecycle).is_none());
}

#[test]
fn turn_notice_recognises_both_terminal_facts() {
    let completed = turn_notice(
        EVENT_TURN_COMPLETED,
        r#"{"interactionId":"i-1","status":"failed","response":"出错了"}"#,
    )
    .expect("收口事件应构成提示");
    assert_eq!(completed.id, "i-1");
    assert_eq!(completed.title, "本轮执行失败");
    assert_eq!(completed.body, "出错了");

    let interrupted = turn_notice(
        EVENT_TURN_COMPLETED,
        r#"{"interactionId":"i-2","status":"interrupted","response":""}"#,
    )
    .expect("中断收口应构成提示");
    assert_eq!(interrupted.status, "interrupted");
    assert_eq!(interrupted.title, "本轮已中断");

    // 生命周期事件本身不带正文：正文由订阅流上的回复帧补。
    let lifecycle = turn_notice(
            EVENT_WIRE,
            r#"{"kind":{"type":"turnLifecycle","payload":{"kind":"RunLifecycle","phase":"regularTurn","status":"completed","turnId":"t-9","title":"本轮完成"}}}"#,
        )
        .expect("生命周期终态应构成提示");
    assert_eq!(lifecycle.id, "t-9:completed");
    assert_eq!(lifecycle.title, "本轮已完成");
    assert_eq!(lifecycle.body, "");

    assert!(turn_notice(EVENT_WIRE, r#"{"kind":{"type":"turnLifecycle","payload":{"phase":"regularTurn","status":"running"}}}"#).is_none());
    assert!(turn_notice("runtime_observation", "{}").is_none());
}

#[test]
fn streaming_completion_never_swallows_the_turn_end_notice() {
    let mut state = NotificationState::default();
    // 真实会话每个 provider 轮结束都会发一条 StreamingCompleted（同为 regularTurn + completed），
    // 首轮尚无 assistantMessage，旧逻辑会在此登记去重并把整轮通知永久吞掉。
    let streaming = frame(
        "interaction:live",
        EVENT_WIRE,
        serde_json::json!({
            "interactionId": "live",
            "kind": {"type": "turnLifecycle", "payload": {
                "kind": "StreamingCompleted", "phase": "regularTurn",
                "status": "completed", "turnId": "provider-stream"
            }}
        }),
        false,
    );
    assert!(state.observe(&streaming).is_none(), "分段收口不是轮末");
    // 压缩收口同样不能登记轮末。
    let compacted = frame(
        "interaction:live",
        EVENT_WIRE,
        serde_json::json!({
            "interactionId": "live",
            "kind": {"type": "turnLifecycle", "payload": {
                "kind": "CompactionCompleted", "phase": "regularTurn",
                "status": "completed", "turnId": "provider-stream"
            }}
        }),
        false,
    );
    assert!(state.observe(&compacted).is_none());

    state.observe(&reply("live", "最终答复", false));
    let run_finished = frame(
        "interaction:live",
        EVENT_WIRE,
        serde_json::json!({
            "interactionId": "live",
            "kind": {"type": "turnLifecycle", "payload": {
                "kind": "RunLifecycle", "phase": "regularTurn",
                "status": "completed", "turnId": "run"
            }}
        }),
        false,
    );
    let notice = state.observe(&run_finished).expect("整轮收口必须通知");
    assert_eq!(notice.status, "completed");
    assert_eq!(notice.body, "最终答复");
    // 同一轮的 turn_completed 只补位去重，绝不重放第二条。
    assert!(state.observe(&terminal("live", false)).is_none());
}

#[test]
fn run_lifecycle_failure_distinguishes_interrupted_from_failed() {
    let lifecycle = |status: &str, summary: &str| {
        turn_notice(
            EVENT_WIRE,
            &serde_json::json!({
                "interactionId": "i-2",
                "kind": {"type": "turnLifecycle", "payload": {
                    "kind": "RunLifecycle", "phase": "regularTurn",
                    "status": status, "summary": summary, "turnId": "run"
                }}
            })
            .to_string(),
        )
    };
    let interrupted = lifecycle("failed", "interrupted").expect("中断也要通知");
    assert_eq!(interrupted.status, "interrupted");
    assert_eq!(interrupted.title, "本轮已中断");

    let failed = lifecycle("failed", "failed").expect("失败必须通知");
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.title, "本轮执行失败");

    // 非 RunLifecycle 类别即使状态 completed 也不能当轮末。
    assert!(turn_notice(
        EVENT_WIRE,
        r#"{"kind":{"type":"turnLifecycle","payload":{"kind":"StreamingCompleted","phase":"regularTurn","status":"completed","turnId":"provider-stream"}}}"#
    )
    .is_none());
}

#[test]
fn question_event_notifies_once_and_skips_replay() {
    let mut state = NotificationState::default();
    let q_frame = |status: &str, replay: bool| {
        frame(
            "interaction:q1",
            EVENT_WIRE,
            serde_json::json!({
                "kind": {
                    "type": "userQuestion",
                    "payload": {
                        "partId": "part:q1",
                        "callId": "call-1",
                        "status": status,
                        "questions": [{ "id": "1", "question": "是否部署？" }],
                        "deadlineAtMs": 10000
                    }
                }
            }),
            replay,
        )
    };

    // 历史回放帧绝不通知
    assert!(state.observe(&q_frame("pending", true)).is_none());

    // 实时帧通知恰好一次
    let notice = state.observe(&q_frame("pending", false)).expect("应通知");
    assert_eq!(notice.title, "模型需要您的确认");
    assert_eq!(notice.body, "是否部署？");

    // 重复帧（例如窗口扩展或重复事件）不再重复通知
    assert!(state.observe(&q_frame("pending", false)).is_none());
    assert!(state.observe(&q_frame("suspended", false)).is_none());
}

#[test]
fn question_body_prefers_the_question_over_handoff() {
    let mut state = NotificationState::default();
    let frame = frame(
        "interaction:q2",
        EVENT_WIRE,
        serde_json::json!({
            "kind": {"type": "userQuestion", "payload": {
                "partId": "part:q2",
                "callId": "call-2",
                "status": "suspended",
                "questions": [{"id": "1", "question": "选择部署分支？"}],
                "handoff": "等待确认部署分支",
                "deadlineAtMs": 10000
            }}
        }),
        false,
    );
    let notice = state.observe(&frame).expect("应通知");
    assert_eq!(notice.body, "选择部署分支？");
}
