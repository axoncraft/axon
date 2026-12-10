//! 会话事件的文件写入与读取。
//!
//! 序号由控制面分配（`sessions.last_event_sequence`），文件只承载内容。
//! 写入顺序固定为「先控制面事务、后文件追加」：崩溃时最多出现"水位大于文件尾"，
//! 恢复逻辑据此回退水位并补一条 `session_recovered`。

use rusqlite::{OptionalExtension, params};

use super::SqliteRuntimeStore;
// `i64_value` 只剩单测（水位夹具）在用：生产路径的号段分配已随合并写入整体迁到 `merge`。
#[cfg(test)]
use super::helpers::i64_value;
use super::helpers::storage;
use crate::domain::runtime::{DaemonHostRecord, SessionEventRecord};
use crate::ports::{CompactedInteractionTail, EventLogStore, RuntimeStore as _, RuntimeStoreError};
use axon_domain::{DaemonSessionId, InteractionId};

/// 事件面写入失败的观测、水位补偿与有界重试。
#[path = "event_log_payload.rs"]
mod payload;

#[path = "event_log_write_failure.rs"]
mod write_failure;

/// 投影水位：同一批事件只投影一次。
#[path = "projection_watermark.rs"]
mod projection_watermark;

/// 派生投影的进程内单线程队列。
#[path = "projection_worker.rs"]
mod projection_worker;

/// 派生投影的重建入口：按会话从事件日志整体重放。
#[path = "projection_rebuild.rs"]
mod projection_rebuild;

/// 事件帧的合并写入：会话级单写者队列与按批提交。
#[path = "event_log_merge.rs"]
mod merge;

/// 事件回源的分页限时读取。
#[path = "event_log_replay.rs"]
mod replay;

/// 刷投影身份：正文分级与修复重排共用。
pub(super) fn refresh_projection_identity(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
) {
    projection_watermark::refresh_log_identity(store, session_id);
}

pub(super) fn log_error(error: axon_eventlog::EventLogError) -> RuntimeStoreError {
    RuntimeStoreError::Storage(error.to_string())
}

/// 追加一批事件：先在控制面 fence 并推进水位，再写事件面文件。
///
/// `interaction_lease` 非空时，额外校验该 Interaction 仍处于 processing 且租约未过期，
/// 并把归属落到记录上，供按 Interaction 定向取帧。
pub(super) fn append_events(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    host: &DaemonHostRecord,
    events: &[(String, String)],
    now_ms: u64,
    interaction_lease: Option<(&InteractionId, &str)>,
) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
    append_events_with(
        store,
        session_id,
        host,
        events,
        now_ms,
        interaction_lease,
        None,
    )
}

/// 只写归属、不校验租约的追加：轮次已收口时用。
///
/// 租约是「这一轮还在跑」的凭据，收口之后就必然失效；而逐轮指标、终态摘要这类事实
/// 恰恰在收口之后才写。本入口因此只做归属，不碰状态机：既不打开「无租约也能改状态」
/// 的口子，也不让先收口的轮次永远拿不到自己的读数。
pub(super) fn append_attributed_events(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    host: &DaemonHostRecord,
    interaction_id: &InteractionId,
    events: &[(String, String)],
    now_ms: u64,
) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
    append_events_with(
        store,
        session_id,
        host,
        events,
        now_ms,
        None,
        Some(interaction_id),
    )
}

fn append_events_with(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    host: &DaemonHostRecord,
    events: &[(String, String)],
    now_ms: u64,
    interaction_lease: Option<(&InteractionId, &str)>,
    attribution: Option<&InteractionId>,
) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
    if events.is_empty() {
        return Ok(Vec::new());
    }
    /*
     * 写入交给 [`merge`]：同一会话的帧在那里合批，一批只付一次控制面事务与一次文件追加。
     *
     * 「分配序号与落盘必须在同一把会话锁里完成」这条不变量没有变：合并写者仍然持
     * `event_log_write_lock` 完成这两步（见 `event_log_merge` 模块文档）。它改变的只是
     * 「一帧一次提交」变成「一批一次提交」，以及同一会话同时只允许一个写者在提交。
     */
    merge::submit(
        store,
        session_id,
        host,
        events,
        now_ms,
        interaction_lease,
        attribution,
    )
}

/// 读取序号严格大于 `after_sequence` 的至多 `limit` 条事件。
///
/// 分块限时读取：单次调用有时间上界，超出预算就返回已读部分（见 `event_log_replay`）。
pub(super) fn replay_events(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    after_sequence: u64,
    limit: u32,
) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
    replay::read_events(store, session_id, after_sequence, limit)
}

/// 读取某条 Interaction 在 `after_sequence` 之后的至多 `limit` 条事件。
///
/// 与 [`replay_events`] 同一套分块限时口径：单次调用有时间上界，调用方按游标续读。
pub(super) fn replay_interaction_events(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    interaction_id: &InteractionId,
    after_sequence: u64,
    limit: u32,
) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
    replay::read_interaction_events(store, session_id, interaction_id, after_sequence, limit)
}

/// 读取一组 Interaction 各自最近一条 `turn_metrics` 事件。
///
/// 只解压「可能属于这些交互」的帧：指纹粗筛加逐条确认，一页历史因此是每条交互一次
/// 尾部定位，而不是把整条会话解压一遍。事件不存在（CLI 直跑、老会话）的轮次不出现在
/// 结果里，调用方按读数未知降级。
pub(super) fn latest_turn_metrics(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    interaction_ids: &[InteractionId],
) -> Result<Vec<(String, axon_eventlog::TurnMetrics)>, RuntimeStoreError> {
    if interaction_ids.is_empty() {
        return Ok(Vec::new());
    }
    let path = store.event_log(session_id).path();
    if !path.exists() {
        return Ok(Vec::new());
    }
    let wanted: Vec<&str> = interaction_ids.iter().map(InteractionId::as_str).collect();
    let kind = axon_eventlog::RuntimeEventKind::TurnMetrics.as_str();
    let records =
        axon_eventlog::read_latest_per_interaction(&path, &wanted, kind).map_err(log_error)?;
    Ok(records
        .into_iter()
        .filter_map(|entry| {
            let metrics =
                serde_json::from_value::<axon_eventlog::TurnMetrics>(entry.record.payload).ok()?;
            Some((entry.interaction_id, metrics))
        })
        .collect())
}

/// 读取某条 Interaction 自身的尾窗帧，按序号升序。
pub(super) fn interaction_tail_window(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    interaction_id: &InteractionId,
    limit: u32,
) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
    let path = store.event_log(session_id).path();
    if !path.exists() {
        return Ok(Vec::new());
    }
    let keep = usize::try_from(limit).unwrap_or(usize::MAX);
    // 尾窗结合 `turn_activity.(first_seq, last_seq)` 跳过早于该轮的历史跨交互帧。
    let seq_bounds = store
        .turn_activity_seq_bounds(session_id.as_str(), interaction_id.as_str())
        .ok()
        .flatten();
    let records = axon_eventlog::read_interaction_tail_bounded(
        &path,
        interaction_id.as_str(),
        keep,
        seq_bounds,
    )
    .map_err(log_error)?;
    let records = super::event_body_tiering::hydrate_archived_records(
        store,
        session_id,
        interaction_id.as_str(),
        records,
    );
    Ok(records
        .iter()
        .map(|record| from_runtime_record(session_id, record))
        .collect())
}

/// 读取某条 Interaction 自身的压缩尾窗帧：倒序边读边折叠连续冗余 `usageUpdate`。
pub(super) fn interaction_tail_window_compacted(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    interaction_id: &InteractionId,
    limit: u32,
) -> Result<CompactedInteractionTail, RuntimeStoreError> {
    let path = store.event_log(session_id).path();
    if !path.exists() {
        return Ok(CompactedInteractionTail::default());
    }
    let keep = usize::try_from(limit).unwrap_or(usize::MAX);
    let seq_bounds = store
        .turn_activity_seq_bounds(session_id.as_str(), interaction_id.as_str())
        .ok()
        .flatten();
    let compacted = axon_eventlog::read_interaction_tail_compacted_bounded(
        &path,
        interaction_id.as_str(),
        keep,
        seq_bounds,
    )
    .map_err(log_error)?;
    let records = super::event_body_tiering::hydrate_archived_records(
        store,
        session_id,
        interaction_id.as_str(),
        compacted.records,
    );
    Ok(CompactedInteractionTail {
        records: records
            .iter()
            .map(|record| from_runtime_record(session_id, record))
            .collect(),
        has_earlier: compacted.has_earlier,
    })
}

impl EventLogStore for SqliteRuntimeStore {
    fn append_event(
        &self,
        session_id: &DaemonSessionId,
        host: &DaemonHostRecord,
        event_type: &str,
        payload_json: &str,
        now_ms: u64,
    ) -> Result<SessionEventRecord, RuntimeStoreError> {
        let batch = [(event_type.to_owned(), payload_json.to_owned())];
        let session_kind = self.get_session(session_id)?.kind;
        <Self as EventLogStore>::ensure_session_level_events(session_id, session_kind, &batch)?;
        let mut records = append_events(self, session_id, host, &batch, now_ms, None)?;
        records
            .pop()
            .ok_or_else(|| RuntimeStoreError::Storage("事件未写入".to_owned()))
    }

    fn append_events(
        &self,
        session_id: &DaemonSessionId,
        host: &DaemonHostRecord,
        events: &[(String, String)],
        now_ms: u64,
    ) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
        let session_kind = self.get_session(session_id)?.kind;
        <Self as EventLogStore>::ensure_session_level_events(session_id, session_kind, events)?;
        append_events(self, session_id, host, events, now_ms, None)
    }

    fn append_interaction_events(
        &self,
        session_id: &DaemonSessionId,
        host: &DaemonHostRecord,
        interaction_id: &InteractionId,
        lease_token: &str,
        events: &[(String, String)],
        now_ms: u64,
    ) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
        append_events(
            self,
            session_id,
            host,
            events,
            now_ms,
            Some((interaction_id, lease_token)),
        )
    }

    fn append_attributed_events(
        &self,
        session_id: &DaemonSessionId,
        host: &DaemonHostRecord,
        interaction_id: &InteractionId,
        events: &[(String, String)],
        now_ms: u64,
    ) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
        append_attributed_events(self, session_id, host, interaction_id, events, now_ms)
    }

    fn replay_events(
        &self,
        session_id: &DaemonSessionId,
        after_sequence: u64,
        limit: u32,
    ) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
        replay_events(self, session_id, after_sequence, limit)
    }

    fn replay_interaction_events(
        &self,
        session_id: &DaemonSessionId,
        interaction_id: &InteractionId,
        after_sequence: u64,
        limit: u32,
    ) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
        replay_interaction_events(self, session_id, interaction_id, after_sequence, limit)
    }

    fn interaction_tail_window(
        &self,
        session_id: &DaemonSessionId,
        interaction_id: &InteractionId,
        limit: u32,
    ) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
        interaction_tail_window(self, session_id, interaction_id, limit)
    }

    fn interaction_tail_window_compacted(
        &self,
        session_id: &DaemonSessionId,
        interaction_id: &InteractionId,
        limit: u32,
    ) -> Result<CompactedInteractionTail, RuntimeStoreError> {
        interaction_tail_window_compacted(self, session_id, interaction_id, limit)
    }

    fn latest_turn_metrics(
        &self,
        session_id: &DaemonSessionId,
        interaction_ids: &[InteractionId],
    ) -> Result<Vec<(String, axon_eventlog::TurnMetrics)>, RuntimeStoreError> {
        latest_turn_metrics(self, session_id, interaction_ids)
    }
}

/// 事件面真正落盘的末条序号与 generation；日志不存在或没有完整帧时返回 `None`。
///
/// 撕裂尾不算已落盘：它会被写侧截断，水位不该跟着它走。
///
/// 只解压末帧：恢复路径要给每个待恢复会话核对水位，逐会话全量解压会把一次恢复
/// 放大成「会话数 × 日志大小」的读放大。
pub(super) fn durable_tail(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
) -> Result<Option<(u64, Option<String>)>, RuntimeStoreError> {
    let path = store.event_log(session_id).path();
    if !path.is_file() {
        return Ok(None);
    }
    let tail = axon_eventlog::read_tail_record(&path).map_err(log_error)?;
    Ok(tail.map(|record| (record.sequence, record.generation.clone())))
}

fn to_runtime_record(
    record: &SessionEventRecord,
    interaction_id: Option<&str>,
    origin_channel: Option<&str>,
) -> axon_eventlog::RuntimeEventRecord {
    let payload = serde_json::from_str::<serde_json::Value>(&record.payload_json)
        .unwrap_or_else(|_| serde_json::Value::String(record.payload_json.clone()));
    let payload = payload::with_interaction(payload, interaction_id);
    axon_eventlog::RuntimeEventRecord {
        sequence: record.sequence,
        emitted_at_ms: record.emitted_at_ms,
        generation: Some(record.generation.clone()),
        interaction_id: interaction_id.map(str::to_owned),
        origin_channel: origin_channel.map(str::to_owned),
        // 这三个写入口都来自外部渠道触发的一轮执行（交互、动作、失败、隔离），
        // 因此来源类别固定是外部；定时与目标推进的上游另有生产者，不经过这里。
        origin_kind: axon_eventlog::TurnOrigin::External,
        event_type: axon_eventlog::RuntimeEventKind::from_str_lossy(&record.event_type),
        payload,
    }
}

/// 入站事实的来源渠道：只取一条，缺失时按内部轮次处理。
fn interaction_channel(
    store: &SqliteRuntimeStore,
    interaction_id: Option<&str>,
) -> Result<Option<String>, RuntimeStoreError> {
    let Some(interaction_id) = interaction_id else {
        return Ok(None);
    };
    let connection = store.connection()?;
    connection
        .query_row(
            "SELECT CASE WHEN TRIM(client)='' THEN source_channel ELSE client END FROM inbox WHERE interaction_id=?1",
            params![interaction_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(storage)
}

fn from_runtime_record(
    session_id: &DaemonSessionId,
    record: &axon_eventlog::RuntimeEventRecord,
) -> SessionEventRecord {
    let payload_json = match &record.payload {
        serde_json::Value::String(raw) => raw.clone(),
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_owned()),
    };
    SessionEventRecord {
        session_id: session_id.clone(),
        sequence: record.sequence,
        generation: record.generation.clone().unwrap_or_default(),
        event_type: record.event_type.as_str().to_owned(),
        payload_json,
        emitted_at_ms: record.emitted_at_ms,
    }
}
/// 在调用方已持会话写锁、并已分配序号推进水位之后，只把事件写进事件面文件。
///
/// 调用前置条件有两条，缺一不可：批次属于同一个会话，且调用方已持有该会话的
/// [`event_log_write_lock`](SqliteRuntimeStore::event_log_write_lock)。原因与
/// [`write_records_locked`] 相同：分配序号与落盘必须落在同一把锁里，锁由调用方持有才能
/// 覆盖它自己的控制面事务。`std::sync::Mutex` 不可重入，持锁调用方不得再走任何自带取锁
/// 的入口。
pub(super) fn write_events_at_locked(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    generation: &str,
    start: u64,
    events: &[(String, String)],
    now_ms: u64,
    interaction_id: Option<&str>,
) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let mut records = events
        .iter()
        .enumerate()
        .map(|(offset, (event_type, payload_json))| SessionEventRecord {
            session_id: session_id.clone(),
            sequence: start.saturating_add(u64::try_from(offset).unwrap_or(0)),
            generation: generation.to_owned(),
            event_type: event_type.clone(),
            payload_json: payload_json.clone(),
            emitted_at_ms: now_ms,
        })
        .collect::<Vec<_>>();
    let origin_channel = interaction_channel(store, interaction_id)?;
    let mut runtime_records = records
        .iter()
        .map(|record| to_runtime_record(record, interaction_id, origin_channel.as_deref()))
        .collect::<Vec<_>>();
    // 本次事务把水位推进到了这一批的末号；CAS 回退要以它为比对值。
    let written = records.last().map_or(start, |record| record.sequence);
    // 序号已由调用方分配，落盘这一半与同会话其他写者的互斥由调用方持有的会话锁负责。
    write_failure::append_preallocated(store, session_id, now_ms, &mut runtime_records, written)?;
    // 失败重试可能按文件尾重排了序号：返回给调用方的记录必须与落盘一致。
    for (record, runtime) in records.iter_mut().zip(&runtime_records) {
        record.sequence = runtime.sequence;
    }
    // 重排会改掉分配时的序号：投影水位跟落盘的真实批首序号走。
    let projected_from = records.first().map_or(start, |record| record.sequence);
    let log_rewound = projected_from < start;
    apply_projections(
        store,
        session_id,
        projected_from,
        events,
        origin_channel.as_deref(),
        now_ms,
        log_rewound,
    );
    Ok(records)
}
/// 逐会话批量把已分配序号的事件写进事件面文件。
///
/// 供跨会话的隔离与恢复路径使用：这些路径一次产出少量事件，序号已在控制面事务里
/// 分配好。同一会话的连续记录合并成一次追加，避免每条一次 fsync。
///
/// 序号与文件尾冲突时这里会补偿水位并按文件尾重排后重试（见写入失败模块）：
/// 调用方手里的 `SessionEventRecord` 是重排前的那一份，日志才是序号权威。
pub(super) fn write_records_locked(
    store: &SqliteRuntimeStore,
    batch: &mut [SessionEventRecord],
    interaction_id: Option<&str>,
) -> Result<(), RuntimeStoreError> {
    let Some(first) = batch.first().map(|record| record.session_id.clone()) else {
        return Ok(());
    };
    let origin_channel = interaction_channel(store, interaction_id)?;
    let session_id = &first;
    let mut runtime_records = batch
        .iter()
        .map(|record| to_runtime_record(record, interaction_id, origin_channel.as_deref()))
        .collect::<Vec<_>>();
    let written = batch.last().map_or(0, |record| record.sequence);
    write_failure::append_preallocated(
        store,
        session_id,
        batch.first().map_or(0, |record| record.emitted_at_ms),
        &mut runtime_records,
        written,
    )?;
    /*
     * 失败重试会按文件尾重排序号：把落盘后的真实序号回写给调用方。
     *
     * 不回写的话，调用方手里仍是重排前的号，实时桥与界面据此下发的游标与日志不符。
     */
    for (record, runtime) in batch.iter_mut().zip(&runtime_records) {
        record.sequence = runtime.sequence;
    }
    Ok(())
}
/// 把本批事件交给投影队列：逐轮事实、会话累计指标与上下文快照。
///
/// 投影是可重建的派生数据，失败不阻断主流程；执行在进程内单线程 worker 里，写路径只投递
/// 拥有所有权的副本，见 `projection_worker`。上下文快照不走第二条写路径：这一处是它唯一
/// 的写入点。
///
/// `start_sequence` 是本批首条事件的序号，同时是本批在投影水位里的身份：同一批被重放
/// （重试、补投）时整批跳过，累加型投影因此不会翻倍。水位闸门在 worker 内判定，投递时
/// 不判定：投递时刻与执行时刻的水位可能不同。水位只在三个投影全部成功后推进；失败批次
/// 不推进，但后续成功的批次会把水位越过它，因此失败批的派生态要靠重建入口补齐。
/// 事件日志序号回退（重排把批首压到水位之下）时，重排处会先清水位再投递。
///
/// 调用方必须持有该会话的事件面写入锁：同一会话的投递顺序就是投影顺序。
/// 需要兜底时用 `rebuild_session_metrics` 整体重放。
pub(super) fn apply_projections(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    start_sequence: u64,
    events: &[(String, String)],
    origin_channel: Option<&str>,
    now_ms: u64,
    log_rewound: bool,
) {
    projection_worker::submit(
        store,
        session_id,
        start_sequence,
        events,
        origin_channel,
        now_ms,
        log_rewound,
    );
}

#[cfg(test)]
#[path = "event_log_repository_tests.rs"]
mod tests;
