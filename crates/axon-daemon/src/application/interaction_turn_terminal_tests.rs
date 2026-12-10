//! 失败终态收口的单元测试：正文结论、失败卡字段与事件载荷。
//!
//! 从 `interaction_turn_terminal.rs` 拆出：主文件贴近 700 行上限，测试与实现分开维护。

use super::*;

/// 造一条与生产同形的失败明细：自然语言前缀 + `run_failed` 载荷。
fn provider_failure(failure_json: &str) -> String {
    let payload = format!(
        r#"{{"event":"run_failed","status":"failed","sessionId":"session-1","resumedFrom":"session-1","provider":"cpa","model":"gemini-3.8-flash-high","selectedSkillName":null,"selectedSkillSourceRef":null,"httpStatus":null,"content":null,"failure":{failure_json},"providerError":null,"channelAttempts":[],"warnings":[]}}"#
    );
    format!("Provider turn 执行失败，退出码 1：{payload}")
}

/// 按 CLI 的长度上限截断失败明细；`PROVIDER_FAILURE_DETAIL_MAX_CHARS` 就是 600。
fn truncated(error: &str) -> String {
    let mut truncated = error.chars().take(600).collect::<String>();
    truncated.push_str("...");
    truncated
}

#[test]
fn truncated_interrupted_payload_is_still_classified_as_interrupt() {
    // 回归：失败明细被截断后整段 JSON 无法解析，只看完整解析会把用户中断记成
    // 执行失败，Interaction 随即变成 rejected，界面显示「本轮被后端拒绝」。
    let error = truncated(&provider_failure(
        r#"{"category":"interrupted","code":"run_interrupted","redactedMessage":"任务已由用户中断"}"#,
    ));
    assert!(
        serde_json::from_str::<serde_json::Value>(&error[error.find('{').unwrap_or(0)..]).is_err(),
        "这条用例必须真的是截断载荷，否则它证明不了任何事"
    );

    let (kind, response, _) = classify_turn_failure(&error);
    assert_eq!(kind, TurnFailureKind::Interrupted);
    assert_eq!(response, INTERRUPTED_RESPONSE);
}

#[test]
fn complete_payload_with_spaced_fields_keeps_its_conclusion() {
    // 带空格的 JSON 命不中紧凑标记，必须由解析路径给出同一个结论。
    let error = provider_failure(r#"{ "category": "interrupted", "code": "run_interrupted" }"#);
    let (kind, response, _) = classify_turn_failure(&error);
    assert_eq!(kind, TurnFailureKind::Interrupted);
    assert_eq!(response, INTERRUPTED_RESPONSE);
}

#[test]
fn provider_text_mentioning_interrupted_is_not_a_user_interrupt() {
    // 连接类错误里也会出现 interrupted 字样；裸词判定会把「它没做成」说成「我让它停的」。
    let (kind, response, _) = classify_turn_failure(
        "Provider turn 执行失败，退出码 1：connection interrupted, retry later",
    );
    assert_eq!(kind, TurnFailureKind::Failed);
    assert!(response.starts_with(FAILED_RESPONSE_PREFIX));
}

#[test]
fn structured_failure_keeps_readable_detail_and_code() {
    let error = provider_failure(
        r#"{"category":"provider_transport","code":"upstream_503","redactedMessage":"上游返回 503","httpStatus":503,"retryable":true}"#,
    );
    let (kind, response, report) = classify_turn_failure(&error);
    assert_eq!(kind, TurnFailureKind::Failed);
    assert_eq!(
        response,
        format!("{FAILED_RESPONSE_PREFIX}上游返回 503（upstream_503）")
    );
    // 结构化字段同时交给客户端：正文只留一句人话，画卡所需的事实不丢。
    assert_eq!(report.category, "provider_transport");
    assert_eq!(report.code, "upstream_503");
    assert_eq!(report.redacted_message, "上游返回 503");
    assert_eq!(report.http_status, Some(503));
    assert!(report.retryable);
}

/// 运行侧放弃溢出重试时只写 Provider 原文与状态：错误码在 `provider_code=` 前缀里，
/// 结论在内嵌 JSON 的 `message` 里。两者都要认出来，否则失败卡只剩英文原文。
#[test]
fn provider_code_marker_yields_code_and_readable_detail() {
    let error = concat!(
        "Provider turn 执行失败，退出码 1：provider_code=context_window_exceeded; ",
        r#"{"error":{"code":400,"message":"The input token count exceeds the maximum number of tokens allowed (1048576); input token count: 1314469.","status":"INVALID_ARGUMENT"}}"#,
        "；上下文超出后未能替换窗口，放弃重试（maxOverflowRetries=1）",
    );

    let (kind, response, report) = classify_turn_failure(error);

    assert_eq!(kind, TurnFailureKind::Failed);
    assert_eq!(report.category, "provider_transport");
    assert_eq!(report.code, "context_window_exceeded");
    assert!(
        report
            .redacted_message
            .contains("input token count: 1314469"),
        "供应商原文里的窗口读数不能丢"
    );
    assert!(
        response.contains("The input token count exceeds")
            && response.contains("context_window_exceeded"),
        "正文必须是可读结论加错误码，而不是整段 JSON：{response}"
    );
}

#[test]
fn truncated_payload_still_yields_a_readable_reason() {
    let error = truncated(&provider_failure(
        r#"{"category":"provider_transport","code":"invalid_parameter","redactedMessage":"Image too small (area=64px), minimum required area: >256px","httpStatus":400,"retryable":true}"#,
    ));
    assert!(
        serde_json::from_str::<serde_json::Value>(&error[error.find('{').unwrap_or(0)..]).is_err(),
        "这条用例必须真的是截断载荷"
    );

    let (kind, response, report) = classify_turn_failure(&error);

    assert_eq!(kind, TurnFailureKind::Failed);
    assert_eq!(
        response,
        format!(
            "{FAILED_RESPONSE_PREFIX}Image too small (area=64px), minimum required area: >256px（invalid_parameter）"
        ),
        "截断的载荷也要给出一句人话，而不是原始 JSON"
    );
    assert!(!response.contains("\"event\":\"run_failed\""));
    assert_eq!(report.code, "invalid_parameter");
    assert_eq!(report.http_status, Some(400));
}

#[test]
fn terminal_payload_carries_the_structured_failure() {
    let error = provider_failure(
        r#"{"category":"provider_transport","code":"upstream_503","redactedMessage":"上游返回 503","httpStatus":503,"retryable":true}"#,
    );
    let (kind, response, report) = classify_turn_failure(&error);
    let events = failed_turn_terminal_events(FailedTurnTerminalInput {
        action_id: "action-1",
        action_kind: "user_input",
        session_id: "session-1",
        kind,
        response: &response,
        failure: report,
        transport_context: serde_json::json!({ "channel": "desktop" }),
        recorded_at_ms: 1_000,
        warnings: &[],
        tool_names: &[],
    })
    .expect("失败终态事件应可构造");

    let completed = events
        .iter()
        .find(|event| event.event_type == TURN_COMPLETED_EVENT)
        .expect("必须发布终态事件");
    let payload: serde_json::Value =
        serde_json::from_str(&completed.payload_json).expect("载荷是 JSON");
    assert_eq!(payload["status"], "failed");
    assert_eq!(payload["failure"]["code"], "upstream_503");
    assert_eq!(payload["failure"]["httpStatus"], 503);
    assert_eq!(payload["failure"]["retryable"], true);
    assert_eq!(
        payload["toolNames"],
        serde_json::json!([]),
        "零工具终态必须显式写空数组：投影靠它跳过整轮事件日志回扫"
    );
    assert!(
        !payload["response"]
            .as_str()
            .unwrap_or_default()
            .contains("{"),
        "正文里不再出现原始载荷"
    );
}

/// 失败终态也要带工具名：这一轮跑过工具、随后失败时，投影与界面都不能当成纯问答。
#[test]
fn terminal_payload_carries_tool_names_when_the_turn_used_tools() {
    let error = provider_failure(
        r#"{"category":"provider_transport","code":"upstream_503","redactedMessage":"上游返回 503"}"#,
    );
    let (kind, response, report) = classify_turn_failure(&error);
    let names = vec!["read_file".to_owned(), "grep".to_owned()];
    let events = failed_turn_terminal_events(FailedTurnTerminalInput {
        action_id: "action-1",
        action_kind: "user_input",
        session_id: "session-1",
        kind,
        response: &response,
        failure: report,
        transport_context: serde_json::json!({ "channel": "desktop" }),
        recorded_at_ms: 1_000,
        warnings: &[],
        tool_names: &names,
    })
    .expect("失败终态事件应可构造");

    let payload: serde_json::Value = serde_json::from_str(
        &events
            .iter()
            .find(|event| event.event_type == TURN_COMPLETED_EVENT)
            .expect("必须发布终态事件")
            .payload_json,
    )
    .expect("载荷是 JSON");
    assert_eq!(
        payload["toolNames"],
        serde_json::json!(["read_file", "grep"]),
        "失败终态必须带上本轮工具名"
    );
}

#[test]
fn terminal_payload_carries_persona_warnings() {
    let error = provider_failure(
        r#"{"category":"provider_transport","code":"upstream_503","redactedMessage":"上游返回 503"}"#,
    );
    let (kind, response, report) = classify_turn_failure(&error);
    let warnings = vec!["人设未装配：读取 SOUL.md 失败（拒绝访问）".to_owned()];
    let events = failed_turn_terminal_events(FailedTurnTerminalInput {
        action_id: "action-1",
        action_kind: "user_input",
        session_id: "session-1",
        kind,
        response: &response,
        failure: report,
        transport_context: serde_json::json!({ "channel": "desktop" }),
        recorded_at_ms: 1_000,
        warnings: &warnings,
        tool_names: &[],
    })
    .expect("失败终态事件应可构造");

    // 告警挂在终态 lifecycle wire 事件里：序列化后必须能看到原文。
    let emitted = events
        .iter()
        .map(|event| event.payload_json.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        emitted.contains("人设未装配：读取 SOUL.md 失败（拒绝访问）"),
        "失败终态事件必须携带人格告警：{emitted}"
    );
}

#[test]
fn terminal_payload_carries_channel_attempts_and_provider_attribution() {
    // 真机样本：中继回 response.failed 且不给 code，渠道链已尝试 2 次。
    let error = provider_failure(
        r#"{"category":"provider_transport","code":"runtime_failed","redactedMessage":"provider response failed：code=upstream_stream_aborted；Unable to forward upstream stream","httpStatus":200,"retryable":true,"replaySafe":false,"attemptCount":2,"providerEventType":"response.failed","upstreamRequestId":"req-9"}"#,
    );
    let (kind, _, report) = classify_turn_failure(&error);
    assert_eq!(kind, TurnFailureKind::Failed);
    assert_eq!(report.attempt_count, Some(2));
    assert_eq!(
        report.provider_event_type.as_deref(),
        Some("response.failed")
    );
    assert_eq!(report.upstream_request_id.as_deref(), Some("req-9"));

    let events = failed_turn_terminal_events(FailedTurnTerminalInput {
        action_id: "action-1",
        action_kind: "user_input",
        session_id: "session-1",
        kind,
        response: "占位",
        failure: report,
        transport_context: serde_json::json!({ "channel": "desktop" }),
        recorded_at_ms: 1_000,
        warnings: &[],
        tool_names: &[],
    })
    .expect("失败终态事件应可构造");
    let payload: serde_json::Value = serde_json::from_str(
        &events
            .iter()
            .find(|event| event.event_type == TURN_COMPLETED_EVENT)
            .expect("必须发布终态事件")
            .payload_json,
    )
    .expect("载荷是 JSON");
    assert_eq!(payload["failure"]["attemptCount"], 2);
    assert_eq!(payload["failure"]["providerEventType"], "response.failed");
    assert_eq!(payload["failure"]["upstreamRequestId"], "req-9");
}
