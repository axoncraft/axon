//! 逐轮事实投影：索引页要的答案、工具名与读数在收口时落一行。
//!
//! 为什么需要它：索引页原先靠一次事件日志尾扫（最多 16384 帧）凑出每轮答案与工具名，
//! 成本随会话增长。这里在收口时写一行，翻页变成一次按会话的区间查询。
//!
//! 表是投影：写失败不阻断收口，读侧缺行时仍回落日志尾扫。

use std::collections::HashMap;

use rusqlite::params;

use super::SqliteRuntimeStore;
use super::helpers::{i64_value, storage};
use crate::ports::{RuntimeStore as _, RuntimeStoreError};

/// 单次 `IN (...)` 批量查询的交互标识分片上限，避免撞上 SQLite 变量数限制。
const ACTIVITY_QUERY_CHUNK_SIZE: usize = 500;

/// 一轮的活动事实。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnActivity {
    /// 车道会话标识。
    pub session_id: String,
    /// 该轮交互标识。
    pub interaction_id: String,
    /// 入站接收时刻，与索引页的排序键一致。
    pub received_at_ms: u64,
    /// 最终交付正文；没有收口正文时为空。
    pub answer_text: Option<String>,
    /// 本轮用过的工具名，按出现顺序去重。
    pub tool_names: Vec<String>,
    /// 本轮读数（`TurnMetrics` 的 JSON 原文）。
    pub metrics_json: Option<String>,
    /// 本轮是否已收口（终态事件落盘或冷读回填确认）；为真且投影追齐时读侧不再回扫日志。
    pub finalized: bool,
    /// 本轮在事件日志中的首条已知序号。
    pub first_seq: Option<u64>,
    /// 本轮在事件日志中的末条已知序号。
    pub last_seq: Option<u64>,
}

/// 写入或更新一轮的活动事实。
pub(super) fn upsert_activity(
    connection: &rusqlite::Connection,
    activity: &TurnActivity,
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    let first_seq = activity.first_seq.map(i64_value).transpose()?;
    let last_seq = activity.last_seq.map(i64_value).transpose()?;
    connection
        .execute(
            "INSERT INTO turn_activity (
                 session_id, interaction_id, received_at_ms, answer_text, tool_names_json,
                 metrics_json, updated_at_ms, finalized, first_seq, last_seq
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(session_id, interaction_id) DO UPDATE SET
                 received_at_ms = CASE
                     WHEN turn_activity.received_at_ms > 0 THEN turn_activity.received_at_ms
                     ELSE excluded.received_at_ms
                 END,
                 answer_text = COALESCE(excluded.answer_text, turn_activity.answer_text),
                 tool_names_json = COALESCE(excluded.tool_names_json, turn_activity.tool_names_json),
                 metrics_json = COALESCE(excluded.metrics_json, turn_activity.metrics_json),
                 updated_at_ms = excluded.updated_at_ms,
                 finalized = MAX(turn_activity.finalized, excluded.finalized),
                 first_seq = CASE
                     WHEN turn_activity.first_seq IS NULL THEN excluded.first_seq
                     WHEN excluded.first_seq IS NULL THEN turn_activity.first_seq
                     ELSE MIN(turn_activity.first_seq, excluded.first_seq)
                 END,
                 last_seq = CASE
                     WHEN turn_activity.last_seq IS NULL THEN excluded.last_seq
                     WHEN excluded.last_seq IS NULL THEN turn_activity.last_seq
                     ELSE MAX(turn_activity.last_seq, excluded.last_seq)
                 END",
            params![
                activity.session_id,
                activity.interaction_id,
                i64_value(activity.received_at_ms)?,
                activity.answer_text,
                if activity.tool_names.is_empty() {
                    None
                } else {
                    Some(
                        serde_json::to_string(&activity.tool_names)
                            .map_err(|error| storage_msg(&error.to_string()))?,
                    )
                },
                activity.metrics_json,
                i64_value(now_ms)?,
                i64::from(activity.finalized),
                first_seq,
                last_seq,
            ],
        )
        .map_err(storage)?;
    Ok(())
}

/// 一批交互的逐轮事实；不在表里的轮次不出现在结果中。
///
/// 走只读快照池 + 单条 `IN (...)` 批量查询，消除旧实现的 N 次循环点查与写池争用。
pub(super) fn activities_for(
    store: &SqliteRuntimeStore,
    session_id: &str,
    interaction_ids: &[&str],
) -> Result<HashMap<String, TurnActivity>, RuntimeStoreError> {
    let mut found = HashMap::new();
    if interaction_ids.is_empty() {
        return Ok(found);
    }
    store.initialize()?;
    store.with_snapshot_connection(|connection| {
        for chunk in interaction_ids.chunks(ACTIVITY_QUERY_CHUNK_SIZE) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT interaction_id, received_at_ms, answer_text, tool_names_json,
                        metrics_json, finalized, first_seq, last_seq
                   FROM turn_activity
                  WHERE session_id = ?1 AND interaction_id IN ({placeholders})"
            );
            let mut statement = connection.prepare(&sql)?;
            let mut bound: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() + 1);
            bound.push(&session_id);
            for interaction_id in chunk {
                bound.push(interaction_id);
            }
            let rows = statement.query_map(bound.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                ))
            })?;
            for row in rows {
                let (
                    interaction_id,
                    received_at_ms,
                    answer_text,
                    tool_names_json,
                    metrics_json,
                    finalized,
                    first_seq,
                    last_seq,
                ) = row?;
                found.insert(
                    interaction_id.clone(),
                    TurnActivity {
                        session_id: session_id.to_owned(),
                        interaction_id,
                        received_at_ms: u64::try_from(received_at_ms).unwrap_or(0),
                        answer_text,
                        tool_names: tool_names_json
                            .as_deref()
                            .and_then(|text| serde_json::from_str(text).ok())
                            .unwrap_or_default(),
                        metrics_json,
                        finalized: finalized != 0,
                        first_seq: first_seq.and_then(|value| u64::try_from(value).ok()),
                        last_seq: last_seq.and_then(|value| u64::try_from(value).ok()),
                    },
                );
            }
        }
        Ok(())
    })?;
    Ok(found)
}

fn storage_msg(message: &str) -> RuntimeStoreError {
    RuntimeStoreError::Storage(message.to_owned())
}

impl SqliteRuntimeStore {
    /// 写入或更新一轮的活动事实（索引页投影）。
    pub fn upsert_turn_activity(
        &self,
        activity: &TurnActivity,
        now_ms: u64,
    ) -> Result<(), RuntimeStoreError> {
        let connection = self.connection()?;
        upsert_activity(&connection, activity, now_ms)
    }

    /// 批量写入或更新多轮活动事实（单事务原子提交，供冷读回填与离线重排使用）。
    pub fn upsert_turn_activities_batch(
        &self,
        activities: &[TurnActivity],
        now_ms: u64,
    ) -> Result<(), RuntimeStoreError> {
        if activities.is_empty() {
            return Ok(());
        }
        let mut connection = self.connection()?;
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(storage)?;
        for activity in activities {
            upsert_activity(&transaction, activity, now_ms)?;
        }
        transaction.commit().map_err(storage)?;
        Ok(())
    }

    /// 一批交互的逐轮事实；缺行由调用方回落日志尾扫。
    ///
    /// 读路径投影优先，缺行再回源日志；口径见模块头。
    pub fn turn_activities_for(
        &self,
        session_id: &str,
        interaction_ids: &[&str],
    ) -> Result<HashMap<String, TurnActivity>, RuntimeStoreError> {
        activities_for(self, session_id, interaction_ids)
    }

    /// 单条已收口交互的已知完整事件序号边界 `(first_seq, last_seq)`；未记录或未收口时返回 `None`。
    pub fn turn_activity_seq_bounds(
        &self,
        session_id: &str,
        interaction_id: &str,
    ) -> Result<Option<(u64, u64)>, RuntimeStoreError> {
        use rusqlite::OptionalExtension as _;
        self.initialize()?;
        self.with_snapshot_connection(|connection| {
            let row = connection
                .query_row(
                    "SELECT first_seq, last_seq FROM turn_activity
                      WHERE session_id = ?1 AND interaction_id = ?2 AND finalized != 0",
                    params![session_id, interaction_id],
                    |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
                )
                .optional()?;
            Ok(row.and_then(|(first, last)| {
                let first = u64::try_from(first?).ok()?;
                let last = u64::try_from(last?).ok()?;
                (first <= last).then_some((first, last))
            }))
        })
    }

    /// 离线重排后批量回填既有 `turn_activity` 行的事件序号边界与 `finalized` 标记。
    ///
    /// 只更新已存在的 `turn_activity` 行，不凭空制造新行；单事务提交，返回实际更新行数。
    pub(super) fn backfill_turn_activity_bounds_batch(
        &self,
        session_id: &str,
        bounds: &[(String, u64, u64, bool)],
    ) -> Result<usize, RuntimeStoreError> {
        if bounds.is_empty() {
            return Ok(0);
        }
        self.initialize()?;
        let mut connection = self.connection()?;
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(storage)?;
        let mut updated = 0usize;
        {
            let mut stmt = transaction
                .prepare(
                    "UPDATE turn_activity
                        SET first_seq = CASE
                                WHEN first_seq IS NULL THEN ?3
                                WHEN ?3 < first_seq THEN ?3
                                ELSE first_seq
                            END,
                            last_seq = CASE
                                WHEN last_seq IS NULL THEN ?4
                                WHEN ?4 > last_seq THEN ?4
                                ELSE last_seq
                            END,
                            finalized = CASE WHEN ?5 != 0 THEN 1 ELSE finalized END
                      WHERE session_id = ?1 AND interaction_id = ?2",
                )
                .map_err(storage)?;
            for (interaction_id, first_seq, last_seq, finalized) in bounds {
                let first_i64 = i64_value(*first_seq)?;
                let last_i64 = i64_value(*last_seq)?;
                let changed = stmt
                    .execute(params![
                        session_id,
                        interaction_id,
                        first_i64,
                        last_i64,
                        i64::from(*finalized),
                    ])
                    .map_err(storage)?;
                updated = updated.saturating_add(changed);
            }
        }
        transaction.commit().map_err(storage)?;
        Ok(updated)
    }
}
