use super::{
    DaemonHostRecord, RuntimeScheduleRecord, RuntimeStoreError, SessionActionRecord,
    SessionActionStatus, SessionIngressCursorStore, SessionRuntimeRecord, SqliteRuntimeStore,
};
use crate::domain::runtime::{SessionKind, SessionTrustScope};
use crate::infrastructure::lease_watch::{self, FenceDecision};
use crate::ports::{NewSessionRequest, RuntimeStore};
use axon_domain::{DaemonSessionId, GoalId, RuntimeHostId, SessionActionId, SessionRuntimeStatus};
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

const HOST_STATE_RUNNING: &str = "running";

/// 会话行的列顺序；`session_runtime_row` 按它取值，任何查询都必须照抄这一份。
pub(crate) const SESSION_COLUMNS: &str = "session_id,current_run_id,root_session_id,agent_path,kind,trust_scope,workspace_id,cwd,status,owner_host_id,owner_generation,worker_attempt,context_version,last_checkpoint_seq,last_event_sequence,last_activity_at_ms";

/// 记录会话最近一轮的 provider 与模型。
///
/// 条件里逐个比对新旧值：同一模型连续多轮时条件不成立，UPDATE 一行也不写，
/// 因此会话清单要读的这三列可以在每轮收口时刷新而不放大写入。
pub(crate) const SQL_RECORD_SESSION_MODEL: &str = "\
UPDATE sessions SET provider=?2,model=?3,model_name=?4 \
WHERE session_id=?1 AND (provider IS NOT ?2 OR model IS NOT ?3 OR model_name IS NOT ?4)";

/// 按标识读取单个会话。
pub(crate) fn sql_select_session_by_id() -> String {
    format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE session_id=?1")
}

pub(super) use super::decode::decode_error;

pub(crate) fn parse_session_kind(value: String) -> rusqlite::Result<SessionKind> {
    SessionKind::parse(&value).ok_or_else(|| decode_error("sessions.kind", &value))
}

/// 代理路径的规范形态：去掉首尾空白与开头的斜杠。
///
/// 各个入口给的是同一个 `AgentPath`，但落地与查询前都先归一，避免 `/root/a`
/// 与 `root/a` 被认成两个子代理。
pub(crate) fn normalize_agent_path(value: &str) -> String {
    value.trim().trim_start_matches('/').to_owned()
}
pub(crate) fn parse_trust_scope(value: String) -> rusqlite::Result<SessionTrustScope> {
    SessionTrustScope::parse(&value).ok_or_else(|| decode_error("sessions.trust_scope", &value))
}

/// 按 [`SELECT_SESSION`] 的列顺序构造会话记录。
pub(crate) fn session_runtime_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<SessionRuntimeRecord> {
    Ok(SessionRuntimeRecord {
        session_id: parse_session_id(row.get(0)?)?,
        current_run_id: row.get(1)?,
        root_session_id: row
            .get::<_, Option<String>>(2)?
            .map(parse_session_id)
            .transpose()?,
        agent_path: row.get(3)?,
        kind: parse_session_kind(row.get(4)?)?,
        trust_scope: parse_trust_scope(row.get(5)?)?,
        workspace_id: row.get(6)?,
        cwd: row.get(7)?,
        status: parse_runtime_status(&row.get::<_, String>(8)?),
        owner_host_id: row
            .get::<_, Option<String>>(9)?
            .map(parse_host_id)
            .transpose()?,
        owner_generation: row.get(10)?,
        worker_attempt: u32::try_from(row.get::<_, i64>(11)?)
            .map_err(|value| decode_error("sessions.worker_attempt", value))?,
        context_version: u64_value(row.get(12)?)?,
        last_checkpoint_seq: u64_value(row.get(13)?)?,
        last_event_sequence: u64_value(row.get(14)?)?,
        last_activity_at_ms: u64_value(row.get(15)?)?,
    })
}

pub(crate) fn storage(error: rusqlite::Error) -> RuntimeStoreError {
    RuntimeStoreError::Storage(error.to_string())
}
pub(crate) fn i64_value(value: u64) -> Result<i64, RuntimeStoreError> {
    i64::try_from(value)
        .map_err(|_| RuntimeStoreError::Storage("数值超出 SQLite INTEGER 范围".to_owned()))
}
pub(crate) fn u64_value(value: i64) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|_| decode_error("整数列", value))
}

pub(crate) fn parse_goal_id(value: String) -> rusqlite::Result<GoalId> {
    GoalId::new(value).map_err(|error| decode_error("goals.goal_id", error))
}
pub(crate) fn optional_u64(value: Option<i64>) -> rusqlite::Result<Option<u64>> {
    value.map(u64_value).transpose()
}
pub(crate) fn parse_session_id(value: String) -> rusqlite::Result<DaemonSessionId> {
    DaemonSessionId::new(value).map_err(|error| decode_error("sessions.session_id", error))
}
pub(crate) fn parse_action_id(value: String) -> rusqlite::Result<SessionActionId> {
    SessionActionId::new(value).map_err(|error| decode_error("work_items.execution_id", error))
}
pub(crate) fn parse_host_id(value: String) -> rusqlite::Result<RuntimeHostId> {
    RuntimeHostId::new(value).map_err(|error| decode_error("daemon_instances.host_id", error))
}
pub(crate) fn parse_runtime_status(value: &str) -> SessionRuntimeStatus {
    match value {
        "idle" => SessionRuntimeStatus::Idle,
        "running" => SessionRuntimeStatus::Running,
        "compacting" => SessionRuntimeStatus::Compacting,
        "waiting" => SessionRuntimeStatus::Waiting,
        "recovering" => SessionRuntimeStatus::Recovering,
        "draining" => SessionRuntimeStatus::Draining,
        "completed" => SessionRuntimeStatus::Completed,
        "failed" => SessionRuntimeStatus::Failed,
        _ => SessionRuntimeStatus::Created,
    }
}

pub(crate) fn parse_action_status(value: &str) -> SessionActionStatus {
    match value {
        "waiting" => SessionActionStatus::Waiting,
        "claimed" => SessionActionStatus::Claimed,
        "running" => SessionActionStatus::Running,
        "committed" => SessionActionStatus::Committed,
        "cancelled" => SessionActionStatus::Cancelled,
        "dead_letter" => SessionActionStatus::DeadLetter,
        _ => SessionActionStatus::Queued,
    }
}

/// 子代理会话的根会话列只认会话标识。
///
/// `root_session_id` 表达「属于哪条会话」。Thread 标识是 36 位 UUID，一旦混进来，按
/// `(root_session_id, agent_path)` 认子代理的查询就会静默落空，界面看到一条永远找不到
/// 父会话的子会话。校验放在唯一写入口，CLI、daemon 与测试都绕不过去。
fn ensure_root_session_column(request: &NewSessionRequest) -> Result<(), RuntimeStoreError> {
    if request.kind != SessionKind::Subagent {
        return Ok(());
    }
    let Some(root) = request.root_session_id.as_ref() else {
        return Err(RuntimeStoreError::Storage(
            "子代理会话缺少根会话标识".to_owned(),
        ));
    };
    if crate::application::is_ulid(root.as_str()) {
        return Ok(());
    }
    Err(RuntimeStoreError::Storage(format!(
        "子代理根会话标识必须是会话 ULID，收到 {} 位文本：{}",
        root.as_str().chars().count(),
        root.as_str()
    )))
}

impl SqliteRuntimeStore {
    pub(crate) fn create_session_impl(
        &self,
        request: &NewSessionRequest,
    ) -> Result<crate::domain::runtime::SessionRuntimeRecord, RuntimeStoreError> {
        self.initialize()?;
        // 关系列的口径在写入口一次判死：读侧与索引都假设它们是会话标识或代理路径。
        ensure_root_session_column(request)?;
        let current_run_id = Uuid::new_v4().to_string();
        // 代理路径在这一处归一：任何写入口都不会因为开头斜杠不同而落下两份身份。
        let agent_path = request.agent_path.as_deref().map(normalize_agent_path);
        let inserted = {
            let connection = self.connection()?;
            connection
                .execute(
                    "INSERT INTO sessions(session_id,workspace_id,trust_scope,kind,root_session_id,agent_path,goal_id,execution_id,current_run_id,run_generation,title,pinned,archived,sort_order,cwd,status,worker_attempt,context_version,last_checkpoint_seq,last_event_sequence,last_activity_at_ms,created_at_ms,updated_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,0,NULL,0,0,NULL,?10,?11,0,0,0,0,?12,?12,?12) ON CONFLICT(session_id) DO NOTHING",
                    params![
                        request.session_id.as_str(),
                        request.workspace_id.as_deref(),
                        request.trust_scope.as_str(),
                        request.kind.as_str(),
                        request.root_session_id.as_ref().map(|value| value.as_str()),
                        agent_path.as_deref(),
                        request.goal_id.as_deref(),
                        request.execution_id.as_deref(),
                        current_run_id,
                        request.cwd.as_str(),
                        SessionRuntimeStatus::Created.as_str(),
                        i64_value(request.now_ms)?,
                    ],
                )
                .map_err(storage)?
        };
        if inserted == 0 {
            return self.get_session_impl(&request.session_id);
        }
        Ok(crate::domain::runtime::SessionRuntimeRecord {
            session_id: request.session_id.clone(),
            current_run_id,
            root_session_id: request.root_session_id.clone(),
            agent_path: agent_path.clone(),
            kind: request.kind,
            trust_scope: request.trust_scope,
            workspace_id: request.workspace_id.clone(),
            cwd: request.cwd.clone(),
            status: SessionRuntimeStatus::Created,
            owner_host_id: None,
            owner_generation: None,
            worker_attempt: 0,
            context_version: 0,
            last_checkpoint_seq: 0,
            last_event_sequence: 0,
            last_activity_at_ms: request.now_ms,
        })
    }

    pub(crate) fn session_id_for_run_impl(
        &self,
        current_run_id: &str,
    ) -> Result<Option<DaemonSessionId>, RuntimeStoreError> {
        let connection = self.connection()?;
        let found = connection
            .query_row(
                "SELECT session_id FROM sessions WHERE current_run_id=?1 LIMIT 1",
                params![current_run_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(storage)?;
        match found {
            Some(session_id) => Ok(Some(parse_session_id(session_id).map_err(storage)?)),
            None => Ok(None),
        }
    }

    pub(crate) fn get_session_impl(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<crate::domain::runtime::SessionRuntimeRecord, RuntimeStoreError> {
        use crate::ports::RuntimeStore as _;
        self.initialize()?;
        let row = self.with_snapshot_connection(|connection| {
            connection
                .query_row(
                    &sql_select_session_by_id(),
                    params![session_id.as_str()],
                    session_runtime_row,
                )
                .optional()
        })?;
        row.ok_or_else(|| RuntimeStoreError::NotFound(session_id.to_string()))
    }

    pub(crate) fn list_pending_actions_impl(
        &self,
        session_id: &DaemonSessionId,
        limit: u32,
    ) -> Result<Vec<SessionActionRecord>, RuntimeStoreError> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare("SELECT execution_id,goal_id,session_id,kind,priority,CASE status WHEN 'completed' THEN 'committed' WHEN 'failed' THEN 'dead_letter' ELSE status END,dedupe_key,payload_json,goal_revision,context_version,claimed_by,claimed_generation,lease_expires_at_ms,attempt FROM work_items WHERE session_id=?1 AND status NOT IN ('completed','cancelled','failed') ORDER BY priority DESC,created_at_ms ASC,execution_id ASC LIMIT ?2")
            .map_err(storage)?;
        let rows = statement
            .query_map(
                params![session_id.as_str(), i64::from(limit)],
                Self::read_action,
            )
            .map_err(storage)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage)
    }

    /// 控制面 fence 校验：先读进程内租约快照，命中即纯内存放行。
    ///
    /// 判据的三条分支见 [`lease_watch::decide`]：`Allow` 直接放行（不再查任何库），
    /// `Deny` 立刻 fail-closed，`Unknown`（本进程没有这一代的快照）回落到改造前的
    /// `daemon_instances` 条件更新。回落分支的语义与改造前逐字一致，因此既有调用方与
    /// 测试的可见行为不变。
    ///
    /// `Allow` 分支**不**做「写入同值」的哨兵 UPDATE：它不改任何列，只用来把
    /// `daemon_instances` 保持在正确的行上供 JOIN、清理任务与只读路由使用，而续租线程
    /// 每一拍已经在维护同一行。业务库抖动时这条写锁要等满一整个 `busy_timeout`（实测
    /// 2 秒），换来的只是一次同值赋值；镜像落后本身不构成失效，回落分支的判据已经承认
    /// 这一点，因此放行路径不再付这笔钱。
    pub(crate) fn ensure_fence(
        transaction: &rusqlite::Transaction<'_>,
        host: &DaemonHostRecord,
        now_ms: u64,
    ) -> Result<(), RuntimeStoreError> {
        match lease_watch::decide(host, now_ms) {
            // 内存判定为放行时以它为准，且不需要任何 IO。
            FenceDecision::Allow => return Ok(()),
            FenceDecision::Deny => return Err(RuntimeStoreError::Fenced),
            // 本进程没有这一代的快照：回落到改造前的条件更新，语义逐字一致。
            FenceDecision::Unknown => {}
        }
        let changed = transaction.execute("UPDATE daemon_instances SET updated_at_ms = updated_at_ms WHERE host_id = ?1 AND generation = ?2 AND state = ?3 AND lease_expires_at_ms > ?4", params![host.host_id.as_str(), host.generation, HOST_STATE_RUNNING, i64_value(now_ms)?]).map_err(storage)?;
        if changed > 0 {
            return Ok(());
        }
        Err(RuntimeStoreError::Fenced)
    }

    /// 事件写入路径上的 fence 校验：命中内存快照即零 IO。
    ///
    /// 事件写入是最高频的写路径（每个流式帧一批），因此这里的判据必须是常数级：
    /// 一次序号校验读、四次字段读、一次哈希比对，**不加锁、不分配、不查任何库**。
    /// 快照由续租线程在 `lease.sqlite3` 写成功后刷新（见 [`lease_watch`]），
    /// 因此业务库再抖，这一层也不会有任何感知，更不会把抖动误判成代际失效。
    ///
    /// 快照里没有这一代时（本进程还没领取过、或宿主处于 `upgrade_requested` 等非运行态、
    /// 或测试里手工构造的记录），回落到原有的只读判据：一条按主键的 SELECT，判据与
    /// 改造前完全相同，fail-closed 语义不变。
    pub(crate) fn check_fence(
        transaction: &rusqlite::Transaction<'_>,
        host: &DaemonHostRecord,
        now_ms: u64,
    ) -> Result<(), RuntimeStoreError> {
        match lease_watch::decide(host, now_ms) {
            FenceDecision::Allow => return Ok(()),
            FenceDecision::Deny => return Err(RuntimeStoreError::Fenced),
            FenceDecision::Unknown => {}
        }
        let active = transaction
            .query_row(
                "SELECT 1 FROM daemon_instances WHERE host_id = ?1 AND generation = ?2 AND state = ?3 AND lease_expires_at_ms > ?4",
                params![
                    host.host_id.as_str(),
                    host.generation,
                    HOST_STATE_RUNNING,
                    i64_value(now_ms)?
                ],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(storage)?;
        if active.is_none() {
            return Err(RuntimeStoreError::Fenced);
        }
        Ok(())
    }

    pub(crate) fn read_action(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionActionRecord> {
        Ok(SessionActionRecord {
            action_id: parse_action_id(row.get(0)?)?,
            // 会话动作（session_id 类）没有所属目标：goal_id 列为空是常态，
            // 按非空字符串读会让每个会话动作都报「Invalid column type Null」。
            goal_id: row
                .get::<_, Option<String>>(1)?
                .map(parse_goal_id)
                .transpose()?,
            session_id: parse_session_id(row.get(2)?)?,
            kind: row.get(3)?,
            priority: row.get(4)?,
            status: parse_action_status(&row.get::<_, String>(5)?),
            dedupe_key: row.get(6)?,
            payload_json: row.get(7)?,
            goal_revision: optional_u64(row.get(8)?)?,
            context_version: optional_u64(row.get(9)?)?,
            claimed_by: row
                .get::<_, Option<String>>(10)?
                .map(parse_host_id)
                .transpose()?,
            claimed_generation: row.get(11)?,
            lease_expires_at_ms: optional_u64(row.get(12)?)?,
            attempt: u32::try_from(row.get::<_, i64>(13)?)
                .map_err(|value| decode_error("work_items.attempt", value))?,
        })
    }

    pub(crate) fn read_schedule(
        row: &rusqlite::Row<'_>,
    ) -> rusqlite::Result<RuntimeScheduleRecord> {
        Ok(RuntimeScheduleRecord {
            schedule_id: row.get(0)?,
            session_id: row
                .get::<_, Option<String>>(1)?
                .map(parse_session_id)
                .transpose()?,
            kind: row.get(2)?,
            expression: row.get(3)?,
            payload_json: row.get(4)?,
            delivery_mode: row.get(5)?,
            status: row.get(6)?,
            next_run_at_ms: optional_u64(row.get(7)?)?,
            lease_owner: row
                .get::<_, Option<String>>(8)?
                .map(parse_host_id)
                .transpose()?,
            lease_expires_at_ms: optional_u64(row.get(9)?)?,
            failure_count: u32::try_from(row.get::<_, i64>(10)?)
                .map_err(|value| decode_error("schedules.failure_count", value))?,
        })
    }
}

impl SessionIngressCursorStore for SqliteRuntimeStore {
    fn load_ingress_cursor(
        &self,
        adapter: &str,
        partition: &str,
    ) -> Result<Option<String>, RuntimeStoreError> {
        let connection = self.connection()?;
        connection
            .query_row(
                "SELECT cursor_json FROM ingress_cursors WHERE adapter=?1 AND partition_key=?2",
                params![adapter, partition],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage)
    }

    fn save_ingress_cursor(
        &self,
        adapter: &str,
        partition: &str,
        cursor_json: &str,
        now_ms: u64,
    ) -> Result<(), RuntimeStoreError> {
        let connection = self.connection()?;
        connection.execute("INSERT INTO ingress_cursors(adapter,partition_key,cursor_json,updated_at_ms) VALUES(?1,?2,?3,?4) ON CONFLICT(adapter,partition_key) DO UPDATE SET cursor_json=excluded.cursor_json,updated_at_ms=excluded.updated_at_ms", params![adapter, partition, cursor_json, i64_value(now_ms)?]).map_err(storage)?;
        Ok(())
    }
}
