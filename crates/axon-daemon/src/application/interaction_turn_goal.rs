//! 目标执行与收口的纯函数：结果记录、结论事件与来源标识解析。
//!
//! 从 `interaction_turn_runner` 拆出：这些函数只做目标语义的映射，不持有运行态，
//! 独立成篇让主文件回到可读规模，也让目标相关的改动集中在一处。

use axon_crypto::sha256_hex;
use axon_domain::{
    ExecutionRecord, LedgerEvent, LedgerEventId, ResultErrorKind, ResultId, ResultRecord,
};

use super::{GOAL_STAGE_SOURCE_PREFIX, GOAL_UPDATE_SOURCE_PREFIX};

/// 从后继轮次的来源键解析目标标识：`goal-update:{goal_id}:{n}` 与 `goal-stage:{goal_id}:{stage}`。
pub(crate) fn derived_goal_id(source_message_id: &str) -> Option<axon_domain::GoalId> {
    for prefix in [GOAL_UPDATE_SOURCE_PREFIX, GOAL_STAGE_SOURCE_PREFIX] {
        if let Some(rest) = source_message_id.strip_prefix(prefix) {
            let goal_id = rest.split(':').next()?;
            return axon_domain::GoalId::new(goal_id.to_owned()).ok();
        }
    }
    None
}

/// 重试轮标识回落到账本标识：`{execution_id}-r{attempt}` 去掉重试后缀。
///
/// 后缀只在目标执行重投时写入，形状由本模块自己决定，因此解析它是安全的；
/// 其余标识原样返回，交给精确查找判空。
pub(crate) fn retry_base_execution_id(interaction_id: &str) -> String {
    match interaction_id.rsplit_once("-r") {
        Some((head, suffix))
            if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) =>
        {
            head.to_owned()
        }
        _ => interaction_id.to_owned(),
    }
}

/// 目标执行的结论记录：成功取本轮正文摘要，失败取固定说明并标注错误类别。
///
/// 标识优先用 `execution_id`（可读且便于回查），超长时退到它的摘要哈希，保证 `ResultId`
/// 始终合法；脱敏与长度上限由调用方传入的摘要自身承担，这里只做定长截断。
pub(crate) fn goal_execution_result(
    execution: &ExecutionRecord,
    goal: &axon_domain::GoalRecord,
    succeeded: bool,
    summary: Option<&str>,
    now_ms: u64,
) -> Option<ResultRecord> {
    let result_id = ResultId::new(format!("result-goal-{}", execution.execution_id.as_str()))
        .ok()
        .or_else(|| {
            ResultId::new(format!(
                "result-goal-{}",
                &sha256_hex(execution.execution_id.as_str())[..16]
            ))
            .ok()
        })?;
    let fallback = if succeeded {
        "目标执行完成，但本轮没有产出正文摘要。"
    } else {
        "目标执行失败，未能产出可交付结论。"
    };
    let mut text = summary.unwrap_or(fallback).trim().to_owned();
    if text.is_empty() {
        text = fallback.to_owned();
    }
    if text.chars().count() > axon_domain::GOAL_RESULT_SUMMARY_MAX_CHARS {
        text = text
            .chars()
            .take(axon_domain::GOAL_RESULT_SUMMARY_MAX_CHARS)
            .collect();
    }
    Some(if succeeded {
        ResultRecord::success(
            result_id,
            goal.goal_id.clone(),
            execution.execution_id.clone(),
            text,
            now_ms,
        )
    } else {
        ResultRecord::failure(
            result_id,
            goal.goal_id.clone(),
            execution.execution_id.clone(),
            text,
            ResultErrorKind::Runtime,
            now_ms,
        )
    })
}

/// 目标收口事件：同一目标同一 revision 只落一条，重复收口由幂等键吸收。
pub(crate) fn goal_conclusion_event(
    goal: &axon_domain::GoalRecord,
    succeeded: bool,
) -> Option<LedgerEvent> {
    let stage = if succeeded { "completed" } else { "failed" };
    let event_key = format!("goal.{stage}:{}:{}", goal.goal_id.as_str(), goal.revision);
    Some(LedgerEvent {
        event_id: LedgerEventId::new(format!("event-{event_key}")).ok()?,
        sequence: 0,
        event_type: format!("goal.{stage}"),
        idempotency_key: event_key,
        cause_event_id: None,
        payload_json: serde_json::json!({
            "goal_id": goal.goal_id.as_str(),
            "revision": goal.revision,
            "stage": stage,
        })
        .to_string(),
        occurred_at_ms: goal.updated_at_ms,
    })
}
