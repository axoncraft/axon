//! 会话恢复时 active_plan 兜底注入与幂等性测试。

use super::tests::thread_detail;
use super::{
    message_may_carry_active_plan, model_message_history_value, thread_model_history_json,
};
use axon_agent_runtime::{AgentModelMessage, AgentRuntimeNoteKind, UpdatePlanToolExecutionReceipt};
use axon_session::{ThreadCompaction, ThreadHistoryItem, ThreadHistoryStatus, Turn, TurnStatus};

/// 存量已换窗会话恢复时，可见窗口没有 update_plan 回执，也不该把界面里的计划丢掉。
#[test]
fn restored_history_carries_active_plan_from_turn_receipts() {
    let plan = UpdatePlanToolExecutionReceipt {
        schema_version: axon_agent_runtime::UPDATE_PLAN_TOOL_SCHEMA_VERSION,
        kind: axon_agent_runtime::UPDATE_PLAN_RECEIPT_KIND.to_owned(),
        title: "计划".to_owned(),
        explanation: None,
        plan: vec![axon_agent_runtime::UpdatePlanStep {
            step: "恢复兜底步骤".to_owned(),
            status: axon_agent_runtime::UpdatePlanStepStatus::InProgress,
            verification: None,
        }],
        completed_steps: 1,
        total_steps: 3,
    };
    let receipt = axon_session::ThreadHistoryReceipt {
        status: ThreadHistoryStatus::Completed,
        summary: "计划已更新：1/3 步完成".to_owned(),
        metadata: Some(serde_json::to_value(&plan).expect("回执序列化")),
        output_ref: None,
        error_type: None,
        remote_trigger_allowed: false,
        filesystem_write_performed: false,
        duration_ms: None,
    };
    let turn = Turn {
        turn_id: "turn-plan".to_owned(),
        sequence: 0,
        status: TurnStatus::Completed,
        history_items: vec![ThreadHistoryItem::ToolResult {
            sequence: 0,
            provider_turn_id: 1,
            part_id: "part-plan".to_owned(),
            tool_call_id: "call-plan".to_owned(),
            operation_id: "op-plan".to_owned(),
            provider_call_id: "provider-plan".to_owned(),
            tool_name: "update_plan".to_owned(),
            content: String::new(),
            status: ThreadHistoryStatus::Completed,
            receipt: Some(Box::new(receipt)),
            provider_metadata: None,
        }],
        token_usage_json: None,
        started_at_ms: 1,
        completed_at_ms: Some(2),
        interrupted_at_ms: None,
        failure: None,
    };
    let compaction = ThreadCompaction {
        history_json: "[]".to_owned(),
        through_sequence: 1,
        checkpoint_text: "摘要".to_owned(),
        recorded_at_ms: 3,
        boundary: None,
    };
    let detail = thread_detail(vec![turn], Some(compaction));

    let first = thread_model_history_json(&detail).expect("历史应可装配");
    let second = thread_model_history_json(&detail).expect("重复装配应稳定");
    assert_eq!(first, second, "恢复兜底必须逐字节幂等，不砸前缀缓存");
    assert!(first.contains(axon_agent_runtime::ACTIVE_PLAN_OPEN));
    assert!(first.contains("恢复兜底步骤"));
}

/// 换窗 note 已带同一份计划快照时，恢复兜底不得再插一条，避免每恢复一次多一份。
#[test]
fn restored_history_does_not_duplicate_carried_active_plan() {
    let plan = UpdatePlanToolExecutionReceipt {
        schema_version: axon_agent_runtime::UPDATE_PLAN_TOOL_SCHEMA_VERSION,
        kind: axon_agent_runtime::UPDATE_PLAN_RECEIPT_KIND.to_owned(),
        title: "计划".to_owned(),
        explanation: None,
        plan: vec![],
        completed_steps: 2,
        total_steps: 2,
    };
    let note = AgentModelMessage::runtime_note(
        AgentRuntimeNoteKind::RolloverDigest,
        axon_agent_runtime::active_plan_note_text(&plan),
    );
    let receipt = axon_session::ThreadHistoryReceipt {
        status: ThreadHistoryStatus::Completed,
        summary: "计划已更新：2/2 步完成".to_owned(),
        metadata: Some(serde_json::to_value(&plan).expect("回执序列化")),
        output_ref: None,
        error_type: None,
        remote_trigger_allowed: false,
        filesystem_write_performed: false,
        duration_ms: None,
    };
    let turn = Turn {
        turn_id: "turn-plan".to_owned(),
        sequence: 0,
        status: TurnStatus::Completed,
        history_items: vec![ThreadHistoryItem::ToolResult {
            sequence: 0,
            provider_turn_id: 1,
            part_id: "part-plan".to_owned(),
            tool_call_id: "call-plan".to_owned(),
            operation_id: "op-plan".to_owned(),
            provider_call_id: "provider-plan".to_owned(),
            tool_name: "update_plan".to_owned(),
            content: String::new(),
            status: ThreadHistoryStatus::Completed,
            receipt: Some(Box::new(receipt)),
            provider_metadata: None,
        }],
        token_usage_json: None,
        started_at_ms: 1,
        completed_at_ms: Some(2),
        interrupted_at_ms: None,
        failure: None,
    };
    let compaction = ThreadCompaction {
        history_json: serde_json::to_string(&vec![
            serde_json::to_value(&note).expect("note 序列化"),
        ])
        .expect("历史序列化"),
        through_sequence: 1,
        checkpoint_text: "摘要".to_owned(),
        recorded_at_ms: 3,
        boundary: None,
    };
    let detail = thread_detail(vec![turn], Some(compaction));

    let json = thread_model_history_json(&detail).expect("历史应可装配");
    assert_eq!(
        json.matches(axon_agent_runtime::ACTIVE_PLAN_OPEN).count(),
        1,
        "同一计划快照只能出现一次：{json}"
    );
}

/// 可见交接 note 带的是旧快照、detail.turns 已有更新快照时，
/// 恢复兜底必须插在旧块之后，确保逆序读到的最新快照是新补的那份。
#[test]
fn restored_history_prefers_newer_plan_over_older_carried_block() {
    let older = UpdatePlanToolExecutionReceipt {
        schema_version: axon_agent_runtime::UPDATE_PLAN_TOOL_SCHEMA_VERSION,
        kind: axon_agent_runtime::UPDATE_PLAN_RECEIPT_KIND.to_owned(),
        title: "计划".to_owned(),
        explanation: None,
        plan: vec![axon_agent_runtime::UpdatePlanStep {
            step: "旧步骤".to_owned(),
            status: axon_agent_runtime::UpdatePlanStepStatus::Completed,
            verification: None,
        }],
        completed_steps: 1,
        total_steps: 2,
    };
    let newer = UpdatePlanToolExecutionReceipt {
        plan: vec![axon_agent_runtime::UpdatePlanStep {
            step: "新步骤".to_owned(),
            status: axon_agent_runtime::UpdatePlanStepStatus::InProgress,
            verification: None,
        }],
        completed_steps: 1,
        ..older.clone()
    };
    let note = AgentModelMessage::runtime_note(
        AgentRuntimeNoteKind::RolloverDigest,
        axon_agent_runtime::active_plan_note_text(&older),
    );
    let receipt = axon_session::ThreadHistoryReceipt {
        status: ThreadHistoryStatus::Completed,
        summary: "计划已更新：1/2 步完成".to_owned(),
        metadata: Some(serde_json::to_value(&newer).expect("回执序列化")),
        output_ref: None,
        error_type: None,
        remote_trigger_allowed: false,
        filesystem_write_performed: false,
        duration_ms: None,
    };
    let turn = Turn {
        turn_id: "turn-plan-newer".to_owned(),
        sequence: 0,
        status: TurnStatus::Completed,
        history_items: vec![ThreadHistoryItem::ToolResult {
            sequence: 0,
            provider_turn_id: 1,
            part_id: "part-plan".to_owned(),
            tool_call_id: "call-plan".to_owned(),
            operation_id: "op-plan".to_owned(),
            provider_call_id: "provider-plan".to_owned(),
            tool_name: "update_plan".to_owned(),
            content: String::new(),
            status: ThreadHistoryStatus::Completed,
            receipt: Some(Box::new(receipt)),
            provider_metadata: None,
        }],
        token_usage_json: None,
        started_at_ms: 1,
        completed_at_ms: Some(2),
        interrupted_at_ms: None,
        failure: None,
    };
    let compaction = ThreadCompaction {
        history_json: serde_json::to_string(&vec![
            serde_json::to_value(&note).expect("note 序列化"),
        ])
        .expect("历史序列化"),
        through_sequence: 1,
        checkpoint_text: "摘要".to_owned(),
        recorded_at_ms: 3,
        boundary: None,
    };
    let detail = thread_detail(vec![turn], Some(compaction));

    let json = thread_model_history_json(&detail).expect("历史应可装配");
    let messages: Vec<AgentModelMessage> =
        serde_json::from_str(&json).expect("模型消息应可反序列化");
    let latest = axon_agent_runtime::latest_active_plan(&messages).expect("应有计划快照");
    assert_eq!(latest.plan[0].step, "新步骤");
}

/// 快筛的字段路径必须与 `AgentModelMessage` 的 serde 形状一致：
/// 交接 note 走 `content` 的 `<active-plan>`，工具回执走 `provider_metadata.tool_result.output`。
#[test]
fn active_plan_fast_filter_matches_serialized_message_shape() {
    let note = AgentModelMessage::runtime_note(
        AgentRuntimeNoteKind::RolloverDigest,
        "前置说明 <active-plan>\n{}\n</active-plan>",
    );
    let note_value = model_message_history_value(&note).expect("note 序列化");
    assert!(
        message_may_carry_active_plan(&note_value),
        "交接 note 的 content 必须命中快筛"
    );

    let tool_result = AgentModelMessage::tool_result(
        "call-plan",
        r#"{"tool":"update_plan","status":"completed","metadata":{}}"#,
        true,
    );
    let tool_value = model_message_history_value(&tool_result).expect("tool result 序列化");
    assert!(
        message_may_carry_active_plan(&tool_value),
        "tool_result 的 provider_metadata.tool_result.output 必须命中快筛"
    );

    let plain = AgentModelMessage::text("user", "普通消息");
    let plain_value = model_message_history_value(&plain).expect("普通消息序列化");
    assert!(!message_may_carry_active_plan(&plain_value));
}
