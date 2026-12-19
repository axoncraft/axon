//! `work_items_all` 的批量读取（目标看板列表投影用）。

use super::{
    SqliteRuntimeStore,
    execution_repository::{EXECUTION_COLUMNS, read_execution, runtime_error, storage_error},
};
use crate::ports::ExecutionStoreError;
use axon_domain::{ExecutionRecord, GoalId};

pub(super) fn latest_executions_for_goals(
    store: &SqliteRuntimeStore,
    goal_ids: &[GoalId],
) -> Result<std::collections::HashMap<GoalId, ExecutionRecord>, ExecutionStoreError> {
    const CHUNK: usize = 256;
    let mut latest = std::collections::HashMap::new();
    if goal_ids.is_empty() {
        return Ok(latest);
    }
    let connection = store.connection().map_err(runtime_error)?;
    for chunk in goal_ids.chunks(CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT {EXECUTION_COLUMNS} FROM (
                SELECT {EXECUTION_COLUMNS},
                       ROW_NUMBER() OVER (
                           PARTITION BY goal_id
                           ORDER BY created_at_ms DESC, execution_id DESC
                       ) AS rn
                FROM work_items_all WHERE goal_id IN ({placeholders})
             ) WHERE rn = 1"
        );
        let mut statement = connection.prepare(&sql).map_err(storage_error)?;
        let rows = statement
            .query_map(
                rusqlite::params_from_iter(chunk.iter().map(GoalId::as_str)),
                read_execution,
            )
            .map_err(storage_error)?;
        for record in rows {
            let record = record.map_err(storage_error)?;
            latest.insert(record.goal_id.clone(), record);
        }
    }
    Ok(latest)
}
