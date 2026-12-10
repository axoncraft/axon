use super::{
    DurableGovernancePayload, GOVERNANCE_PAYLOAD_VERSION, GovernanceSessionReference,
    governance_error_is_retryable, payload_client_channel,
};

#[test]
fn authentication_and_payload_errors_are_not_retried() {
    assert!(!governance_error_is_retryable(
        "API key 环境变量未设置：ANTHROPIC_AUTH_TOKEN"
    ));
    assert!(!governance_error_is_retryable(
        "governance payload JSON 无效"
    ));
    assert!(!governance_error_is_retryable(
        "governance 会话记录不可用：session_id=s1, assistant_part_id=a1"
    ));
}

#[test]
fn transient_self_iteration_failure_remains_retryable() {
    assert!(governance_error_is_retryable(
        "governance 自我迭代有 1 个子任务未完成"
    ));
}

#[test]
fn governance_payload_preserves_client_channel_for_self_iteration() {
    let payload = DurableGovernancePayload {
        version: GOVERNANCE_PAYLOAD_VERSION,
        config_path: std::path::PathBuf::from("config.toml"),
        session_record: GovernanceSessionReference {
            session_id: "s1".to_owned(),
            thread_id: "t1".to_owned(),
            assistant_part_id: "a1".to_owned(),
            parent_session_id: None,
            parent_thread_id: None,
            cwd: None,
            provider: "p".to_owned(),
            model: "m".to_owned(),
            selected_skill_name: None,
        },
        selected_skill_source_ref: None,
        memory_recall: None,
        memory_usefulness: None,
        persona_disclosure: None,
        agent_identity: None,
        persona_scene: Some(serde_json::json!({ "channel": "desktop" })),
        client_channel: Some("app".to_owned()),
    };
    assert_eq!(
        payload_client_channel(&payload),
        axon_client_identity::ClientChannel::App
    );

    let mut legacy = payload;
    legacy.client_channel = None;
    assert_eq!(
        payload_client_channel(&legacy),
        axon_client_identity::ClientChannel::Desktop
    );
}
