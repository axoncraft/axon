//! 换窗时自动带入最近一次 `update_plan` 完整快照。
//!
//! 只在换窗 replacement 构建与存量会话恢复时调用，绝不进入每轮请求路径；
//! 普通轮次的历史消息原样回放，因此不额外消耗 token 也不扰动 prompt cache。

use serde_json::Value;

use crate::{
    AgentModelMessage, UPDATE_PLAN_RECEIPT_KIND, UPDATE_PLAN_TOOL_SCHEMA_VERSION,
    UpdatePlanToolExecutionReceipt,
};

/// `<active-plan>` 块开始标记。
pub const ACTIVE_PLAN_OPEN: &str = "<active-plan>";
/// `<active-plan>` 块结束标记。
pub const ACTIVE_PLAN_CLOSE: &str = "</active-plan>";

/// 从消息序列中取最近一次有效的 `update_plan` 完整快照。
///
/// 逆序扫描、字面量快筛，首命中即停；带 `<active-plan>` 块的旧窗口交接 note 也作为来源，
/// 以支撑连续多次换窗。
#[must_use]
pub fn latest_active_plan(
    messages: &[AgentModelMessage],
) -> Option<UpdatePlanToolExecutionReceipt> {
    for message in messages.iter().rev() {
        if let Some(receipt) = plan_from_tool_result(message) {
            return Some(receipt);
        }
        if let Some(receipt) = plan_from_block(&message.content) {
            return Some(receipt);
        }
    }
    None
}

/// 渲染可并入换窗交接 note 的 `<active-plan>` 段。
#[must_use]
pub fn active_plan_note_text(receipt: &UpdatePlanToolExecutionReceipt) -> String {
    format!(
        "\n当前计划（换窗自动带入的最近一次 update_plan 完整快照；有任何进展或计划变更请立即调用 builtin.update_plan 提交完整快照，收尾前先核对本快照并确认步骤状态与 verification 已如实落盘）：\n{}\n",
        render_active_plan_block(receipt)
    )
}

/// 渲染 `<active-plan>` 块；内容即回执 JSON，与模型在工具回执中见过的结构一致。
#[must_use]
pub fn render_active_plan_block(receipt: &UpdatePlanToolExecutionReceipt) -> String {
    let json = serde_json::to_string(receipt).unwrap_or_else(|_| "{}".to_owned());
    format!("{ACTIVE_PLAN_OPEN}\n{json}\n{ACTIVE_PLAN_CLOSE}")
}

/// 从 thread 历史落盘的 `ToolResult.receipt.metadata` 解析 `update_plan` 回执。
///
/// 供会话恢复兜底使用：即便可见窗口已换窗、工具回执被裁掉，
/// `detail.turns` 里仍保留着完整回执元数据。
#[must_use]
pub fn active_plan_from_metadata(metadata: &Value) -> Option<UpdatePlanToolExecutionReceipt> {
    parse_receipt(metadata)
}

/// 从一条 tool 结果消息解析 `update_plan` 回执。
fn plan_from_tool_result(message: &AgentModelMessage) -> Option<UpdatePlanToolExecutionReceipt> {
    let output = message
        .provider_metadata
        .as_ref()?
        .tool_result
        .as_ref()?
        .output
        .as_str();
    if !output.contains("update_plan") {
        return None;
    }
    let envelope: Value = serde_json::from_str(output).ok()?;
    if envelope.get("status")?.as_str()? != "completed" {
        return None;
    }
    parse_receipt(envelope.get("metadata")?)
}

/// 从交接 note 内容中解析最后一个 `<active-plan>` 块。
fn plan_from_block(content: &str) -> Option<UpdatePlanToolExecutionReceipt> {
    if !content.contains(ACTIVE_PLAN_OPEN) {
        return None;
    }
    let start = content.rfind(ACTIVE_PLAN_OPEN)? + ACTIVE_PLAN_OPEN.len();
    let end = content[start..].find(ACTIVE_PLAN_CLOSE)? + start;
    parse_receipt(&serde_json::from_str::<Value>(content[start..end].trim()).ok()?)
}

fn parse_receipt(value: &Value) -> Option<UpdatePlanToolExecutionReceipt> {
    if value.get("kind")?.as_str()? != UPDATE_PLAN_RECEIPT_KIND
        || value.get("schemaVersion")?.as_u64()? != u64::from(UPDATE_PLAN_TOOL_SCHEMA_VERSION)
    {
        return None;
    }
    serde_json::from_value::<UpdatePlanToolExecutionReceipt>(value.clone()).ok()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn receipt(completed: usize, total: usize, step: &str) -> UpdatePlanToolExecutionReceipt {
        UpdatePlanToolExecutionReceipt {
            schema_version: UPDATE_PLAN_TOOL_SCHEMA_VERSION,
            kind: UPDATE_PLAN_RECEIPT_KIND.to_owned(),
            title: "计划".to_owned(),
            explanation: None,
            plan: vec![crate::UpdatePlanStep {
                step: step.to_owned(),
                status: crate::UpdatePlanStepStatus::InProgress,
                verification: None,
            }],
            completed_steps: completed,
            total_steps: total,
        }
    }

    fn tool_result_message(
        receipt: &UpdatePlanToolExecutionReceipt,
        status: &str,
    ) -> AgentModelMessage {
        let output = json!({
            "tool": "update_plan",
            "status": status,
            "summary": format!("计划已更新：{}/{} 步完成", receipt.completed_steps, receipt.total_steps),
            "metadata": receipt,
        })
        .to_string();
        AgentModelMessage::tool_result("call-plan", output, status == "completed")
    }

    fn note_message(content: String) -> AgentModelMessage {
        AgentModelMessage::runtime_note(crate::AgentRuntimeNoteKind::RolloverDigest, content)
    }

    #[test]
    fn picks_latest_completed_plan_receipt() {
        let older = receipt(0, 3, "旧步骤");
        let newer = receipt(1, 3, "新步骤");
        let messages = vec![
            tool_result_message(&older, "completed"),
            AgentModelMessage::text("tool", "无关输出 update_plan"),
            tool_result_message(&newer, "completed"),
        ];
        let found = latest_active_plan(&messages).expect("应找到最新计划");
        assert_eq!(found.completed_steps, 1);
        assert_eq!(found.plan[0].step, "新步骤");
    }

    #[test]
    fn ignores_failed_or_unrelated_receipts() {
        let failed = receipt(2, 3, "失败步骤");
        let bad_version = json!({
            "tool": "update_plan",
            "status": "completed",
            "metadata": {"kind": "update_plan", "schemaVersion": 999, "plan": []},
        })
        .to_string();
        let messages = vec![
            tool_result_message(&failed, "failed"),
            AgentModelMessage::tool_result("call-bad", bad_version, true),
        ];
        assert!(latest_active_plan(&messages).is_none());
    }

    #[test]
    fn carries_plan_across_rollover_blocks() {
        let plan = receipt(2, 5, "跨窗步骤");
        let note = note_message(format!("前置说明。{}", active_plan_note_text(&plan)));
        let messages = vec![note, AgentModelMessage::text("user", "继续")];
        let found = latest_active_plan(&messages).expect("应从交接 note 读回计划");
        assert_eq!(found.completed_steps, 2);
        assert_eq!(found.plan[0].step, "跨窗步骤");
    }

    #[test]
    fn renders_parseable_plan_block() {
        let plan = receipt(1, 4, "渲染步骤");
        let block = render_active_plan_block(&plan);
        let message = note_message(active_plan_note_text(&plan));
        let found = latest_active_plan(&[message]).expect("渲染块应可解析");
        assert_eq!(found.plan[0].step, "渲染步骤");
        assert!(block.starts_with(ACTIVE_PLAN_OPEN));
    }
}
