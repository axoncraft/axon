//! 换窗 rollover note 中携带活动计划（active_plan）的回归测试。

use crate::{AgentModelMessage, AgentModelMessageKind, AgentRuntimeNoteKind};

fn checkpoint_summary(goal: &str, next: &str) -> String {
    format!(
        "P0:\nTASK:\n{goal}\nCONSTRAINTS:\n保持已知约束\nVERIFIED:\n已完成已知验证\nOPEN:\n继续下一步\nTOOLS:\n{next}"
    )
}

/// 换窗时把最近一次 update_plan 完整快照并入 rollover note，避免界面有计划、模型无计划。
#[test]
fn fresh_window_carries_active_plan_in_rollover_note() {
    use serde_json::json;

    let checkpoint = crate::CanonicalCheckpoint::parse(&checkpoint_summary("任务", "- none"), &[])
        .expect("摘要应通过完整性门禁");
    let plan = crate::UpdatePlanToolExecutionReceipt {
        schema_version: crate::UPDATE_PLAN_TOOL_SCHEMA_VERSION,
        kind: crate::UPDATE_PLAN_RECEIPT_KIND.to_owned(),
        title: "计划".to_owned(),
        explanation: None,
        plan: vec![crate::UpdatePlanStep {
            step: "跨窗保留的步骤".to_owned(),
            status: crate::UpdatePlanStepStatus::InProgress,
            verification: None,
        }],
        completed_steps: 1,
        total_steps: 4,
    };
    let output = json!({
        "tool": "update_plan",
        "status": "completed",
        "summary": "计划已更新：1/4 步完成",
        "metadata": plan,
    })
    .to_string();
    let messages = vec![
        AgentModelMessage::tool_result("call-plan", output, true),
        AgentModelMessage::text("user", "继续推进"),
    ];

    let compacted =
        crate::insert_then_compress::rebuild_with_digest_for_test(&messages, &checkpoint, None);

    let notes = compacted
        .messages
        .iter()
        .filter(|message| {
            message.kind == AgentModelMessageKind::RuntimeNote(AgentRuntimeNoteKind::RolloverDigest)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        notes.len(),
        1,
        "计划必须并入同一条 rollover note，不新增消息"
    );
    let note = notes[0];
    assert!(note.content.contains(crate::ACTIVE_PLAN_OPEN));
    assert!(note.content.contains("跨窗保留的步骤"));
    assert!(note.content.contains("builtin.update_plan"));
    assert_eq!(
        crate::latest_active_plan(&compacted.messages)
            .expect("换窗后的历史必须能直接读回计划")
            .completed_steps,
        1
    );
}

#[test]
fn fresh_window_omits_active_plan_when_none_recorded() {
    let checkpoint = crate::CanonicalCheckpoint::parse(&checkpoint_summary("任务", "- none"), &[])
        .expect("摘要应通过完整性门禁");
    let compacted =
        crate::insert_then_compress::rebuild_with_digest_for_test(&[], &checkpoint, None);
    assert!(
        !compacted
            .messages
            .iter()
            .any(|message| message.content.contains(crate::ACTIVE_PLAN_OPEN))
    );
}
