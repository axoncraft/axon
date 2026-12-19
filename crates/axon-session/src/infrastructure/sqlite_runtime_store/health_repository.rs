//! Runtime 事实源的健康聚合查询。
//!
//! 全部查询都走既有索引做有界聚合，不读取明细记录，可在值守时安全高频调用。
//!
//! 写中读场景下，读连接持有时长直接决定写门排队：因此把原先 9 条独立 SQL 合并成
//! 4 条（入站汇总、终态分组、目标与执行分组、积压），语义完全一致而少 5 次语句往返。

use super::SqliteRuntimeStore;
use super::helpers::{storage, u64_value};
use crate::ports::{HealthStore, RuntimeHealthCounters, RuntimeStore, RuntimeStoreError};
use axon_domain::{HealthBacklog, HealthStatusCounts};
use rusqlite::Connection;

/// 积压：排队与等待中的行，走 `work_items_claim` 索引。
const EXECUTION_BACKLOG_SQL: &str =
    "SELECT COUNT(*),MIN(created_at_ms) FROM work_items WHERE status IN ('queued','waiting')";

impl HealthStore for SqliteRuntimeStore {
    fn read_runtime_health(&self, now_ms: u64) -> Result<RuntimeHealthCounters, RuntimeStoreError> {
        self.initialize()?;
        let connection = self.snapshot_connection()?;
        let (total, linked, processing) = interaction_summary(&connection)?;
        let mut interaction_statuses = Vec::new();
        if processing > 0 {
            interaction_statuses.push(("processing".to_owned(), processing));
        }
        interaction_statuses.extend(status_pairs(&connection, INTERACTION_TERMINAL_STATUS_SQL)?);
        let received = total.saturating_sub(linked);
        if received > 0 {
            interaction_statuses.push(("received".to_owned(), received));
        }
        let grouped = status_pairs(&connection, GOAL_AND_EXECUTION_STATUS_SQL)?;
        let goals = HealthStatusCounts::from_statuses(
            grouped
                .iter()
                .filter(|(status, _)| status.starts_with(GOAL_TAG))
                .map(|(status, count)| (status[GOAL_TAG.len()..].to_owned(), *count)),
        );
        let executions = HealthStatusCounts::from_statuses(
            grouped
                .iter()
                .filter(|(status, _)| !status.starts_with(GOAL_TAG))
                .map(|(status, count)| (status[WORK_TAG.len()..].to_owned(), *count)),
        );
        Ok(RuntimeHealthCounters {
            interactions: HealthStatusCounts::from_statuses(interaction_statuses),
            goals,
            executions,
            execution_backlog: execution_backlog(&connection, now_ms)?,
        })
    }
}

const GOAL_TAG: &str = "g:";
const WORK_TAG: &str = "w:";
/// 三项入站汇总一次圆点查询取回，避免持读连接反复进入 SQLite。
const INTERACTION_SUMMARY_SQL: &str = "SELECT (SELECT COUNT(*) FROM inbox), \
            (SELECT COUNT(*) FROM work_items WHERE inbox_id IS NOT NULL) \
          + (SELECT COUNT(*) FROM work_item_history WHERE inbox_id IS NOT NULL), \
            (SELECT COUNT(*) FROM work_items WHERE inbox_id IS NOT NULL AND status='running')";
/// 在途与历史终态分组合并成一次扫描。
const INTERACTION_TERMINAL_STATUS_SQL: &str = "SELECT COALESCE(terminal_kind,status),COUNT(*) FROM work_items \
      WHERE inbox_id IS NOT NULL AND status IN ('completed','failed','cancelled') GROUP BY 1 \
      UNION ALL \
      SELECT terminal_kind,COUNT(*) FROM work_item_history GROUP BY 1";
/// 目标与执行（在途 + 历史）分组合并，用 tag 前缀区分来源，避免合成状态串撞名。
const GOAL_AND_EXECUTION_STATUS_SQL: &str = "SELECT 'g:'||status,COUNT(*) FROM goals GROUP BY 1 \
      UNION ALL SELECT 'w:'||status,COUNT(*) FROM work_items GROUP BY 1 \
      UNION ALL SELECT 'h:'||status,COUNT(*) FROM work_item_history GROUP BY 1";

fn interaction_summary(connection: &Connection) -> Result<(u64, u64, u64), RuntimeStoreError> {
    let (total, linked, processing): (i64, i64, i64) = connection
        .query_row(INTERACTION_SUMMARY_SQL, [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .map_err(storage)?;
    Ok((
        u64_value(total).map_err(storage)?,
        u64_value(linked).map_err(storage)?,
        u64_value(processing).map_err(storage)?,
    ))
}

fn status_pairs(
    connection: &Connection,
    sql: &str,
) -> Result<Vec<(String, u64)>, RuntimeStoreError> {
    let mut statement = connection.prepare(sql).map_err(storage)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(storage)?;
    let mut statuses = Vec::new();
    for row in rows {
        let (status, count) = row.map_err(storage)?;
        statuses.push((status, u64_value(count).map_err(storage)?));
    }
    Ok(statuses)
}

fn execution_backlog(
    connection: &Connection,
    now_ms: u64,
) -> Result<HealthBacklog, RuntimeStoreError> {
    let (pending, oldest_created_at_ms): (i64, Option<i64>) = connection
        .query_row(EXECUTION_BACKLOG_SQL, [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .map_err(storage)?;
    let pending = u64_value(pending).map_err(storage)?;
    if pending == 0 {
        return Ok(HealthBacklog {
            pending: 0,
            oldest_age_ms: None,
        });
    }
    let oldest_age_ms = oldest_created_at_ms
        .map(u64_value)
        .transpose()
        .map_err(storage)?
        .map(|created_at_ms| now_ms.saturating_sub(created_at_ms));
    Ok(HealthBacklog {
        pending,
        oldest_age_ms,
    })
}
