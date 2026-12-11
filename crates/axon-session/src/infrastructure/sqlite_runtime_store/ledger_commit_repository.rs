//! Work Ledger Execution/Result/Goal/Event 原子提交 repository。

use super::SqliteRuntimeStore;
use crate::domain::interaction_status;
use crate::ports::{LedgerCommitError, LedgerCommitStore, RuntimeStore};
use axon_domain::{
    ExecutionRecord, ExecutionStatus, GoalRecord, LedgerEvent, ResultErrorKind, ResultRecord,
};
use rusqlite::{TransactionBehavior, params};

use super::helpers::i64_value;

impl LedgerCommitStore for SqliteRuntimeStore {
    fn commit_execution(
        &self,
        execution: &ExecutionRecord,
        owner: &str,
        lease_token: &str,
        result: &ResultRecord,
        goal: &GoalRecord,
        expected_goal_revision: u64,
        event: &LedgerEvent,
    ) -> Result<(), LedgerCommitError> {
        validate_commit_inputs(
            execution,
            owner,
            lease_token,
            result,
            goal,
            expected_goal_revision,
            event,
        )?;
        self.initialize().map_err(storage_error)?;
        let mut connection = self.connection().map_err(storage_error)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        commit_in_transaction(
            &transaction,
            execution,
            owner,
            lease_token,
            result,
            goal,
            expected_goal_revision,
            event,
        )?;
        archive_settled(&transaction, execution)?;
        transaction.commit().map_err(storage_error)
    }

    fn conclude_goal_execution(
        &self,
        execution: &ExecutionRecord,
        result: &ResultRecord,
        goal: &GoalRecord,
        expected_goal_revision: u64,
        event: &LedgerEvent,
    ) -> Result<(), LedgerCommitError> {
        validate_conclusion_inputs(execution, result, goal, expected_goal_revision, event)?;
        self.initialize().map_err(storage_error)?;
        let mut connection = self.connection().map_err(storage_error)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        conclude_in_transaction(
            &transaction,
            execution,
            result,
            goal,
            expected_goal_revision,
            event,
        )?;
        archive_settled(&transaction, execution)?;
        transaction.commit().map_err(storage_error)
    }
}

/// 账本提交把 Execution 收敛到终态后，把这一行搬进历史表。
///
/// 复用事务的调用方（Session 收口路径）必须在本函数之外、自己事务的末尾调用，
/// 否则后续还要按 id 读在途行的步骤会读到空集。
fn archive_settled(
    transaction: &rusqlite::Transaction<'_>,
    execution: &ExecutionRecord,
) -> Result<(), LedgerCommitError> {
    super::work_item_archive::archive_settled_work_item(
        transaction,
        "execution_id=?1",
        execution.execution_id.as_str(),
        i64_value(execution.updated_at_ms).map_err(storage_error)?,
    )
    .map(|_| ())
    .map_err(storage_error)
}

/// 复用调用方事务，保证账本、Session checkpoint 与下一阶段同时成功或回滚。
pub(super) fn commit_in_transaction(
    transaction: &rusqlite::Transaction<'_>,
    execution: &ExecutionRecord,
    owner: &str,
    lease_token: &str,
    result: &ResultRecord,
    goal: &GoalRecord,
    expected_goal_revision: u64,
    event: &LedgerEvent,
) -> Result<(), LedgerCommitError> {
    validate_commit_inputs(
        execution,
        owner,
        lease_token,
        result,
        goal,
        expected_goal_revision,
        event,
    )?;
    let execution_status = status_code(execution.status);
    let updated = transaction
        .execute(
            "UPDATE work_items SET status=?1,lease_json=NULL,retry_at_ms=NULL,checkpoint_json=?2,updated_at_ms=?3 WHERE execution_id=?4 AND goal_id=?5 AND status='running' AND cancellation_requested_at_ms IS NULL AND EXISTS (SELECT 1 FROM goals WHERE goal_id=?5 AND status <> 'cancelled') AND json_extract(lease_json,'$.owner')=?6 AND json_extract(lease_json,'$.token')=?7",
            params![
                execution_status,
                execution
                    .checkpoint
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(serialize_error)?,
                i64_value(execution.updated_at_ms).map_err(storage_error)?,
                execution.execution_id.as_str(),
                execution.goal_id.as_str(),
                owner,
                lease_token
            ],
        )
        .map_err(storage_error)?;
    if updated == 0 {
        let exists: bool = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM work_items WHERE execution_id=?1)",
                params![execution.execution_id.as_str()],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        return Err(if exists {
            LedgerCommitError::Conflict("Execution lease 已失效或状态不是 running".to_owned())
        } else {
            LedgerCommitError::NotFound(execution.execution_id.to_string())
        });
    }

    transaction
        .execute(
            "INSERT INTO goal_results(result_id,goal_id,execution_id,succeeded,summary,receipt_refs_json,artifact_refs_json,error_kind,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                result.result_id.as_str(),
                result.goal_id.as_str(),
                result.execution_id.as_str(),
                result.succeeded,
                result.summary,
                serde_json::to_string(&result.receipt_refs).map_err(serialize_error)?,
                serde_json::to_string(&result.artifact_refs).map_err(serialize_error)?,
                result.error_kind.map(error_kind_code),
                i64_value(result.created_at_ms).map_err(storage_error)?
            ],
        )
        .map_err(storage_error)?;

    let next_revision = expected_goal_revision
        .checked_add(1)
        .ok_or_else(|| LedgerCommitError::Conflict("Goal revision 溢出".to_owned()))?;
    let goal_updated = transaction
        .execute(
            "UPDATE goals SET scope_json=?1,title=?2,status=?3,revision=?4,plan_json=?5,acceptance_json=?6,updated_at_ms=?7,waiting_reason=?10,next_step=?11,progress_json=?12 WHERE goal_id=?8 AND revision=?9",
            params![
                serde_json::to_string(&goal.scope).map_err(serialize_error)?,
                goal.title,
                goal_status_code(goal.status),
                i64_value(goal.revision).map_err(storage_error)?,
                serde_json::to_string(&goal.plan).map_err(serialize_error)?,
                serde_json::to_string(&goal.acceptance).map_err(serialize_error)?,
                i64_value(goal.updated_at_ms).map_err(storage_error)?,
                goal.goal_id.as_str(),
                i64_value(expected_goal_revision).map_err(storage_error)?,
                goal.waiting_reason,
                goal.next_step,
                goal.progress.as_ref().map(serde_json::to_string).transpose().map_err(serialize_error)?
            ],
        )
        .map_err(storage_error)?;
    if goal_updated == 0 {
        return Err(LedgerCommitError::Conflict(format!(
            "Goal revision 不匹配，期望 {}，实际提交 {}",
            expected_goal_revision, next_revision
        )));
    }

    let expected_sequence: i64 = transaction
        .query_row(
            "SELECT COALESCE(MAX(sequence),0)+1 FROM ledger_events",
            [],
            |row| row.get(0),
        )
        .map_err(storage_error)?;
    let sequence_val = i64_value(event.sequence).map_err(storage_error)?;
    if sequence_val != 0 && sequence_val != expected_sequence {
        return Err(LedgerCommitError::Conflict(format!(
            "Event sequence 不连续，期望 {}，收到 {}",
            expected_sequence, event.sequence
        )));
    }
    transaction
        .execute(
            "INSERT INTO ledger_events(event_id,sequence,event_type,idempotency_key,cause_event_id,payload_json,occurred_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                event.event_id.as_str(),
                expected_sequence,
                event.event_type,
                event.idempotency_key,
                event.cause_event_id.as_ref().map(ToString::to_string),
                event.payload_json,
                i64_value(event.occurred_at_ms).map_err(storage_error)?
            ],
        )
        .map_err(storage_error)?;

    Ok(())
}

fn validate_commit_inputs(
    execution: &ExecutionRecord,
    owner: &str,
    lease_token: &str,
    result: &ResultRecord,
    goal: &GoalRecord,
    expected_goal_revision: u64,
    event: &LedgerEvent,
) -> Result<(), LedgerCommitError> {
    if !execution.status.is_conclusive() {
        return Err(LedgerCommitError::Conflict(
            "只能提交已形成结论的 Execution".to_owned(),
        ));
    }
    if owner.trim().is_empty() || lease_token.trim().is_empty() {
        return Err(LedgerCommitError::Conflict(
            "Execution lease 参数不能为空".to_owned(),
        ));
    }
    if result.goal_id != execution.goal_id || result.execution_id != execution.execution_id {
        return Err(LedgerCommitError::Conflict(
            "Result 未绑定当前 Goal/Execution".to_owned(),
        ));
    }
    if goal.goal_id != execution.goal_id {
        return Err(LedgerCommitError::Conflict(
            "Goal 未绑定当前 Execution".to_owned(),
        ));
    }
    let expected_revision = expected_goal_revision
        .checked_add(1)
        .ok_or_else(|| LedgerCommitError::Conflict("Goal revision 溢出".to_owned()))?;
    if goal.revision != expected_revision {
        return Err(LedgerCommitError::Conflict(format!(
            "Goal revision 必须为 {}，收到 {}",
            expected_revision, goal.revision
        )));
    }
    if event.event_type.trim().is_empty() || event.idempotency_key.trim().is_empty() {
        return Err(LedgerCommitError::Conflict(
            "Event envelope 无效".to_owned(),
        ));
    }
    Ok(())
}

fn status_code(status: ExecutionStatus) -> &'static str {
    match status {
        ExecutionStatus::Completed => "completed",
        ExecutionStatus::Failed => "failed",
        ExecutionStatus::Uncertain => "uncertain",
        ExecutionStatus::Cancelled => "cancelled",
        _ => unreachable!("validated conclusive status"),
    }
}

fn goal_status_code(status: axon_domain::GoalStatus) -> &'static str {
    match status {
        axon_domain::GoalStatus::Proposed => "proposed",
        axon_domain::GoalStatus::Active => "active",
        axon_domain::GoalStatus::Waiting => "waiting",
        axon_domain::GoalStatus::Paused => "paused",
        axon_domain::GoalStatus::Completed => "completed",
        axon_domain::GoalStatus::Failed => "failed",
        axon_domain::GoalStatus::Cancelled => "cancelled",
    }
}

fn error_kind_code(kind: ResultErrorKind) -> &'static str {
    match kind {
        ResultErrorKind::Provider => "provider",
        ResultErrorKind::Permission => "permission",
        ResultErrorKind::Uncertain => "uncertain",
        ResultErrorKind::Runtime => "runtime",
    }
}

fn storage_error(error: impl std::fmt::Display) -> LedgerCommitError {
    LedgerCommitError::Storage(error.to_string())
}

fn serialize_error(error: serde_json::Error) -> LedgerCommitError {
    LedgerCommitError::Storage(error.to_string())
}

/// 目标轮收口的事务体：执行终态、结果、目标 revision 与流水账一次提交。
fn conclude_in_transaction(
    transaction: &rusqlite::Transaction<'_>,
    execution: &ExecutionRecord,
    result: &ResultRecord,
    goal: &GoalRecord,
    expected_goal_revision: u64,
    event: &LedgerEvent,
) -> Result<(), LedgerCommitError> {
    validate_conclusion_inputs(execution, result, goal, expected_goal_revision, event)?;
    let terminal_kind = interaction_status::derived_from_conclusive(execution.status)
        .ok_or_else(|| LedgerCommitError::Conflict("只能收口已形成结论的执行状态".to_owned()))?;
    // 执行终态走存储层唯一出口：状态、终态类别与归档口径跟其它结算路径保持一致。
    let settled = super::work_item_settlement::settle_work_item(
        transaction,
        super::work_item_settlement::WorkItemLocator::InFlightExecution(
            execution.execution_id.as_str(),
        ),
        &super::work_item_settlement::Settlement::concluded(
            execution.status,
            interaction_status::token(terminal_kind),
        ),
        i64_value(execution.updated_at_ms).map_err(storage_error)?,
    )
    .map_err(|error| LedgerCommitError::Storage(error.to_string()))?;
    if !settled {
        // 行已不在途（例如重试上限先把它置成 failed）：只补终态类别，别留下
        // 「状态是终态、terminal_kind 为空」这种派生不出结论的行。
        transaction
            .execute(
                "UPDATE work_items SET terminal_kind=COALESCE(terminal_kind, ?1) \
                 WHERE execution_id=?2 AND terminal_kind IS NULL",
                params![
                    interaction_status::token(terminal_kind),
                    execution.execution_id.as_str()
                ],
            )
            .map_err(storage_error)?;
    }

    // 结果按 execution_id 幂等：重复收口只补洞，不改写已经落定的结论。
    transaction
        .execute(
            "INSERT INTO goal_results(result_id,goal_id,execution_id,succeeded,summary,\
             receipt_refs_json,artifact_refs_json,error_kind,created_at_ms) \
             SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9 \
             WHERE NOT EXISTS(SELECT 1 FROM goal_results WHERE execution_id=?3)",
            params![
                result.result_id.as_str(),
                result.goal_id.as_str(),
                result.execution_id.as_str(),
                result.succeeded,
                result.summary,
                serde_json::to_string(&result.receipt_refs).map_err(serialize_error)?,
                serde_json::to_string(&result.artifact_refs).map_err(serialize_error)?,
                result.error_kind.map(error_kind_code),
                i64_value(result.created_at_ms).map_err(storage_error)?
            ],
        )
        .map_err(storage_error)?;

    let goal_updated = transaction
        .execute(
            "UPDATE goals SET status=?1,revision=?2,updated_at_ms=?3,\
             waiting_reason=NULL,next_step=NULL \
             WHERE goal_id=?4 AND revision=?5 AND status<>'cancelled'",
            params![
                goal_status_code(goal.status),
                i64_value(goal.revision).map_err(storage_error)?,
                i64_value(goal.updated_at_ms).map_err(storage_error)?,
                goal.goal_id.as_str(),
                i64_value(expected_goal_revision).map_err(storage_error)?
            ],
        )
        .map_err(storage_error)?;
    if goal_updated == 0 {
        return Err(LedgerCommitError::Conflict(
            "Goal revision 已变化或目标已取消".to_owned(),
        ));
    }

    let expected_sequence: i64 = transaction
        .query_row(
            "SELECT COALESCE(MAX(sequence),0)+1 FROM ledger_events",
            [],
            |row| row.get(0),
        )
        .map_err(storage_error)?;
    let sequence_val = i64_value(event.sequence).map_err(storage_error)?;
    if sequence_val != 0 && sequence_val != expected_sequence {
        return Err(LedgerCommitError::Conflict(format!(
            "Event sequence 不连续，期望 {}，收到 {}",
            expected_sequence, event.sequence
        )));
    }
    transaction
        .execute(
            "INSERT INTO ledger_events(event_id,sequence,event_type,idempotency_key,\
             cause_event_id,payload_json,occurred_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                event.event_id.as_str(),
                expected_sequence,
                event.event_type,
                event.idempotency_key,
                event.cause_event_id.as_ref().map(ToString::to_string),
                event.payload_json,
                i64_value(event.occurred_at_ms).map_err(storage_error)?
            ],
        )
        .map_err(storage_error)?;
    Ok(())
}

/// 收口入参校验：与 `validate_commit_inputs` 同口径，但不要求持有 lease。
fn validate_conclusion_inputs(
    execution: &ExecutionRecord,
    result: &ResultRecord,
    goal: &GoalRecord,
    expected_goal_revision: u64,
    event: &LedgerEvent,
) -> Result<(), LedgerCommitError> {
    if !execution.status.is_conclusive() {
        return Err(LedgerCommitError::Conflict(
            "只能收口已形成结论的 Execution".to_owned(),
        ));
    }
    if result.goal_id != execution.goal_id || result.execution_id != execution.execution_id {
        return Err(LedgerCommitError::Conflict(
            "Result 未绑定当前 Goal/Execution".to_owned(),
        ));
    }
    if goal.goal_id != execution.goal_id {
        return Err(LedgerCommitError::Conflict(
            "Goal 未绑定当前 Execution".to_owned(),
        ));
    }
    let expected_revision = expected_goal_revision
        .checked_add(1)
        .ok_or_else(|| LedgerCommitError::Conflict("Goal revision 溢出".to_owned()))?;
    if goal.revision != expected_revision {
        return Err(LedgerCommitError::Conflict(format!(
            "Goal revision 必须为 {}，收到 {}",
            expected_revision, goal.revision
        )));
    }
    if event.event_type.trim().is_empty() || event.idempotency_key.trim().is_empty() {
        return Err(LedgerCommitError::Conflict(
            "Event envelope 无效".to_owned(),
        ));
    }
    Ok(())
}
