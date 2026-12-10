use axon_agent_runtime::{ExecutionEvidenceKind, ExecutionEvidenceStatus, ProviderToolCall};

use super::{build_execution_evidence, selected_skill_execution};
use crate::run_commands::run_tool_loop::RunToolReceipt;

#[test]
fn filesystem_write_requires_later_validation_receipt() {
    let receipts = vec![
        receipt("call-edit", "builtin.edit", true, "completed"),
        receipt("call-test", "builtin.shell_command", false, "completed"),
    ];
    let evidence = build_execution_evidence(&receipts);

    assert_eq!(
        evidence.records[0].kind,
        ExecutionEvidenceKind::ArtifactWrite
    );
    assert_eq!(
        evidence.records[0].status,
        ExecutionEvidenceStatus::Verified
    );
    assert_eq!(evidence.records[0].verification_refs, vec!["receipt:2"]);
}

#[test]
fn failed_validation_marks_artifact_write_contradicted() {
    let receipts = vec![
        receipt("call-edit", "builtin.edit", true, "completed"),
        receipt("call-test", "builtin.shell_command", false, "failed"),
    ];
    let evidence = build_execution_evidence(&receipts);

    assert_eq!(
        evidence.records[0].status,
        ExecutionEvidenceStatus::Contradicted
    );
    assert!(evidence.records[0].verification_refs.is_empty());
}

#[test]
fn unvalidated_artifact_write_is_executed_but_not_verified() {
    let receipts = vec![receipt("call-edit", "builtin.edit", true, "completed")];
    let evidence = build_execution_evidence(&receipts);

    assert_eq!(
        evidence.records[0].status,
        ExecutionEvidenceStatus::Executed
    );
    assert!(!evidence.has_verified_execution());
}

#[test]
fn selected_skill_requires_matching_invocation_and_later_execution() {
    let calls = vec![ProviderToolCall::new(
        "call-skill",
        "builtin.invoke_skill",
        r#"{"skill_name":"release-notes"}"#,
    )];
    let receipts = vec![
        receipt("call-skill", "builtin.invoke_skill", false, "completed"),
        receipt("call-test", "builtin.shell_command", false, "completed"),
    ];
    let evidence = build_execution_evidence(&receipts);
    let selected = selected_skill_execution("release-notes", &calls, &receipts, &evidence);

    assert!(selected.execution_verified);
    assert_eq!(selected.evidence_refs, vec!["receipt:1", "receipt:2"]);
}

#[test]
fn selected_skill_without_goal_execution_is_not_verified() {
    let calls = vec![ProviderToolCall::new(
        "call-skill",
        "builtin.invoke_skill",
        r#"{"skill_name":"release-notes"}"#,
    )];
    let receipts = vec![receipt(
        "call-skill",
        "builtin.invoke_skill",
        false,
        "completed",
    )];
    let evidence = build_execution_evidence(&receipts);
    let selected = selected_skill_execution("release-notes", &calls, &receipts, &evidence);

    assert!(!selected.execution_verified);
}

/// 大规模回执下验证引用必须仍按原始运行顺序展开，`receipt:N` 身份不能被重新编号。
///
/// 该用例同时锁住倒序单遍扫描的正确性：一次写入后跟两千条验证回执。
#[test]
fn verification_refs_keep_original_receipt_identity_in_large_receipt_sets() {
    let mut receipts = vec![receipt("call-edit", "builtin.edit", true, "completed")];
    for index in 0..2_000 {
        receipts.push(receipt(
            &format!("call-{index}"),
            "builtin.shell_command",
            false,
            "completed",
        ));
    }

    let evidence = build_execution_evidence(&receipts);

    assert_eq!(evidence.records.len(), 2_001);
    assert_eq!(
        evidence.records[0].status,
        ExecutionEvidenceStatus::Verified
    );
    assert_eq!(evidence.records[0].verification_refs.len(), 2_000);
    assert_eq!(
        evidence.records[0]
            .verification_refs
            .first()
            .map(String::as_str),
        Some("receipt:2"),
        "首条验证引用必须指向紧随其后的原始回执"
    );
    assert_eq!(
        evidence.records[0]
            .verification_refs
            .last()
            .map(String::as_str),
        Some("receipt:2001"),
        "末条验证引用必须指向最后一条原始回执"
    );
}

/// 写入之前的验证不能倒着证明它：只有后续验证才算数。
#[test]
fn validation_before_artifact_write_does_not_verify_it() {
    let receipts = vec![
        receipt("call-test", "builtin.shell_command", false, "completed"),
        receipt("call-edit", "builtin.edit", true, "completed"),
    ];

    let evidence = build_execution_evidence(&receipts);

    assert_eq!(
        evidence.records[1].status,
        ExecutionEvidenceStatus::Executed
    );
    assert!(evidence.records[1].verification_refs.is_empty());
}

/// 先失败后成功的验证序列：只要存在后续成功验证，写入仍判已验证。
#[test]
fn failed_validation_before_later_success_keeps_write_verified() {
    let receipts = vec![
        receipt("call-edit", "builtin.edit", true, "completed"),
        receipt("call-test-1", "builtin.shell_command", false, "failed"),
        receipt("call-test-2", "builtin.shell_command", false, "completed"),
    ];

    let evidence = build_execution_evidence(&receipts);

    assert_eq!(
        evidence.records[0].status,
        ExecutionEvidenceStatus::Verified
    );
    assert_eq!(evidence.records[0].verification_refs, vec!["receipt:3"]);
}

/// 写入之后的写入不是验证：两条写入只能共享后续的真实验证回执。
#[test]
fn later_artifact_write_does_not_count_as_validation() {
    let receipts = vec![
        receipt("call-edit-1", "builtin.edit", true, "completed"),
        receipt("call-edit-2", "builtin.edit", true, "completed"),
        receipt("call-test", "builtin.shell_command", false, "completed"),
    ];

    let evidence = build_execution_evidence(&receipts);

    assert_eq!(evidence.records[0].verification_refs, vec!["receipt:3"]);
    assert_eq!(evidence.records[1].verification_refs, vec!["receipt:3"]);
}

fn receipt(id: &str, tool_name: &str, wrote: bool, status: &str) -> RunToolReceipt {
    RunToolReceipt {
        tool_call_id: 1,
        part_id: format!("part:{id}"),
        provider_call_id: id.to_owned(),
        tool_name: tool_name.to_owned(),
        status: status.to_owned(),
        summary: "fixture".to_owned(),
        metadata: None,
        error_type: None,
        remote_trigger_allowed: false,
        filesystem_write_performed: wrote,
        output_ref: None,
        duration_ms: None,
    }
}
