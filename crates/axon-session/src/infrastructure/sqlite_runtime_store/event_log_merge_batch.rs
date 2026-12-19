//! 合并批的一次提交：一次控制面事务分配连续号段，一次事件面追加落盘。
//!
//! 由 [`super::merge`] 的领导线程调用，输入是「同一会话、同一 Host 代际」的一批请求。
//! 这里只负责把一批写下去，不负责排队、领导权与窗口：那些都在父模块里。
//!
//! 顺序与连续性由三段保证：
//! 1. 整批在**一次事务**里分配一段连续号（`start..=end`），批内请求按入队顺序切号段；
//! 2. 整批在**一次追加**里落盘，重排（`SequenceTailMismatch` 补偿）作用于整批，批内顺序不变；
//! 3. 落盘后按请求逐段回填真实序号，再各自投递投影，因此调用方拿到的序号与文件一致。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use axon_domain::{DaemonSessionId, InteractionId};
use axon_eventlog::RuntimeEventRecord;
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::super::super::helpers::{i64_value, storage};
use super::super::super::{SqliteRuntimeStore, with_busy_retry};
use super::super::{
    apply_projections, interaction_channel, projection_watermark, to_runtime_record, write_failure,
};
use super::{
    BATCHED_FLUSHES, FLUSHES, FRAMES_WRITTEN, IN_FLUSH, Job, MAX_BATCH_FRAMES, PENDING_FRAMES,
    SINGLE_FRAME_FLUSHES, Ticket,
};
use crate::domain::runtime::{DaemonHostRecord, SessionEventRecord};
use crate::ports::RuntimeStoreError;

/// 序号分配偏慢的观测阈值。
const SLOW_ALLOCATE_MS: u128 = 100;
/// 写门排队导致租约在续租线程两次唤醒之间刚好过期时，在提交事务内自愈续租的短窗口。
/// 正常续租线程随后仍会按完整 `lease_duration_ms` 续期；token 与 running 状态依旧强制校验。
const LEASE_SELF_HEAL_EXTEND_MS: u64 = 2_000;

/// 单测用：进程内成功提交的批（会话, 帧数）。
///
/// 只记测试构建，且按会话过滤，因此不受同进程其它用例的并发写入干扰：帧数分布就是
/// 「合并是否真的生效」的现场证据。
#[cfg(test)]
static TEST_BATCH_SIZES: std::sync::Mutex<Vec<(String, usize)>> = std::sync::Mutex::new(Vec::new());

/// 提交一批请求：按 Host 代际切片，每片一次事务加一次追加。
///
/// 切片以 Host 为单位：fencing 校验是「Host 代际」语义，不同代际的帧不能共用一次事务，
/// 否则一次 fence 失败会把另一代的合法帧一起拒掉。
pub(super) fn flush_batch(jobs: Vec<Job>) {
    let tickets: Vec<Arc<Ticket>> = jobs.iter().map(|job| Arc::clone(&job.ticket)).collect();
    // 合并写里再触发追加时必须就地提交：否则会入同一个队列并等自己，成为自锁。
    let was_in_flush = IN_FLUSH.with(|flag| flag.replace(true));
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        for bucket in split_by_host(jobs) {
            write_bucket(bucket);
        }
    }));
    IN_FLUSH.with(|flag| flag.set(was_in_flush));
    if outcome.is_err() {
        // 写路径 panic：等在票据上的调用方必须收到明确错误，不能永远阻塞。
        for ticket in tickets {
            ticket.publish(Err(RuntimeStoreError::Storage(
                "事件合并写入异常中断".to_owned(),
            )));
        }
    }
}

/// 按 Host 代际切片，保持片内入队顺序。
fn split_by_host(jobs: Vec<Job>) -> Vec<Vec<Job>> {
    let mut buckets: Vec<Vec<Job>> = Vec::new();
    let mut keys: Vec<(String, String)> = Vec::new();
    for job in jobs {
        let key = (
            job.host.host_id.as_str().to_owned(),
            job.host.generation.clone(),
        );
        match keys.iter().position(|known| *known == key) {
            Some(index) => buckets[index].push(job),
            None => {
                keys.push(key);
                buckets.push(vec![job]);
            }
        }
    }
    buckets
}

/// 一个 Host 代际下的一批请求：一次事务、一次追加、逐请求回填。
fn write_bucket(jobs: Vec<Job>) {
    let Some(first) = jobs.first() else {
        return;
    };
    let store = first.store.clone();
    let session_id = first.session_id.clone();
    let host = first.host.clone();
    let created_at_ms = first.now_ms;
    let frames: usize = jobs.iter().map(|job| job.events.len()).sum();
    if frames == 0 {
        for job in &jobs {
            job.ticket.publish(Ok(Vec::new()));
        }
        return;
    }
    /*
     * 分配序号与落盘仍在同一把会话锁内完成：领导线程持锁做完两步，其它写入口
     * （`write_events_at_locked` / `write_records_locked`）持同一把锁，因此不会出现
     * 「两个写者按相反顺序落盘、后落盘的一方撞上序号与文件尾不一致」的旧故障。
     */
    let write_lock = store.event_log_write_lock(&session_id);
    let write_guard = write_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    projection_watermark::detect_log_rewrite(&store, &session_id);

    // 阶段 1：一个控制面事务给整批帧分配连续序号。fence 与租约都按本批最晚的时刻校验。
    let checked_at_ms = jobs
        .iter()
        .map(|job| job.now_ms)
        .max()
        .unwrap_or(created_at_ms);
    let leases = distinct_leases(&jobs);
    /*
     * 只计事务本身的耗时。`with_busy_retry` 的退避睡眠（40ms、80ms）不属于事务，
     * 混进来会把「等锁重试」误报成「事务慢」，让这条指标无法归因。
     */
    let mut last_attempt_ms: Option<u128> = None;
    let allocated = with_busy_retry(|| {
        let started = Instant::now();
        let outcome = allocate(&store, &session_id, &host, frames, checked_at_ms, &leases);
        last_attempt_ms = Some(started.elapsed().as_millis());
        outcome
    });
    let (start, end) = match allocated {
        Ok(range) => range,
        Err(error) => {
            drop(write_guard);
            publish_error(&jobs, &error);
            return;
        }
    };
    let allocate_ms = last_attempt_ms.unwrap_or_default();
    if allocate_ms >= SLOW_ALLOCATE_MS {
        axon_logger::warning(&format!(
            "事件序号分配偏慢：session={} 帧数={frames} 请求数={} 事务耗时={allocate_ms}ms 排队帧数={}",
            session_id.as_str(),
            jobs.len(),
            PENDING_FRAMES.load(Ordering::Relaxed)
        ));
    }

    // 阶段 2：按请求切号段，构造事件面记录（重排前的分配号段要留一份，供投影水位判定）。
    let columns: Vec<Option<String>> = jobs
        .iter()
        .map(|job| job.interaction_column().map(str::to_owned))
        .collect();
    let channels = match origin_channels(&store, &columns) {
        Ok(channels) => channels,
        Err(error) => {
            drop(write_guard);
            publish_error(&jobs, &error);
            return;
        }
    };
    let mut records: Vec<Vec<SessionEventRecord>> = Vec::with_capacity(jobs.len());
    let mut allocated_starts: Vec<u64> = Vec::with_capacity(jobs.len());
    let mut cursor = start;
    for job in &jobs {
        allocated_starts.push(cursor);
        let mut batch = Vec::with_capacity(job.events.len());
        for (event_type, payload_json) in &job.events {
            batch.push(SessionEventRecord {
                session_id: session_id.clone(),
                sequence: cursor,
                generation: host.generation.clone(),
                event_type: event_type.clone(),
                payload_json: payload_json.clone(),
                emitted_at_ms: job.now_ms,
            });
            cursor = cursor.saturating_add(1);
        }
        records.push(batch);
    }
    let mut runtime_records: Vec<RuntimeEventRecord> = Vec::with_capacity(frames);
    for (index, batch) in records.iter().enumerate() {
        for record in batch {
            runtime_records.push(to_runtime_record(
                record,
                columns[index].as_deref(),
                channels[index].as_deref(),
            ));
        }
    }

    // 阶段 3：整批一次追加。失败按既有补偿逻辑回退水位，再由调用方决定重试。
    if let Err(error) = write_failure::append_preallocated(
        &store,
        &session_id,
        created_at_ms,
        &mut runtime_records,
        end,
    ) {
        drop(write_guard);
        publish_error(&jobs, &error);
        return;
    }

    // 阶段 4：回填落盘序号，逐请求投递投影并交回结果。
    record_write_batch();
    let mut offset = 0usize;
    for (index, job) in jobs.iter().enumerate() {
        let batch = &mut records[index];
        for record in batch.iter_mut() {
            if let Some(landed) = runtime_records.get(offset) {
                record.sequence = landed.sequence;
            }
            offset = offset.saturating_add(1);
        }
        let projected_from = batch
            .first()
            .map_or(allocated_starts[index], |record| record.sequence);
        /*
         * 落盘序号小于分配序号，说明文件尾被清空或按更短的尾重排过：水位停在旧的高序号上，
         * 闸门会把这一批以及之后每一批都当成已投影而整批跳过。标记随批投递，由 worker
         * 在执行前重置水位。
         */
        let log_rewound = projected_from < allocated_starts[index];
        apply_projections(
            &store,
            &session_id,
            projected_from,
            &job.events,
            channels[index].as_deref(),
            job.now_ms,
            log_rewound,
        );
        let landed = std::mem::take(batch);
        job.ticket.publish(Ok(landed));
    }
    FLUSHES.fetch_add(1, Ordering::Relaxed);
    FRAMES_WRITTEN.fetch_add(u64::try_from(frames).unwrap_or(u64::MAX), Ordering::Relaxed);
    if frames > 1 {
        BATCHED_FLUSHES.fetch_add(1, Ordering::Relaxed);
    } else {
        SINGLE_FRAME_FLUSHES.fetch_add(1, Ordering::Relaxed);
    }
    MAX_BATCH_FRAMES.fetch_max(u64::try_from(frames).unwrap_or(u64::MAX), Ordering::Relaxed);
    #[cfg(test)]
    TEST_BATCH_SIZES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((session_id.as_str().to_owned(), frames));
    drop(write_guard);
}

/// 记一次事件面提交：WAL 回写线程按这个计数判断攒够了没有。
fn record_write_batch() {
    super::super::super::record_write_batch();
}

/// 把同一个错误交给批里的每个调用方：错误不可克隆，逐调用方复制一份。
fn publish_error(jobs: &[Job], error: &RuntimeStoreError) {
    for job in jobs {
        job.ticket.publish(Err(duplicate_error(error)));
    }
}

/// 复制一份错误。
///
/// 用穷举 `match` 且不写通配：`RuntimeStoreError` 以后新增变体时这里会编译失败，强迫后来者
/// 明确新变体的复制语义，而不是悄悄降级成 `Storage` 把 `Fenced` 这类语义弄丢。
fn duplicate_error(error: &RuntimeStoreError) -> RuntimeStoreError {
    match error {
        RuntimeStoreError::InvalidId(detail) => RuntimeStoreError::InvalidId(detail.clone()),
        RuntimeStoreError::Storage(detail) => RuntimeStoreError::Storage(detail.clone()),
        RuntimeStoreError::Fenced => RuntimeStoreError::Fenced,
        RuntimeStoreError::NotFound(detail) => RuntimeStoreError::NotFound(detail.clone()),
        RuntimeStoreError::Conflict(detail) => RuntimeStoreError::Conflict(detail.clone()),
        RuntimeStoreError::DataIncompatible { expected, found } => {
            RuntimeStoreError::DataIncompatible {
                expected: *expected,
                found: *found,
            }
        }
    }
}

/// 本批需要校验的租约，按 Interaction 去重。
fn distinct_leases(jobs: &[Job]) -> Vec<(InteractionId, String)> {
    let mut leases: Vec<(InteractionId, String)> = Vec::new();
    for job in jobs {
        let Some((interaction_id, token)) = &job.lease else {
            continue;
        };
        if leases.iter().any(|(known, _)| known == interaction_id) {
            continue;
        }
        leases.push((interaction_id.clone(), token.clone()));
    }
    leases
}

/// 逐请求取来源渠道；同一个 Interaction 只查一次库。
fn origin_channels(
    store: &SqliteRuntimeStore,
    columns: &[Option<String>],
) -> Result<Vec<Option<String>>, RuntimeStoreError> {
    let mut known: Vec<(String, Option<String>)> = Vec::new();
    let mut channels = Vec::with_capacity(columns.len());
    for column in columns {
        let Some(column) = column else {
            channels.push(None);
            continue;
        };
        if let Some((_, cached)) = known.iter().find(|(known, _)| known == column) {
            channels.push(cached.clone());
            continue;
        }
        let value = interaction_channel(store, Some(column.as_str()))?;
        known.push((column.clone(), value.clone()));
        channels.push(value);
    }
    Ok(channels)
}

/// 在一个控制面事务里给整批帧分配连续序号并推进水位。
///
/// 单独成函数是为了让「一个完整事务」整体交给 [`with_busy_retry`]：重试必须从事务开头
/// 重来，否则水位这种单调计数会被推进两次。成功时返回本批的 `(start, end)`。
fn allocate(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    host: &DaemonHostRecord,
    frames: usize,
    checked_at_ms: u64,
    leases: &[(InteractionId, String)],
) -> Result<(u64, u64), RuntimeStoreError> {
    let mut connection = store.connection()?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    SqliteRuntimeStore::check_fence(&transaction, host, checked_at_ms)?;
    for (interaction_id, lease_token) in leases {
        let active = transaction
            .query_row(
                "SELECT 1 FROM work_items WHERE inbox_id=?1 AND status='running' \
                 AND lease_token=?2 AND lease_expires_at_ms>?3",
                params![
                    interaction_id.as_str(),
                    lease_token,
                    i64_value(checked_at_ms)?
                ],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(storage)?;
        if active.is_none() {
            // 租约仅因写门排队错过续租线程窗口时，token 仍匹配且行仍在 running：
            // 在同一事务内续一个短窗口自愈，避免把活着的轮次误判成 fencing 失效。
            // token 不匹配、行已不在 running 或已被别的 host 接管时依旧严格 Fenced。
            let renewed = transaction
                .execute(
                    "UPDATE work_items SET lease_expires_at_ms=?1,updated_at_ms=?2 \
                     WHERE inbox_id=?3 AND status='running' AND lease_token=?4",
                    params![
                        i64_value(checked_at_ms.saturating_add(LEASE_SELF_HEAL_EXTEND_MS))?,
                        i64_value(checked_at_ms)?,
                        interaction_id.as_str(),
                        lease_token
                    ],
                )
                .map_err(storage)?;
            if renewed != 1 {
                return Err(RuntimeStoreError::Fenced);
            }
        }
    }
    let previous: i64 = transaction
        .query_row(
            "SELECT last_event_sequence FROM sessions WHERE session_id=?1",
            params![session_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage)?
        .ok_or_else(|| RuntimeStoreError::NotFound(session_id.to_string()))?;
    let start = u64::try_from(previous)
        .map_err(|_| RuntimeStoreError::Storage("事件序号超出范围".to_owned()))?
        .checked_add(1)
        .ok_or_else(|| RuntimeStoreError::Storage("事件序号溢出".to_owned()))?;
    let count =
        u64::try_from(frames).map_err(|_| RuntimeStoreError::Storage("事件批次过大".to_owned()))?;
    let end = start
        .checked_add(count.saturating_sub(1))
        .ok_or_else(|| RuntimeStoreError::Storage("事件序号溢出".to_owned()))?;
    transaction
        .execute(
            "UPDATE sessions SET last_event_sequence=?1,last_activity_at_ms=?2,\
             owner_host_id=?3,owner_generation=?4 WHERE session_id=?5",
            params![
                i64_value(end)?,
                i64_value(checked_at_ms)?,
                host.host_id.as_str(),
                host.generation,
                session_id.as_str()
            ],
        )
        .map_err(storage)?;
    transaction.commit().map_err(storage)?;
    Ok((start, end))
}

/// 单测用：取某个会话成功提交的批帧数分布（按提交顺序）。
#[cfg(test)]
pub(super) fn batch_sizes_for_tests(session_id: &str) -> Vec<usize> {
    TEST_BATCH_SIZES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(session, _)| session == session_id)
        .map(|(_, frames)| *frames)
        .collect()
}
