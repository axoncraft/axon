//! Session Runtime repository 边界。
use super::HOST_STATE_RUNNING;
use super::SqliteRuntimeStore;
use super::helpers::{i64_value, parse_session_id, session_runtime_row, storage};
use super::lease_mirror::mirror_lease_expiry;
use crate::domain::runtime::{DaemonHostRecord, SessionRuntimeRecord};
use crate::infrastructure::lease_store::{
    HOST_STATE_HANDOFF_READY, HOST_STATE_UPGRADE_REQUESTED, LeaseStore, LegacyHostRow, RenewOutcome,
};
use crate::infrastructure::lease_watch;
use crate::ports::{RecoveringSettlement, RuntimeStore, RuntimeStoreError};
use axon_domain::RuntimeHostId;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

/// 控制面库同目录下的租约库句柄（只带路径，连接现开现关）。
fn lease_db(store: &SqliteRuntimeStore) -> LeaseStore {
    LeaseStore::beside(store.path())
}

/// 把现网 `daemon_instances` 的历史行一次性搬进租约库。
///
/// 只在**租约库第一次建立**时执行：完成标记写下之后每次启动只做一次主键点查就返回，
/// 全表读取因此不进启动热路径。标记与写入同事务，崩溃重入幂等。
fn migrate_legacy_host_leases(
    store: &SqliteRuntimeStore,
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    let lease = lease_db(store);
    lease.ensure_schema()?;
    if lease.legacy_migration_done()? {
        return Ok(());
    }
    let rows = store.with_snapshot_connection(read_legacy_host_rows)?;
    let migrated = lease.migrate_legacy_rows(&rows, now_ms)?;
    axon_logger::info(&format!(
        "租约库首次建立：已从运行时库迁移 {migrated} 条历史 Host 记录（共扫描 {} 条）",
        rows.len()
    ));
    Ok(())
}

/// 只读扫描 `daemon_instances`；迁移专用，不参与任何常规路径。
fn read_legacy_host_rows(
    connection: &rusqlite::Connection,
) -> rusqlite::Result<Vec<LegacyHostRow>> {
    let mut statement = connection.prepare(
        "SELECT host_id,generation,pid,process_start_id,state,lease_expires_at_ms \
         FROM daemon_instances",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(LegacyHostRow {
            host_id: row.get(0)?,
            generation: row.get(1)?,
            pid: u32::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
            process_start_id: row.get(3)?,
            state: row.get(4)?,
            lease_expires_at_ms: u64::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
        })
    })?;
    rows.collect()
}

/// 回收仍标记为活动、但对应进程已经退出的 Host lease。
///
/// 除 `running` 之外也必须扫 `upgrade_requested`：排空中的 Host 仍持有租约，进程退出后
/// 没人再续租，只扫 running 会让它和它的 handoff 行一直留到 deadline 过期。
pub(super) fn reap_dead_hosts(
    store: &SqliteRuntimeStore,
    now_ms: u64,
) -> Result<u32, RuntimeStoreError> {
    store.initialize()?;
    let mut connection = store.connection()?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    let mut statement = transaction
        .prepare(
            "SELECT host_id,pid,process_start_id FROM daemon_instances
              WHERE state IN ('running','upgrade_requested')",
        )
        .map_err(storage)?;
    let hosts = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    drop(statement);

    let mut reaped = 0_u32;
    let mut reaped_hosts = Vec::new();
    for (host_id, pid, process_start_id) in hosts {
        let lease_active: bool = transaction
            .query_row(
                "SELECT lease_expires_at_ms>?1 FROM daemon_instances
                 WHERE host_id=?2 AND state IN ('running','upgrade_requested')",
                params![i64_value(now_ms)?, host_id],
                |row| row.get(0),
            )
            .map_err(storage)?;
        if lease_active
            && super::host_process::host_process_matches(pid, process_start_id.as_deref())
        {
            continue;
        }
        let stopped = transaction
            .execute(
                "UPDATE daemon_instances SET state='stopped',updated_at_ms=?1
                 WHERE host_id=?2 AND state IN ('running','upgrade_requested')",
                params![i64_value(now_ms)?, host_id],
            )
            .map_err(storage)?;
        if stopped == 0 {
            continue;
        }
        // 宿主已经退出：它挂起的升级 handoff 不可能再被领取，直接作废，别留到 deadline。
        transaction
            .execute(
                "UPDATE upgrade_handoffs SET state='cancelled',updated_at_ms=?1
                 WHERE old_host_id=?2 AND state IN ('requested','ready')",
                params![i64_value(now_ms)?, host_id],
            )
            .map_err(storage)?;
        reaped_hosts.push(host_id);
        reaped = reaped.saturating_add(u32::try_from(stopped).unwrap_or(u32::MAX));
    }
    transaction.commit().map_err(storage)?;
    // 租约库的活跃行必须跟着停掉，否则只读路由会把已退出的进程当所有者，下一次领取也会被它挡住。
    for host_id in reaped_hosts {
        lease_db(store).stop_host(&host_id, now_ms)?;
    }
    Ok(reaped)
}

/// 直接扫描 `work_items` 并返回需要唤醒的内部运行上下文。
pub(super) fn list_runnable_execution_sessions(
    store: &SqliteRuntimeStore,
    now_ms: u64,
    limit: u32,
) -> Result<Vec<SessionRuntimeRecord>, RuntimeStoreError> {
    let connection = store.connection()?;
    let mut statement = connection
        .prepare("SELECT r.session_id,r.current_run_id,r.root_session_id,r.agent_path,r.kind,r.trust_scope,r.workspace_id,r.cwd,r.status,r.owner_host_id,r.owner_generation,r.worker_attempt,r.context_version,r.last_checkpoint_seq,r.last_event_sequence,r.last_activity_at_ms FROM sessions r WHERE r.status IN ('created','idle','running','recovering') AND EXISTS (SELECT 1 FROM work_items a WHERE a.session_id=r.session_id AND (a.status='queued' OR (a.status='running' AND a.cancellation_requested_at_ms IS NULL AND a.lease_expires_at_ms <= ?1))) ORDER BY r.last_activity_at_ms ASC LIMIT ?2")
        .map_err(storage)?;
    let rows = statement
        .query_map(
            params![i64_value(now_ms)?, i64::from(limit)],
            session_runtime_row,
        )
        .map_err(storage)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage)
}

pub(super) fn claim_host(
    store: &SqliteRuntimeStore,
    host_id: &RuntimeHostId,
    pid: u32,
    process_start_id: Option<&str>,
    now_ms: u64,
    lease_duration_ms: u64,
) -> Result<DaemonHostRecord, RuntimeStoreError> {
    store.initialize()?;
    // 迁移必须早于任何领取：老库的活跃行要先在租约库里可见，否则换代瞬间只读路由读不到它。
    migrate_legacy_host_leases(store, now_ms)?;
    let mut connection = store.connection()?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    let active: Option<String> = transaction
        .query_row(
            "SELECT host_id FROM daemon_instances \
             WHERE state = ?1 AND lease_expires_at_ms > ?2 LIMIT 1",
            params![HOST_STATE_RUNNING, i64_value(now_ms)?],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage)?;
    if active
        .as_deref()
        .is_some_and(|value| value != host_id.as_str())
    {
        return Err(RuntimeStoreError::Conflict(
            "已有 Daemon Host 持有 lease".to_owned(),
        ));
    }
    let generation = format!("{}-{}-{}", now_ms, pid, Uuid::new_v4());
    let expires = now_ms.saturating_add(lease_duration_ms);
    transaction
        .execute(
            "INSERT INTO daemon_instances(host_id,generation,pid,process_start_id,state, \
                lease_expires_at_ms,created_at_ms,updated_at_ms) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?7) \
             ON CONFLICT(host_id) DO UPDATE SET generation=excluded.generation, \
                pid=excluded.pid,process_start_id=excluded.process_start_id, \
                state=excluded.state,lease_expires_at_ms=excluded.lease_expires_at_ms, \
                updated_at_ms=excluded.updated_at_ms",
            params![
                host_id.as_str(),
                generation,
                i64::from(pid),
                process_start_id,
                HOST_STATE_RUNNING,
                i64_value(expires)?,
                i64_value(now_ms)?
            ],
        )
        .map_err(storage)?;
    transaction.commit().map_err(storage)?;
    let record = DaemonHostRecord {
        host_id: host_id.clone(),
        generation,
        pid,
        process_start_id: process_start_id.map(str::to_owned),
        state: HOST_STATE_RUNNING.to_owned(),
        lease_expires_at_ms: expires,
    };
    // 租约真值落独立库，并把内存投影刷新到这一代。领取失败必须上抛：没有租约行就没有
    // 可信的 fence 判据，宁可启动失败也不要带着无法判定的身份进业务。
    lease_db(store).claim(&record, now_ms)?;
    lease_watch::publish_running(&record, expires, lease_duration_ms);
    Ok(record)
}

pub(super) fn renew_host(
    store: &SqliteRuntimeStore,
    host: &DaemonHostRecord,
    now_ms: u64,
    lease_duration_ms: u64,
) -> Result<(), RuntimeStoreError> {
    let expires_at_ms = now_ms.saturating_add(lease_duration_ms);
    // 判定顺序固定为「先租约库、后业务库镜像」：上一版直接在业务库上做条件 UPDATE，抖动期间
    // 必然失败，租约行停在旧值，fence 判定把「行没被刷新」读成「代际已失效」并停摆。
    match lease_db(store).renew(host, expires_at_ms, now_ms) {
        Ok(RenewOutcome::Renewed) => {
            // 先刷内存，再写镜像：镜像只记 DEBUG 且不上抛，跨库失败不能反过来影响 fence 判据。
            lease_watch::publish_running(host, expires_at_ms, lease_duration_ms);
            mirror_lease_expiry(store, host, expires_at_ms, now_ms);
            Ok(())
        }
        // 不可重试的终态，也是「真的被另一个 Host 接管了 generation」的唯一信号。
        Ok(RenewOutcome::Rejected) => {
            lease_watch::publish_fenced(host);
            Err(RuntimeStoreError::Fenced)
        }
        // 独立库自己抖了：可重试的瞬时错误。宽限期放宽到「到期时刻 + TTL/2」，存量工作得以
        // 收口，越过宽限期仍然 fail-closed；续租线程按固定退避继续重试。
        Err(error) => {
            lease_watch::open_renew_grace(host, lease_duration_ms);
            Err(error)
        }
    }
}

pub(super) fn request_upgrade(
    store: &SqliteRuntimeStore,
    host: &DaemonHostRecord,
    handoff_token: &str,
    target_version: &str,
    deadline_at_ms: u64,
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    let mut connection = store.connection()?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    SqliteRuntimeStore::ensure_fence(&transaction, host, now_ms)?;
    let changed = transaction
        .execute(
            "UPDATE daemon_instances SET state='upgrade_requested',updated_at_ms=?1 \
         WHERE host_id=?2 AND generation=?3 AND state='running'",
            params![i64_value(now_ms)?, host.host_id.as_str(), host.generation],
        )
        .map_err(storage)?;
    if changed == 0 {
        return Err(RuntimeStoreError::Fenced);
    }
    let admission_id = Uuid::new_v4().to_string();
    transaction.execute(
        "INSERT INTO upgrade_handoffs(admission_id,handoff_token,target_version,old_host_id,old_generation,deadline_at_ms,created_at_ms,updated_at_ms,state) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?7,'requested')",
        params![
            admission_id,
            handoff_token,
            target_version,
            host.host_id.as_str(),
            host.generation,
            i64_value(deadline_at_ms)?,
            i64_value(now_ms)?
        ],
    ).map_err(storage)?;
    transaction.commit().map_err(storage)?;
    // 租约库同步进入排空态：只影响「还能不能续租」，判定仍回落控制面库的既有判据。
    lease_db(store).mark_state(host, HOST_STATE_UPGRADE_REQUESTED, now_ms)?;
    lease_watch::publish_not_running(host, host.lease_expires_at_ms);
    Ok(())
}

pub(super) fn mark_handoff_ready(
    store: &SqliteRuntimeStore,
    host: &DaemonHostRecord,
    handoff_token: &str,
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    let mut connection = store.connection()?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    let active_actions: i64 = transaction
        .query_row(
            "SELECT COUNT(*) FROM work_items WHERE claimed_by=?1 AND claimed_generation=?2 AND status='running' AND lease_expires_at_ms > ?3",
            params![host.host_id.as_str(), host.generation, i64_value(now_ms)?],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if active_actions > 0 {
        return Err(RuntimeStoreError::Conflict(
            "仍有 Provider Action 执行中，不能完成升级 handoff".to_owned(),
        ));
    }
    let changed = transaction
        .execute(
            "UPDATE daemon_instances SET state='handoff_ready',updated_at_ms=?1 \
         WHERE host_id=?2 AND generation=?3 AND state='upgrade_requested'",
            params![i64_value(now_ms)?, host.host_id.as_str(), host.generation],
        )
        .map_err(storage)?;
    if changed == 0 {
        return Err(RuntimeStoreError::Fenced);
    }
    let admission = transaction
        .execute(
            "UPDATE upgrade_handoffs SET state='ready',updated_at_ms=?4 \
         WHERE handoff_token=?1 AND old_host_id=?2 AND old_generation=?3 AND state='requested'",
            params![
                handoff_token,
                host.host_id.as_str(),
                host.generation,
                i64_value(now_ms)?
            ],
        )
        .map_err(storage)?;
    if admission == 0 {
        return Err(RuntimeStoreError::Fenced);
    }
    transaction.commit().map_err(storage)?;
    // 进入 handoff_ready 之后不再续租（与控制面库既有判据一致），判定回落旧口径。
    lease_db(store).mark_state(host, HOST_STATE_HANDOFF_READY, now_ms)?;
    lease_watch::publish_not_running(host, host.lease_expires_at_ms);
    Ok(())
}

pub(super) fn claim_upgrade_replacement(
    store: &SqliteRuntimeStore,
    host_id: &RuntimeHostId,
    pid: u32,
    process_start_id: Option<&str>,
    handoff_token: &str,
    now_ms: u64,
    lease_duration_ms: u64,
) -> Result<DaemonHostRecord, RuntimeStoreError> {
    let mut connection = store.connection()?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    let admission: Option<(String, String)> = transaction
        .query_row(
            "SELECT old_host_id,old_generation FROM upgrade_handoffs WHERE handoff_token=?1 AND state='ready' AND deadline_at_ms>=?2",
            params![handoff_token, i64_value(now_ms)?],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(storage)?;
    let Some((old_host_id, old_generation)) = admission else {
        return Err(RuntimeStoreError::Fenced);
    };
    let generation = format!("{}-{}-{}", now_ms, pid, Uuid::new_v4());
    let expires = now_ms.saturating_add(lease_duration_ms);
    transaction.execute(
        "INSERT INTO daemon_instances(host_id,generation,pid,process_start_id,state,lease_expires_at_ms,created_at_ms,updated_at_ms) \
         VALUES(?1,?2,?3,?4,'running',?5,?6,?6)",
        params![
            host_id.as_str(),
            generation,
            i64::from(pid),
            process_start_id,
            i64_value(expires)?,
            i64_value(now_ms)?
        ],
    ).map_err(storage)?;
    let stopped = transaction
        .execute(
            "UPDATE daemon_instances SET state='stopped',updated_at_ms=?1 \
         WHERE host_id=?2 AND generation=?3 AND state='handoff_ready'",
            params![i64_value(now_ms)?, old_host_id, old_generation],
        )
        .map_err(storage)?;
    if stopped == 0 {
        return Err(RuntimeStoreError::Fenced);
    }
    transaction.execute(
        "UPDATE upgrade_handoffs SET state='claimed',claimed_by=?1,claimed_at_ms=?2,updated_at_ms=?2 \
         WHERE handoff_token=?3 AND state='ready'",
        params![host_id.as_str(), i64_value(now_ms)?, handoff_token],
    ).map_err(storage)?;
    transaction.commit().map_err(storage)?;
    let record = DaemonHostRecord {
        host_id: host_id.clone(),
        generation,
        pid,
        process_start_id: process_start_id.map(str::to_owned),
        state: HOST_STATE_RUNNING.to_owned(),
        lease_expires_at_ms: expires,
    };
    // 换代：新代际在独立租约库里领取，老代际那一行同时被停掉，它的下一次续租必然落空。
    lease_db(store).claim(&record, now_ms)?;
    lease_watch::publish_running(&record, expires, lease_duration_ms);
    Ok(record)
}

/// 恢复租约失效的 Session，并把水位与事件面对齐。
///
/// 分三段执行，目的是**把文件 IO 移出写事务**：
/// 1. 只读取出候选会话与它们的水位（不拿写锁）；
/// 2. 逐会话读事件面末条（文件 IO，不持锁）；
/// 3. 一个短写事务里带水位 CAS 落账，水位在期间被别人改过就跳过该会话。
///
/// 直接在第一段事务里读日志会把写锁按住整个「会话数 × 单会话文件读」的时间：
/// 解锁前 WAL 无法回卷，其他写者全部在 `busy_timeout` 里排队，表现为
/// `database is locked` 风暴。
pub(super) fn recover_expired_sessions(
    store: &SqliteRuntimeStore,
    host: &DaemonHostRecord,
    now_ms: u64,
    limit: u32,
) -> Result<Vec<SessionRuntimeRecord>, RuntimeStoreError> {
    let plan = plan_recovery(store, host, now_ms, limit)?;
    if plan.is_empty() {
        /*
         * 没有候选也要过一遍 fence：状态不成立时调用方必须看到 Fenced 而不是空结果。
         *
         * 这里只读判定：fence 走只读口径，与 `check_fence` 同一判据。空集合下拿写锁只是
         * 白占一次别的写者必须排队的位置，而这条路径每秒都会被 tick 调一次。
         */
        let mut connection = store.connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(storage)?;
        SqliteRuntimeStore::check_fence(&transaction, host, now_ms)?;
        transaction.commit().map_err(storage)?;
        return Ok(Vec::new());
    }
    let mut recovered = Vec::with_capacity(plan.len());
    for step in plan {
        /*
         * 锁序固定为「先会话锁、后数据库写事务」：水位 CAS 与新序号必须在同一把会话锁内
         * 完成，否则与逐帧追加交错会写出乱序尾并触发「序号与文件尾不符」的重排。
         */
        let lock = store.event_log_write_lock(&step.session_id);
        let guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (runtime, mut event) = {
            let mut connection = store.connection()?;
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            SqliteRuntimeStore::ensure_fence(&transaction, host, now_ms)?;
            // 水位 CAS：只读探路到现在之间若有别的写者推进过水位，这一步必须落空，
            // 否则会用旧水位算出的事件序号覆盖别人的进度。
            let changed = transaction
                .execute(
                    "UPDATE sessions SET status='recovering',owner_host_id=?1,owner_generation=?2,\
                     worker_attempt=worker_attempt+1,last_activity_at_ms=?3,updated_at_ms=?3,\
                     last_event_sequence=?4 \
                     WHERE session_id=?5 AND last_event_sequence=?6 \
                     AND status IN ('running','compacting','waiting')",
                    params![
                        host.host_id.as_str(),
                        host.generation,
                        i64_value(now_ms)?,
                        step.next_event,
                        step.session_id.as_str(),
                        i64_value(step.recorded_sequence)?,
                    ],
                )
                .map_err(storage)?;
            let outcome = if changed == 0 {
                None
            } else {
                let runtime = transaction
                    .query_row(
                        "SELECT session_id,current_run_id,root_session_id,agent_path,kind,trust_scope,workspace_id,cwd,status,owner_host_id,owner_generation,worker_attempt,context_version,last_checkpoint_seq,last_event_sequence,last_activity_at_ms \
                         FROM sessions WHERE session_id=?1",
                        params![step.session_id.as_str()],
                        session_runtime_row,
                    )
                    .map_err(storage)?;
                let event = crate::domain::runtime::SessionEventRecord {
                    session_id: step.session_id.clone(),
                    sequence: step.next_sequence,
                    generation: host.generation.clone(),
                    event_type: "session_recovered".to_owned(),
                    payload_json: step.payload_json.clone(),
                    emitted_at_ms: now_ms,
                };
                Some((runtime, event))
            };
            transaction.commit().map_err(storage)?;
            match outcome {
                Some(pair) => pair,
                None => {
                    drop(guard);
                    continue;
                }
            }
        };
        /*
         * 控制面已落定，证据帧紧跟着写。落盘失败时如实留痕并停止本轮，已落成的前序会话
         * 照常返回；复核口径见日志里的 session 与 sequence。
         */
        if let Err(error) = super::event_log_repository::write_records_locked(
            store,
            std::slice::from_mut(&mut event),
            None,
        ) {
            axon_logger::error(&format!(
                "控制面已恢复但证据帧未落盘（该会话缺 session_recovered 帧）: session={} sequence={} error={error:?}",
                event.session_id.as_str(),
                event.sequence
            ));
            drop(guard);
            break;
        }
        drop(guard);
        recovered.push(runtime);
    }
    Ok(recovered)
}

/// 一段待恢复会话的落账计划：水位、要补的会话级事件与 CAS 条件都已算好。
struct RecoveryStep {
    session_id: axon_domain::DaemonSessionId,
    /// 计划依据的水位；落账时 CAS 比对它，期间被别人推进过就跳过该会话。
    recorded_sequence: u64,
    next_event: i64,
    next_sequence: u64,
    payload_json: String,
}

/// 只读取候选会话，并在**不持写锁**的情况下读完事件面末条，产出落账计划。
fn plan_recovery(
    store: &SqliteRuntimeStore,
    host: &DaemonHostRecord,
    now_ms: u64,
    limit: u32,
) -> Result<Vec<RecoveryStep>, RuntimeStoreError> {
    let connection = store.connection()?;
    let mut statement = connection
        .prepare(
            "SELECT runtime.session_id, runtime.last_event_sequence FROM sessions AS runtime \
             LEFT JOIN daemon_instances AS owner ON owner.host_id = runtime.owner_host_id AND owner.generation = runtime.owner_generation \
             WHERE runtime.status IN ('running','compacting','waiting') \
             AND (runtime.owner_host_id IS NULL OR owner.host_id IS NULL OR owner.lease_expires_at_ms <= ?1) \
             AND NOT (runtime.owner_host_id = ?3 AND runtime.owner_generation = ?4) \
             ORDER BY runtime.last_activity_at_ms ASC LIMIT ?2",
        )
        .map_err(storage)?;
    let candidates = statement
        .query_map(
            params![
                i64_value(now_ms)?,
                i64::from(limit),
                host.host_id.as_str(),
                host.generation
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    drop(statement);
    let mut plan = Vec::with_capacity(candidates.len());
    for (raw_id, recorded) in candidates {
        let recorded = u64::try_from(recorded)
            .map_err(|_| RuntimeStoreError::Storage("事件水位为负".to_owned()))?;
        let session_id = parse_session_id(raw_id)
            .map_err(|_| RuntimeStoreError::Storage("会话标识无效".to_owned()))?;
        // 水位与事件面对账：控制面记的末条序号必须等于真正落盘的末条序号。
        // 崩溃可能让两者差开（帧已落盘但水位没推进，或控制面先提交而帧没落盘），
        // 不对账就会写出序号不单调的日志。日志缺失时保持水位不变。
        let durable = super::event_log_repository::durable_tail(store, &session_id)?;
        let (watermark, reconciliation) = match durable {
            Some((tail, tail_generation)) if tail != recorded => (
                tail,
                serde_json::json!({
                    "watermarkBefore": recorded,
                    "watermarkAfter": tail,
                    "logTail": tail,
                    "tailGeneration": tail_generation,
                }),
            ),
            _ => (recorded, serde_json::Value::Null),
        };
        let next_event = i64::try_from(watermark.saturating_add(1))
            .map_err(|_| RuntimeStoreError::Storage("事件序号超出范围".to_owned()))?;
        let next_sequence = u64::try_from(next_event)
            .map_err(|_| RuntimeStoreError::Storage("事件序号超出范围".to_owned()))?;
        plan.push(RecoveryStep {
            session_id,
            recorded_sequence: recorded,
            next_event,
            next_sequence,
            // 会话级事件，不归属任何 Interaction，故 interaction_id 留空。
            payload_json: serde_json::json!({
                "ownerGeneration": host.generation,
                "checkpointRecovered": true,
                "watermarkReconciled": reconciliation,
            })
            .to_string(),
        });
    }
    Ok(plan)
}

/// 收敛停在 `recovering` 的会话：这个状态必须有归宿（INV-7）。
///
/// 两条规则，一条都不允许长期停留：
/// 1. **没有可执行的工作项**：会话下没有 `work_item`，或工作项已全部落定终态，
///    就把会话送回 `idle`。这正是崩溃恢复之后最常见的形状：原 worker 的租约失效，
///    收口路径已经把工作项结算掉，只剩会话还挂在 `recovering`。
/// 2. **超过 TTL 仍未派发**：会话停在 `recovering` 超过 `ttl_ms`，工作项却还停在
///    排队态，说明没有任何执行者会来领它。此时收口为 `interrupted` 并追加对应事件，
///    会话随即回 `idle`。
///
/// 运行中且租约仍然有效的工作项不动：那说明还有执行者，压缩成一个「没有归宿」的
/// 判断只会把别人的活抢掉。细节与实现见 `recovering_settlement_repository`。
pub(super) fn settle_recovering_sessions(
    store: &SqliteRuntimeStore,
    host: &DaemonHostRecord,
    now_ms: u64,
    ttl_ms: u64,
    limit: u32,
) -> Result<RecoveringSettlement, RuntimeStoreError> {
    super::recovering_settlement_repository::settle_recovering_sessions(
        store, host, now_ms, ttl_ms, limit,
    )
}

/// Runtime 聚合 repository 视图。
#[derive(Debug, Clone, Copy)]
pub struct RuntimeRepository<'a, S> {
    /// 底层运行时事实源。
    pub store: &'a S,
}
impl<'a, S: RuntimeStore> RuntimeRepository<'a, S> {
    /// 创建 repository 视图。
    #[must_use]
    pub fn new(store: &'a S) -> Self {
        Self { store }
    }
    /// 初始化事实源。
    pub fn initialize(&self) -> Result<(), RuntimeStoreError> {
        self.store.initialize()
    }
}
