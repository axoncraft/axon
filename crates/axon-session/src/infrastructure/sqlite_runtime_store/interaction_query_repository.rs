//! `inbox` 的读取侧：入站事实与工作项状态的派生查询。
//!
//! 写入与状态机在 `interaction_repository`；这里只负责把两者 JOIN 起来读。

use super::SqliteRuntimeStore;
use super::execution_repository::status_code;
use super::interaction_repository_row::{parse_status, read_record, runtime_error, storage_error};
use crate::domain::interaction_status;
use crate::ports::{
    InteractionCursor, InteractionQueryStore, InteractionStoreError, InteractionTurnHead,
    RuntimeStore,
};
use axon_domain::{InteractionId, InteractionRecord, InteractionStatus};
use rusqlite::{OptionalExtension, params};

/// 派生的交互状态表达式：读取侧只有这一处口径。
///
/// 终态列优先：派发轮没有 work_item，终态直接写在入站行上；正常入站轮按「在跑优先、
/// 其次历史归档、再次工作项终态、最后已收到」派生。
///
/// 末尾的存量兜底分支不能省：旧的收口路径只改 `work_items.status` 而不写
/// `terminal_kind`，`uncertain` 这类结论状态会一路落到 `ELSE 'received'`，于是库里
/// 已经有结论、派生列却还停在「已收到」，订阅方永远等不到收口帧。结论状态词表与派生
/// 目标都取自 [`interaction_status`]，本函数不写一个状态字面量。
pub(super) fn inbox_state_expr() -> String {
    format!(
        "CASE WHEN i.terminal_kind IS NOT NULL THEN i.terminal_kind \
         WHEN w.status='{running}' THEN '{processing}' \
         WHEN h.terminal_kind IS NOT NULL THEN h.terminal_kind \
         WHEN w.terminal_kind IS NOT NULL THEN w.terminal_kind {conclusive} \
         ELSE '{received}' END",
        running = WORK_RUNNING,
        processing = interaction_status::token(InteractionStatus::Processing),
        received = interaction_status::token(InteractionStatus::Received),
        conclusive = conclusive_branch(),
    )
}

/// 结论状态的存量兜底分支：按执行侧的结论词汇归一到 Interaction 口径。
fn conclusive_branch() -> String {
    let conclusive = &interaction_status::CONCLUSIVE_EXECUTION_STATUSES;
    let statuses = conclusive
        .iter()
        .map(|status| format!("'{}'", status_code(*status)))
        .collect::<Vec<_>>()
        .join(",");
    let derived = conclusive
        .iter()
        .filter_map(|status| {
            interaction_status::derived_from_conclusive(*status).map(|derived| {
                format!(
                    " WHEN '{}' THEN '{}'",
                    status_code(*status),
                    interaction_status::token(derived)
                )
            })
        })
        .collect::<String>();
    format!("WHEN w.status IN ({statuses}) THEN CASE w.status{derived} END")
}

/// 完整记录列：状态列复用同一份表达式，避免两处口径漂移。
///
/// 通知字段排在既有列之后：`read_record` 按固定下标读取，新增列只能追加在末尾。
pub(super) fn inbox_columns() -> String {
    format!(
        "i.interaction_id,i.source_channel,i.source_message_id,i.scope_json,\
i.audience_json,i.reply_route_json,i.content,{},\
i.received_at_ms,i.attachments_json,i.model,i.reasoning_effort,i.client,i.session_id,\
i.kind,i.title,i.notify_status,i.icon,i.wake,i.correlation_key,i.expires_at_ms,i.payload_json,i.client_location_json",
        inbox_state_expr()
    )
}
pub(super) const INBOX_STATE_JOIN: &str = "FROM inbox AS i \
     LEFT JOIN work_items AS w ON w.inbox_id = i.interaction_id \
     LEFT JOIN work_item_history AS h ON h.inbox_id = i.interaction_id \
         AND h.terminal_kind IS NOT NULL \
         AND h.rowid = (SELECT MIN(h2.rowid) FROM work_item_history AS h2 \
                        WHERE h2.inbox_id = i.interaction_id AND h2.terminal_kind IS NOT NULL)";
/// 工作项的在途状态。
pub(super) const WORK_RUNNING: &str = "running";
pub(super) const SYSTEM_SOURCE_CHANNEL: &str = axon_domain::SYSTEM_SOURCE_CHANNEL;
/// 执行侧派发记录的渠道：不属于用户真实渠道使用记录，最近渠道扫描必须与系统渠道一并排除。
pub(super) const AGENT_DISPATCH_SOURCE_CHANNEL: &str = axon_domain::AGENT_DISPATCH_SOURCE_CHANNEL;

pub(super) fn select_inbox(where_clause: &str) -> String {
    format!(
        "SELECT {} {INBOX_STATE_JOIN} {where_clause}",
        inbox_columns()
    )
}

impl InteractionQueryStore for SqliteRuntimeStore {
    fn interaction_turn_heads(
        &self,
        session_id: &str,
        limit: u32,
    ) -> Result<Vec<InteractionTurnHead>, InteractionStoreError> {
        self.initialize().map_err(runtime_error)?;
        let sql = format!(
            "SELECT i.interaction_id,{},i.received_at_ms {INBOX_STATE_JOIN} \
             WHERE i.session_id=?1 AND i.kind='user_input' \
             ORDER BY i.received_at_ms DESC, i.interaction_id DESC LIMIT ?2",
            inbox_state_expr()
        );
        self.with_snapshot_connection(|connection| {
            let mut statement = connection.prepare(&sql)?;
            let rows = statement.query_map(params![session_id, i64::from(limit)], |row| {
                let interaction_id: String = row.get(0)?;
                let raw_status: String = row.get(1)?;
                let received_at_ms: i64 = row.get(2)?;
                Ok(InteractionTurnHead {
                    interaction_id,
                    status: parse_status(&raw_status)?,
                    received_at_ms: u64::try_from(received_at_ms).unwrap_or(0),
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(runtime_error)
    }
    fn sessions_with_transcripts(
        &self,
        session_ids: &[axon_domain::DaemonSessionId],
    ) -> Result<std::collections::HashSet<String>, InteractionStoreError> {
        if session_ids.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        self.initialize().map_err(runtime_error)?;
        let placeholders = vec!["?"; session_ids.len()].join(",");
        self.with_snapshot_connection(|connection| {
            let mut statement = connection.prepare(&format!(
                "SELECT s.session_id FROM sessions AS s \
                 WHERE s.session_id IN ({placeholders}) \
                   AND (s.last_event_sequence > 0 \
                        OR EXISTS (SELECT 1 FROM inbox AS i WHERE i.session_id = s.session_id))"
            ))?;
            let rows = statement.query_map(
                rusqlite::params_from_iter(session_ids.iter().map(|id| id.as_str())),
                |row| row.get::<_, String>(0),
            )?;
            rows.collect::<rusqlite::Result<std::collections::HashSet<_>>>()
        })
        .map_err(runtime_error)
    }

    fn get_interaction(
        &self,
        interaction_id: &InteractionId,
    ) -> Result<Option<InteractionRecord>, InteractionStoreError> {
        self.initialize().map_err(runtime_error)?;
        self.with_snapshot_connection(|connection| {
            connection
                .query_row(
                    &select_inbox("WHERE i.interaction_id=?1"),
                    params![interaction_id.as_str()],
                    read_record,
                )
                .optional()
        })
        .map_err(runtime_error)
    }

    fn latest_external_interaction(
        &self,
        workspace_id: &str,
    ) -> Result<Option<InteractionRecord>, InteractionStoreError> {
        self.initialize().map_err(runtime_error)?;
        let scope_json = workspace_scope_json(workspace_id)?;
        self.connection()
            .map_err(runtime_error)?
            .query_row(
                &select_inbox(
                    "WHERE i.scope_json=?1 AND i.source_channel<>?2 AND i.source_channel<>?4 \
                       AND i.source_message_id NOT LIKE ?3 AND i.kind='user_input' \
                     ORDER BY i.received_at_ms DESC, i.interaction_id DESC LIMIT 1",
                ),
                params![
                    scope_json,
                    SYSTEM_SOURCE_CHANNEL,
                    format!("{}%", axon_domain::COMPLETION_STEER_SOURCE_PREFIX),
                    AGENT_DISPATCH_SOURCE_CHANNEL
                ],
                read_record,
            )
            .optional()
            .map_err(storage_error)
    }

    fn latest_processing_external_interaction(
        &self,
        workspace_id: &str,
    ) -> Result<Option<InteractionRecord>, InteractionStoreError> {
        self.initialize().map_err(runtime_error)?;
        let scope_json = workspace_scope_json(workspace_id)?;
        self.connection()
            .map_err(runtime_error)?
            .query_row(
                &select_inbox(
                    "WHERE i.scope_json=?1 AND i.source_channel<>?2 AND i.source_channel<>?5 \
                       AND i.source_message_id NOT LIKE ?3 \
                       AND i.kind='user_input' \
                       AND w.status=?4 \
                     ORDER BY i.received_at_ms DESC, i.interaction_id DESC LIMIT 1",
                ),
                params![
                    scope_json,
                    SYSTEM_SOURCE_CHANNEL,
                    format!("{}%", axon_domain::COMPLETION_STEER_SOURCE_PREFIX),
                    WORK_RUNNING,
                    AGENT_DISPATCH_SOURCE_CHANNEL,
                ],
                read_record,
            )
            .optional()
            .map_err(storage_error)
    }

    fn latest_processing_interaction_for_route(
        &self,
        workspace_id: &str,
        channel: &str,
        destination: &str,
    ) -> Result<Option<InteractionRecord>, InteractionStoreError> {
        self.initialize().map_err(runtime_error)?;
        let scope_json = workspace_scope_json(workspace_id)?;
        let route = axon_domain::ReplyRoute::new(channel, destination)
            .map_err(|error| InteractionStoreError::InvalidState(error.to_string()))?;
        let route_json = serde_json::to_string(&route)
            .map_err(|error| InteractionStoreError::Storage(error.to_string()))?;
        self.connection()
            .map_err(runtime_error)?
            .query_row(
                &select_inbox(
                    "WHERE i.scope_json=?1 AND i.source_channel=?2 AND i.reply_route_json=?3 \
                       AND i.source_message_id NOT LIKE ?4 AND i.kind='user_input' AND w.status=?5 \
                     ORDER BY i.received_at_ms DESC, i.interaction_id DESC LIMIT 1",
                ),
                params![
                    scope_json,
                    channel,
                    route_json,
                    format!("{}%", axon_domain::COMPLETION_STEER_SOURCE_PREFIX),
                    WORK_RUNNING,
                ],
                read_record,
            )
            .optional()
            .map_err(storage_error)
    }

    fn latest_external_interaction_for_channel(
        &self,
        workspace_id: &str,
        channel: &str,
    ) -> Result<Option<InteractionRecord>, InteractionStoreError> {
        latest_interaction_for_channel(self, workspace_id, channel, false)
    }

    fn latest_processing_interaction_for_channel(
        &self,
        workspace_id: &str,
        channel: &str,
    ) -> Result<Option<InteractionRecord>, InteractionStoreError> {
        latest_interaction_for_channel(self, workspace_id, channel, true)
    }

    fn latest_external_interaction_any(
        &self,
    ) -> Result<Option<InteractionRecord>, InteractionStoreError> {
        self.initialize().map_err(runtime_error)?;
        self.connection()
            .map_err(runtime_error)?
            .query_row(
                &select_inbox(
                    "WHERE i.source_channel<>?1 AND i.source_channel<>?3 \
                       AND i.source_message_id NOT LIKE ?2 AND i.kind='user_input' \
                     ORDER BY i.received_at_ms DESC, i.interaction_id DESC LIMIT 1",
                ),
                params![
                    SYSTEM_SOURCE_CHANNEL,
                    format!("{}%", axon_domain::COMPLETION_STEER_SOURCE_PREFIX),
                    AGENT_DISPATCH_SOURCE_CHANNEL
                ],
                read_record,
            )
            .optional()
            .map_err(storage_error)
    }

    fn interactions_for_session(
        &self,
        session_id: &str,
        limit: u32,
        before: Option<&InteractionCursor>,
    ) -> Result<Vec<InteractionRecord>, InteractionStoreError> {
        if session_id.trim().is_empty() {
            return Err(InteractionStoreError::InvalidState(
                "车道标识不能为空".to_owned(),
            ));
        }
        self.initialize().map_err(runtime_error)?;
        // 游标为空取最近一页，给出游标取它之前一页；行值比较与排序同键，故不漏不重。
        let mut records = self
            .with_snapshot_connection(|connection| {
                let mut statement = connection.prepare(&select_inbox(
                    "WHERE i.session_id=?1 AND i.kind='user_input' \
                     AND (?2 IS NULL OR (i.received_at_ms, i.interaction_id) < (?2, ?3)) \
                     ORDER BY i.received_at_ms DESC, i.interaction_id DESC LIMIT ?4",
                ))?;
                let rows = statement.query_map(
                    params![
                        session_id,
                        // SQLite 整数是 i64；毫秒时间戳远在其范围内，越界按最大值处理。
                        before
                            .map(|cursor| i64::try_from(cursor.received_at_ms).unwrap_or(i64::MAX)),
                        before.map(|cursor| cursor.interaction_id.as_str()),
                        limit
                    ],
                    read_record,
                )?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(runtime_error)?;
        records.reverse();
        Ok(records)
    }
}

impl SqliteRuntimeStore {
    /// 批量读取多条会话各自最新的一条轮次头（供子代理名册替代逐会话借还连接）。
    ///
    /// 每条会话仍走 `inbox_session_kind_recent` 上的索引点查、取一行即停，代价与会话
    /// 历史长度无关；改用 `ROW_NUMBER() OVER (PARTITION BY session_id ...)` 会让每个
    /// 会话都必须扫完自己的全部轮次，长会话子代理的名册因此退化成 O(轮次数)。
    pub fn latest_interaction_turn_heads_batch(
        &self,
        session_ids: &[&str],
    ) -> Result<std::collections::HashMap<String, Vec<InteractionTurnHead>>, InteractionStoreError>
    {
        let mut grouped = std::collections::HashMap::new();
        if session_ids.is_empty() {
            return Ok(grouped);
        }
        self.initialize().map_err(runtime_error)?;
        self.with_snapshot_connection(|connection| {
            let sql = format!(
                "SELECT i.interaction_id,{},i.received_at_ms {INBOX_STATE_JOIN} \
                 WHERE i.session_id=?1 AND i.kind='user_input' \
                 ORDER BY i.received_at_ms DESC, i.interaction_id DESC LIMIT 1",
                inbox_state_expr()
            );
            let mut statement = connection.prepare(&sql)?;
            for session_id in session_ids {
                let head = statement
                    .query_row(params![*session_id], |row| {
                        let interaction_id: String = row.get(0)?;
                        let raw_status: String = row.get(1)?;
                        let received_at_ms: i64 = row.get(2)?;
                        Ok(InteractionTurnHead {
                            interaction_id,
                            status: parse_status(&raw_status)?,
                            received_at_ms: u64::try_from(received_at_ms).unwrap_or(0),
                        })
                    })
                    .optional()?;
                if let Some(head) = head {
                    grouped.insert((*session_id).to_owned(), vec![head]);
                }
            }
            Ok(())
        })
        .map_err(runtime_error)?;
        Ok(grouped)
    }
}

fn workspace_scope_json(workspace_id: &str) -> Result<String, InteractionStoreError> {
    let scope = axon_domain::ScopeRef::workspace(workspace_id.to_owned())
        .map_err(|_| InteractionStoreError::InvalidState("Workspace ID 无效".to_owned()))?;
    serde_json::to_string(&scope).map_err(|error| InteractionStoreError::Storage(error.to_string()))
}

fn latest_interaction_for_channel(
    store: &SqliteRuntimeStore,
    workspace_id: &str,
    channel: &str,
    processing_only: bool,
) -> Result<Option<InteractionRecord>, InteractionStoreError> {
    store.initialize().map_err(runtime_error)?;
    let scope_json = workspace_scope_json(workspace_id)?;
    let state_clause = if processing_only {
        format!(" AND w.status='{WORK_RUNNING}'")
    } else {
        String::new()
    };
    let sql = select_inbox(&format!(
        "WHERE i.scope_json=?1 AND i.source_channel=?2 AND i.source_message_id NOT LIKE ?3\
         AND i.kind='user_input'{state_clause} \
         ORDER BY i.received_at_ms DESC, i.interaction_id DESC LIMIT 1"
    ));
    store
        .connection()
        .map_err(runtime_error)?
        .query_row(
            &sql,
            rusqlite::params![
                scope_json,
                channel,
                format!("{}%", axon_domain::COMPLETION_STEER_SOURCE_PREFIX)
            ],
            read_record,
        )
        .optional()
        .map_err(storage_error)
}
