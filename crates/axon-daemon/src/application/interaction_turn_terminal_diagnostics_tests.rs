//! 失败诊断字段在 Daemon 终态报告中的贯通测试。

use super::*;

/// 造一条与生产同形的失败明细：自然语言前缀 + `run_failed` 载荷。
fn provider_failure(failure_json: &str, provider_error_json: &str) -> String {
    let payload = format!(
        r#"{{"event":"run_failed","status":"failed","sessionId":"session-1","provider":"cpa","model":"gemini-3.8-flash-high","httpStatus":null,"content":null,"failure":{failure_json},"providerError":{provider_error_json},"channelAttempts":[],"warnings":[]}}"#
    );
    format!("Provider turn 执行失败，退出码 1：{payload}")
}

#[test]
fn structured_failure_keeps_provider_native_and_program_diagnostics() {
    let error = provider_failure(
        r#"{"category":"provider_transport","code":"invalid_parameter","providerProtocol":"anthropic","redactedMessage":"Image too small","httpStatus":400,"retryable":true,"failureKind":"invalid_request","missingField":"messages","callIndex":3,"providerErrorType":"invalid_request_error","providerErrorParam":"messages.0.content"}"#,
        "null",
    );

    let (kind, _, report) = classify_turn_failure(&error);

    assert_eq!(kind, TurnFailureKind::Failed);
    assert_eq!(report.provider_protocol.as_deref(), Some("anthropic"));
    assert_eq!(report.failure_kind.as_deref(), Some("invalid_request"));
    assert_eq!(report.missing_field.as_deref(), Some("messages"));
    assert_eq!(report.call_index, Some(3));
    assert_eq!(
        report.provider_error_type.as_deref(),
        Some("invalid_request_error")
    );
    assert_eq!(
        report.provider_error_param.as_deref(),
        Some("messages.0.content")
    );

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

    assert_eq!(payload["failure"]["providerProtocol"], "anthropic");
    assert_eq!(payload["failure"]["failureKind"], "invalid_request");
    assert_eq!(payload["failure"]["missingField"], "messages");
    assert_eq!(payload["failure"]["callIndex"], 3);
    assert_eq!(
        payload["failure"]["providerErrorType"],
        "invalid_request_error"
    );
    assert_eq!(
        payload["failure"]["providerErrorParam"],
        "messages.0.content"
    );
}

#[test]
fn top_level_provider_error_fills_missing_failure_diagnostics() {
    let error = provider_failure(
        r#"{"category":"provider_transport","code":"runtime_failed","redactedMessage":"请求被拒绝","httpStatus":400,"retryable":false}"#,
        r#"{"errorType":"invalid_request_error","code":"invalid_parameter","param":"reasoning_summary","message":"请求被拒绝"}"#,
    );

    let (kind, _, report) = classify_turn_failure(&error);

    assert_eq!(kind, TurnFailureKind::Failed);
    assert_eq!(
        report.provider_error_type.as_deref(),
        Some("invalid_request_error")
    );
    assert_eq!(
        report.provider_error_param.as_deref(),
        Some("reasoning_summary")
    );
}

#[test]
fn truncated_payload_still_scans_new_diagnostics() {
    let error = provider_failure(
        r#"{"category":"provider_transport","code":"invalid_parameter","providerErrorType":"invalid_request_error","providerErrorParam":"messages.0.content","redactedMessage":"Image too small","httpStatus":400,"retryable":true,"failureKind":"invalid_request","missingField":"messages","callIndex":3}"#,
        "null",
    );
    let truncated = format!("{}...", error.chars().take(450).collect::<String>());
    assert!(
        serde_json::from_str::<serde_json::Value>(&truncated[truncated.find('{').unwrap_or(0)..])
            .is_err(),
        "这条用例必须真的是截断载荷"
    );

    let (kind, _, report) = classify_turn_failure(&truncated);

    assert_eq!(kind, TurnFailureKind::Failed);
    assert_eq!(
        report.provider_error_type.as_deref(),
        Some("invalid_request_error")
    );
    assert_eq!(
        report.provider_error_param.as_deref(),
        Some("messages.0.content")
    );
}
