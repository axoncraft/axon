use super::*;

#[test]
fn front_brain_tools_contains_exact_five_exclusive_tools() {
    let tools = front_brain_tools();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name).collect();
    assert_eq!(
        names,
        vec![
            TOOL_HANDOFF_TO_AGENT,
            TOOL_QUERY_HANDOFF,
            TOOL_CANCEL_HANDOFF,
            TOOL_ANSWER_QUESTION,
            TOOL_COMPACT_CONTEXT,
        ]
    );
    for tool in tools {
        assert_eq!(tool.parameters["type"], "object");
    }
}

#[test]
fn build_system_prompt_is_static_while_handoff_snapshot_formats_for_tail() {
    let handoffs = vec![FrontBrainHandoffSnapshot {
        handoff_id: "handoff-1".to_owned(),
        interaction_id: "int-1".to_owned(),
        instruction: "修复构建配置".to_owned(),
        status: "waiting_question".to_owned(),
        pending_question: Some(FrontBrainPendingQuestion {
            call_id: "call-9".to_owned(),
            summary: "是否覆盖旧配置".to_owned(),
        }),
        outcome: None,
        elapsed_secs: None,
    }];
    let prompt_a = build_front_brain_system_prompt("我是精简干练的技术搭档。");
    let prompt_b = build_front_brain_system_prompt("我是精简干练的技术搭档。");
    assert_eq!(prompt_a, prompt_b);
    assert!(prompt_a.contains("我是精简干练的技术搭档。"));
    assert!(prompt_a.contains(TOOL_COMPACT_CONTEXT));
    assert!(!prompt_a.contains("handoff-1"));

    assert!(format_front_brain_handoff_snapshot(&[]).is_none());
    let snapshot = format_front_brain_handoff_snapshot(&handoffs).expect("非空委派应生成尾部快照");
    assert!(snapshot.contains("[handoff-1]"));
    assert!(snapshot.contains("待作答标识 call-9"));
    assert!(snapshot.contains("是否覆盖旧配置"));
}

#[test]
fn front_brain_history_stays_append_only_before_rollover_and_compacts_cleanly() {
    let mut history = FrontBrainHistory::new();
    for index in 0..12 {
        assert!(!history.push_turn(&format!("问题 {index}"), &format!("回答 {index}")));
    }
    let messages = history.messages();
    assert_eq!(messages.len(), 24);
    assert_eq!(messages[0].content, "问题 0");
    assert!(history.budget_warning().is_none());

    for index in 12..FRONT_BRAIN_WARN_PAIRS {
        assert!(!history.push_turn(&format!("问题 {index}"), &format!("回答 {index}")));
    }
    assert_eq!(history.messages()[0].content, "问题 0");
    assert!(
        history
            .budget_warning()
            .is_some_and(|w| w.contains(TOOL_COMPACT_CONTEXT))
    );

    assert!(history.compact_with_summary("已确认使用中文短句播报，正在等待单测结果。"));
    assert_eq!(history.window_id(), 1);
    assert_eq!(
        history.checkpoint(),
        Some("已确认使用中文短句播报，正在等待单测结果。")
    );
    assert!(history.messages().is_empty());
    assert!(history.budget_warning().is_none());
}

#[test]
fn front_brain_history_triggers_fallback_rollover_at_hard_limit() {
    let mut history = FrontBrainHistory::new();
    let mut rolled_over = false;
    for index in 0..FRONT_BRAIN_HARD_PAIRS {
        rolled_over |= history.push_turn(&format!("问 {index}"), &format!("答 {index}"));
    }
    assert!(rolled_over);
    assert_eq!(history.window_id(), 1);
    assert!(history.checkpoint().is_some());
    assert_eq!(
        history.messages().len(),
        FRONT_BRAIN_FALLBACK_KEEP_PAIRS * 2
    );
    assert_eq!(
        history.messages()[0].content,
        format!(
            "问 {}",
            FRONT_BRAIN_HARD_PAIRS - FRONT_BRAIN_FALLBACK_KEEP_PAIRS
        )
    );
}

#[test]
fn recent_context_returns_latest_pairs_and_handoff_context_renders() {
    let mut history = FrontBrainHistory::new();
    assert!(history.recent_context(4).is_none());
    history.push_turn("第一句", "第一答");
    history.push_turn("第二句", "第二答");
    history.push_turn("第三句", "第三答");
    let recent = history.recent_context(2).expect("应输出最近两轮");
    assert!(!recent.contains("第一句"));
    assert!(recent.contains("第二句"));
    assert!(recent.contains("第三答"));
    history.push_turn("（进度播报）", "内部播报正文");
    let recent = history.recent_context(3).expect("应输出最近三轮");
    assert!(!recent.contains("内部播报正文"));
    let wrapped = axon_prompts::render_voice_handoff_content("去跑单测", &recent);
    assert!(wrapped.contains("第二句"));
    assert!(wrapped.contains("去跑单测"));
}

#[test]
fn handoff_snapshot_renders_outcome_when_present() {
    let handoffs = vec![FrontBrainHandoffSnapshot {
        handoff_id: "handoff-2".to_owned(),
        interaction_id: "int-2".to_owned(),
        instruction: "检查日志".to_owned(),
        status: "completed".to_owned(),
        pending_question: None,
        outcome: Some("未发现错误日志".to_owned()),
        elapsed_secs: None,
    }];
    let snapshot = format_front_brain_handoff_snapshot(&handoffs).expect("完成快照应包含结论");
    assert!(snapshot.contains("handoff-2"));
    assert!(snapshot.contains("未发现错误日志"));
}
