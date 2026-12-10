//! 会话级事实投影的读取：计划快照、作业清单与投影水位。
//!
//! 所有读路径统一走只读快照池（32 MiB 页缓存），不与写连接池争锁；
//! `session_facts_snapshot` 在单次连接检出内一并读齐事件水位、投影水位、计划快照与作业清单。

use axon_domain::DaemonSessionId;
use rusqlite::{Connection, OptionalExtension as _, params};

use super::super::SqliteRuntimeStore;
use super::context_snapshot_repository::projection_covers_session;
use super::session_facts_projection::{
    MAX_JOB_FACTS, SessionJobFact, SessionPlanFact, SessionPlanStepFact,
};
use crate::ports::{RuntimeStore as _, RuntimeStoreError};

/// 单次连接检出返回的会话级事实快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionFactsSnapshot {
    /// 投影水位是否已追平事件水位（`last_projected_seq >= last_event_sequence`）。
    pub current: bool,
    /// `projection_state.last_projected_seq`；没有水位行时为 `None`。
    pub watermark: Option<u64>,
    /// `sessions.last_event_sequence`。
    pub last_event_sequence: u64,
    /// 会话当前计划快照。
    pub plan: Option<SessionPlanFact>,
    /// 会话后台作业清单。
    pub jobs: Vec<SessionJobFact>,
}

/// 读会话当前那一份计划；投影里没有时返回 `None`。
pub(super) fn plan_of(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
) -> Result<Option<SessionPlanFact>, RuntimeStoreError> {
    store.initialize()?;
    store.with_snapshot_connection(|connection| {
        plan_in(connection, session_id)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
    })
}

/// 读会话的作业清单，最近启动的在前。
pub(super) fn jobs_of(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
) -> Result<Vec<SessionJobFact>, RuntimeStoreError> {
    store.initialize()?;
    store.with_snapshot_connection(|connection| {
        jobs_in(connection, session_id)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
    })
}

/// 会话级事实投影是否已覆盖该会话的全部事件。
///
/// 判据与其余投影同源：水位落后就说明最近一批事件还没投影进来，读侧这时必须回源，
/// 否则会把「刚更新过的计划」读成旧的那一份。
pub(super) fn is_current(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
) -> Result<bool, RuntimeStoreError> {
    projection_covers_session(store, session_id)
}

/// 会话级事实投影已投影到的序号；没有水位行时为空。
pub(super) fn watermark_of(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
) -> Result<Option<u64>, RuntimeStoreError> {
    store.initialize()?;
    store.with_snapshot_connection(|connection| {
        let value = connection
            .query_row(
                "SELECT last_projected_seq FROM projection_state WHERE session_id = ?1",
                params![session_id.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        Ok(value.and_then(|raw| u64::try_from(raw).ok()))
    })
}

/// 单次只读连接检出：同时读取会话事件水位、投影水位、计划快照与作业清单。
///
/// 会话行不存在时返回 `Ok(None)`。
pub(super) fn snapshot_of(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
) -> Result<Option<SessionFactsSnapshot>, RuntimeStoreError> {
    store.initialize()?;
    store.with_snapshot_connection(|connection| {
        let meta = connection
            .query_row(
                "SELECT s.last_event_sequence, p.last_projected_seq
                   FROM sessions AS s
                   LEFT JOIN projection_state AS p ON p.session_id = s.session_id
                  WHERE s.session_id = ?1",
                params![session_id.as_str()],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
            )
            .optional()?;
        let Some((raw_event_seq, raw_projected_seq)) = meta else {
            return Ok(None);
        };
        let last_event_sequence = u64::try_from(raw_event_seq).unwrap_or(0);
        let watermark = raw_projected_seq.and_then(|raw| u64::try_from(raw).ok());
        // 与 `ProjectionLag::is_behind()` 保持完全同一口径：
        // `last_event_sequence > watermark.unwrap_or(0)` 为落后，其余为追齐。
        let current = last_event_sequence <= watermark.unwrap_or(0);
        let plan = plan_in(connection, session_id)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        let jobs = jobs_in(connection, session_id)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        Ok(Some(SessionFactsSnapshot {
            current,
            watermark,
            last_event_sequence,
            plan,
            jobs,
        }))
    })
}

/// 计划快照的主键读。
fn plan_in(
    connection: &Connection,
    session_id: &DaemonSessionId,
) -> Result<Option<SessionPlanFact>, RuntimeStoreError> {
    let row = connection
        .query_row(
            "SELECT title, steps_json FROM session_plan WHERE session_id = ?1",
            params![session_id.as_str()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
    let Some((title, steps_json)) = row else {
        return Ok(None);
    };
    // 步骤是投影自己写的 JSON，解析失败说明这一行坏了：按「没有计划」处理，
    // 由读侧回源兜底，而不是整页读取失败。
    let Ok(steps) = serde_json::from_str::<Vec<SessionPlanStepFact>>(&steps_json) else {
        return Ok(None);
    };
    Ok(Some(SessionPlanFact { title, steps }))
}

/// 作业清单的按会话区间读。
fn jobs_in(
    connection: &Connection,
    session_id: &DaemonSessionId,
) -> Result<Vec<SessionJobFact>, RuntimeStoreError> {
    let mut statement = connection
        .prepare(
            "SELECT job_id, kind, started_at_ms, status, elapsed_ms, exit_code
               FROM session_job WHERE session_id = ?1
              ORDER BY MAX(start_seq, completion_seq) DESC
              LIMIT ?2",
        )
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
    let rows = statement
        .query_map(
            params![
                session_id.as_str(),
                i64::try_from(MAX_JOB_FACTS).unwrap_or(i64::MAX)
            ],
            |row| {
                Ok(SessionJobFact {
                    job_id: row.get(0)?,
                    kind: row.get(1)?,
                    started_at_ms: optional_ms(row.get(2)?),
                    status: row.get(3)?,
                    elapsed_ms: optional_ms(row.get(4)?),
                    exit_code: row.get::<_, Option<i64>>(5)?.map(|value| value as i32),
                })
            },
        )
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))
}

/// 可空毫秒值：负值一律当缺省。
fn optional_ms(value: Option<i64>) -> Option<u64> {
    value.and_then(|raw| u64::try_from(raw).ok())
}

impl SqliteRuntimeStore {
    /// 单次只读连接读取会话级事实全量快照（水位、计划与作业）。
    pub fn session_facts_snapshot(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<Option<SessionFactsSnapshot>, RuntimeStoreError> {
        snapshot_of(self, session_id)
    }

    /// 会话当前那一份计划快照；投影里没有时为空，由调用方回落日志尾扫。
    pub fn session_plan_of(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<Option<SessionPlanFact>, RuntimeStoreError> {
        plan_of(self, session_id)
    }

    /// 会话的后台作业清单（最近启动的在前）；投影里没有时为空。
    pub fn session_jobs_of(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<Vec<SessionJobFact>, RuntimeStoreError> {
        jobs_of(self, session_id)
    }

    /// 会话级事实投影是否已覆盖该会话的全部事件。
    pub fn session_facts_are_current(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<bool, RuntimeStoreError> {
        is_current(self, session_id)
    }

    /// 会话级事实投影已投影到的序号；没有水位行时为空。
    ///
    /// 读路径用它给回源加下界：投影落后时只补水位之后的那一段，扫描量正比于「落后多少」，
    /// 而不是每次都重扫一个固定窗口。
    pub fn session_facts_watermark(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<Option<u64>, RuntimeStoreError> {
        watermark_of(self, session_id)
    }
}

#[cfg(test)]
#[path = "../sqlite_runtime_store_session_facts_tests.rs"]
mod tests;
