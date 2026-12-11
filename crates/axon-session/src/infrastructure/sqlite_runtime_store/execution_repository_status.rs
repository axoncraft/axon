//! 执行状态与落库词表之间的映射。
//!
//! 从 `execution_repository` 拆出：这两个函数是状态词表的唯一出处，其他投影
//! 只按 `super::execution_repository::status_code` 引用，独立成篇不影响路径。

use super::super::decode::decode_error;
use axon_domain::ExecutionStatus;

pub(crate) fn parse_status(value: &str) -> rusqlite::Result<ExecutionStatus> {
    match value {
        "queued" => Ok(ExecutionStatus::Queued),
        "running" => Ok(ExecutionStatus::Running),
        "waiting" => Ok(ExecutionStatus::Waiting),
        "uncertain" => Ok(ExecutionStatus::Uncertain),
        "completed" => Ok(ExecutionStatus::Completed),
        "failed" => Ok(ExecutionStatus::Failed),
        "cancelled" => Ok(ExecutionStatus::Cancelled),
        _ => Err(decode_error("executions.status", value)),
    }
}

/// 执行状态的落库取值：终态集合的 SQL 词表也由它生成，只此一处。
pub(crate) fn status_code(status: ExecutionStatus) -> &'static str {
    match status {
        ExecutionStatus::Queued => "queued",
        ExecutionStatus::Running => "running",
        ExecutionStatus::Waiting => "waiting",
        ExecutionStatus::Uncertain => "uncertain",
        ExecutionStatus::Completed => "completed",
        ExecutionStatus::Failed => "failed",
        ExecutionStatus::Cancelled => "cancelled",
    }
}
