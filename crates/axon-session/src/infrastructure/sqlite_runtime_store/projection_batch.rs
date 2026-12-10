//! 投影批的两段式落库：先在事务外解码，再按预算切成小事务写。
//!
//! 为什么拆：投影 worker 与事件写入共用 `control.sqlite3`，单批投影一旦长跑就把整库写锁
//! 占住，续租、序号分配与 Interaction 存储只能在 2 秒 `busy_timeout` 里排队失败
//! （2026-12-02 现场：单批投影最长 19905ms，当天 36 次 `database is locked`）。
//!
//! 拆成两段：
//!
//! 1. **解码段**（不持任何写事务）：整批帧的遍历、逐轮事实的解析与缺工具名时的事件日志
//!    回扫、指标帧的 `serde_json` 解析都在这里做完，写事务里只剩「已解码行的一次 upsert」；
//! 2. **落库段**（有界小事务）：切片数由三个预算里最紧的一个决定，不是相加，因此常规批
//!    （一次事件追加，派生行数 0 至 2）仍然只有一个切片、一个事务，事务数与写入语句数都
//!    与拆批前完全一致；只有病态大批判才切片。
//!
//! 水位只在**最后一个**事务里推进，这是拆批的正确性前提：水位一旦到齐，就必然意味着全部
//! 派生行都已提交，读侧的「落后即回源」判定与幂等闸门因此不需要第二套口径。任一切片失败
//! 即整批返回失败、水位不推进，前面已提交的切片留在库里，由重建入口兜底（重建先清派生表
//! 再整体重放，部分提交不会变成重复累加）。
//!
//! 顺序不变：单 worker 的先进先出与 `run_lock` 串行化都没有动，每个切片按批内原始顺序
//! 提交，同一类投影的内部先后关系与拆批前完全一致。

use std::ops::Range;

use axon_domain::DaemonSessionId;
use axon_eventlog::TurnMetrics;

use super::super::super::{
    SqliteRuntimeStore,
    context_snapshot_projection::project_context_snapshot_in,
    helpers::storage,
    session_facts_projection::project_session_facts_in,
    session_metrics_repository::apply_turn_metrics_in,
    turn_activity_projection::{prepare_turn_activities, write_turn_activities},
    turn_activity_repository::TurnActivity,
};
use super::super::projection_watermark;
use crate::ports::RuntimeStoreError;

/// 单个写事务最多落的派生行数。
///
/// 依据：一条派生行是一次主键 upsert（逐轮事实、会话累计指标、计划快照、作业清单），
/// 实测单行 0.02 至 0.2ms（见 `projection_batch_tests` 里对 384 轮的切片实测），256 行
/// 约合 5 至 51ms，仍在「单事务持锁 < 100ms」的目标之内，留 2 倍余量。
///
/// 为什么不再往下切：切片数与提交次数成反比。256 行已经能让病态大批判的单事务持锁时间
/// 降一到两个数量级，再切小只会把一次大批换成上百个无收益提交。常规批（一次事件追加，
/// 派生行数 0 至 2）根本不到这个上限，事务数与拆批前完全一致。
const MAX_ROWS_PER_WRITE_TX: usize = 256;

/// 单个写事务最多跨多少帧。
///
/// 依据：会话级事实与上下文读数按帧窗口落库，事务内要对窗口内每一帧做一次事件类型判定
/// 与载荷子串扫描，命中候选才解析。512 帧按每帧 1 KiB 估算约 512 KiB 扫描，毫秒以下；
/// 即使整窗都是计划帧，512 次「解析加一行 upsert」也在单事务预算内。
///
/// 取 512 是为了让现实批不切片：重建入口按 256 帧一片重放（`REBUILD_BATCH_RECORDS`），
/// 一次合并落盘的流式帧也远小于这个数，因此常规批不会因为帧数多出一个空事务。
const MAX_FRAMES_PER_WRITE_TX: usize = 512;

/// 单个写事务最多承载的载荷字节数（1 MiB）。
///
/// 前面两个预算管不住载荷：逐轮事实的答案正文与读数 JSON、计划载荷、单帧正文都可能上千
/// 字节，满额时最坏是数十 MiB。按字节再切一道，单事务要搬的内容因此也有上界；每一帧的
/// 扫描成本正比于字节，所以帧窗口也受这一条约束。
///
/// 单项自身超预算时（一行几十 MiB 的异常正文）该切片必然超预算：单行只能整行提交，
/// 这一点由原子性决定，不是切分能解决的。
const MAX_BYTES_PER_WRITE_TX: usize = 1024 * 1024;

/// 会话累计指标一行的载荷估算（字节）。
///
/// 该表每行是定长计数器加两张 16 桶直方图，与事件载荷大小无关；估算值只喂字节预算，
/// 偏大偏小都不改变正确性（行数与帧数预算才是主约束）。
const METRICS_ROW_BYTES: usize = 512;

/// 单个写事务持锁偏慢的告警阈值（毫秒）。
///
/// 与 worker 的「单批投影偏慢」同档：那一档看整批，这一档看单次持锁。拆批是否真的把
/// 锁窗口压下去，靠它在线上可查。
const SLOW_WRITE_TX_MS: u128 = 100;

/// 单轮指标的事件类型。
const TURN_METRICS_EVENT: &str = "turn_metrics";

/// 落库段的共享上下文：一批的身份、原始帧与落库时刻。
struct WriteContext<'a> {
    store: &'a SqliteRuntimeStore,
    session_id: &'a DaemonSessionId,
    /// 整批原始帧：会话级事实与上下文读数按帧窗口落库。
    events: &'a [(String, String)],
    origin_channel: Option<&'a str>,
    now_ms: u64,
    /// 本批水位终点：最后一个事务把它推进到这里。
    batch_end: u64,
}

/// 一批已解码、待落库的派生写入。
///
/// 解码段产出它，落库段只读它：事务里不再有整批帧的遍历，也没有指标帧的 `serde_json`。
struct PreparedBatch {
    activities: Vec<TurnActivity>,
    metrics: Vec<TurnMetrics>,
}

/// 一个写事务要落的内容：两类派生行各自一段，外加一段连续帧窗口。
///
/// 帧窗口同时承载会话级事实与上下文读数：这两项都由帧驱动，按窗口落库既能在事务内用
/// 有界的帧数完成判定，又不必为它们各自再开一个事务。
struct WriteStep {
    activities: Range<usize>,
    metrics: Range<usize>,
    frames: Range<usize>,
}

impl WriteStep {
    /// 这一步是否什么都不用写。
    fn is_empty(&self) -> bool {
        self.activities.is_empty() && self.metrics.is_empty() && self.frames.is_empty()
    }
}

/// 一批投影的完整落库：解码在前，切片写入在后。
pub(super) fn apply(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    start_sequence: u64,
    events: &[(String, String)],
    origin_channel: Option<&str>,
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    let prepared = prepare(store, session_id, start_sequence, events, now_ms)?;
    let context = WriteContext {
        store,
        session_id,
        events,
        origin_channel,
        now_ms,
        /*
         * 水位记「已投影到的最后一条序号」：一批事件是连续序号的一段，记末尾才能让
         * 「是否落后」判定精确到批。空批退化成批首序号，与拆批前一致。
         */
        batch_end: start_sequence
            .saturating_add(u64::try_from(events.len().saturating_sub(1)).unwrap_or(0)),
    };
    let steps = plan_steps(&prepared, events);
    write_steps(&prepared, start_sequence, &steps, &context)
}

/// 解码段：把整批帧读成「待落库的行」，不碰任何写事务。
///
/// 逐轮事实的准备（解析、缺工具名时的日志回扫）本来就在事务外，这里继续沿用同一实现；
/// 指标帧的解析也提前到这里，写事务里因此不再有 `serde_json`。
fn prepare(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    start_sequence: u64,
    events: &[(String, String)],
    now_ms: u64,
) -> Result<PreparedBatch, RuntimeStoreError> {
    let activities = prepare_turn_activities(store, session_id, start_sequence, events, now_ms)?;
    let mut metrics = Vec::new();
    for (event_type, payload_json) in events {
        if event_type != TURN_METRICS_EVENT {
            continue;
        }
        // 解析不了的指标帧照旧跳过：这不是失败，只是这一帧没有可投影的读数。
        if let Ok(parsed) = serde_json::from_str::<TurnMetrics>(payload_json) {
            metrics.push(parsed);
        }
    }
    Ok(PreparedBatch {
        activities,
        metrics,
    })
}

/// 把落库内容切成切片：帧、逐轮事实、会话指标三个维度各自均分。
///
/// 切片数取三个预算里最紧的那一个，而不是把各维度的切片数相加：事务数由「最需要切的那
/// 一类」决定。常规批三项都只有一段，因此仍然只有一个事务，提交次数与拆批前一致。
fn plan_steps(prepared: &PreparedBatch, events: &[(String, String)]) -> Vec<WriteStep> {
    let rows = prepared
        .activities
        .len()
        .saturating_add(prepared.metrics.len());
    let row_bytes = prepared
        .activities
        .iter()
        .map(activity_bytes)
        .sum::<usize>()
        .saturating_add(prepared.metrics.len().saturating_mul(METRICS_ROW_BYTES));
    let frame_bytes = events
        .iter()
        .map(|(event_type, payload)| event_type.len().saturating_add(payload.len()))
        .sum::<usize>();
    let steps = steps_needed(rows, events.len(), row_bytes.saturating_add(frame_bytes));
    if steps == 0 {
        return Vec::new();
    }
    let activity_ranges = split_evenly(prepared.activities.len(), steps);
    let metric_ranges = split_evenly(prepared.metrics.len(), steps);
    let frame_ranges = split_evenly(events.len(), steps);
    let mut planned = Vec::with_capacity(steps);
    for index in 0..steps {
        planned.push(WriteStep {
            activities: activity_ranges[index].clone(),
            metrics: metric_ranges[index].clone(),
            frames: frame_ranges[index].clone(),
        });
    }
    // 尾部空切片不提交：它只会多一次「空事务加水位」的提交开销。
    while planned.last().is_some_and(WriteStep::is_empty) {
        planned.pop();
    }
    planned
}

/// 一批内容需要几个切片：由行数、帧数、字节三个预算里最紧的一个决定。
///
/// 没有内容时返回 0：调用方据此只提交一次水位，不为空批开数据事务。
fn steps_needed(rows: usize, frames: usize, bytes: usize) -> usize {
    if rows == 0 && frames == 0 && bytes == 0 {
        return 0;
    }
    rows.div_ceil(MAX_ROWS_PER_WRITE_TX)
        .max(frames.div_ceil(MAX_FRAMES_PER_WRITE_TX))
        .max(bytes.div_ceil(MAX_BYTES_PER_WRITE_TX))
        .max(1)
}

/// 把 `items` 项均分成 `steps` 段：各段长度相差不超过一项，且合起来正好覆盖全部下标。
fn split_evenly(items: usize, steps: usize) -> Vec<Range<usize>> {
    (0..steps)
        .map(|index| items.saturating_mul(index) / steps..items.saturating_mul(index + 1) / steps)
        .collect()
}

/// 一片逐轮事实的载荷估算：答案正文、工具名与读数 JSON。
fn activity_bytes(activity: &TurnActivity) -> usize {
    activity.answer_text.as_ref().map_or(0, String::len)
        + activity.metrics_json.as_ref().map_or(0, String::len)
        + activity.tool_names.iter().map(String::len).sum::<usize>()
}

/// 按切片逐个提交；最后一个事务同提交推进水位。
fn write_steps(
    prepared: &PreparedBatch,
    start_sequence: u64,
    steps: &[WriteStep],
    context: &WriteContext<'_>,
) -> Result<(), RuntimeStoreError> {
    let Some((last, head)) = steps.split_last() else {
        /*
         * 整批没有派生行（纯流式帧，例如只带正文增量的批）：仍要提交一次水位，否则闸门
         * 认不出这一批已处理，后面的批会撞上重复投影。事务里只有一条水位 upsert。
         */
        return commit_slice(prepared, start_sequence, None, context, true);
    };
    for step in head {
        commit_slice(prepared, start_sequence, Some(step), context, false)?;
    }
    commit_slice(prepared, start_sequence, Some(last), context, true)
}

/// 提交一个切片；`advance_watermark` 为真时在同一个事务里推进水位。
///
/// 计时从拿到写锁之后开始：这一段才是别的写者被挡住的时间，锁等待不算在内。
fn commit_slice(
    prepared: &PreparedBatch,
    start_sequence: u64,
    step: Option<&WriteStep>,
    context: &WriteContext<'_>,
    advance_watermark: bool,
) -> Result<(), RuntimeStoreError> {
    let mut connection = context.store.connection()?;
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(storage)?;
    let started = std::time::Instant::now();
    let (items, bytes) = match step {
        Some(step) => apply_step(&transaction, prepared, step, start_sequence, context)?,
        None => (0, 0),
    };
    if advance_watermark {
        projection_watermark::advance_in(
            &transaction,
            context.store,
            context.session_id,
            context.batch_end,
            context.now_ms,
        )?;
    }
    transaction.commit().map_err(storage)?;
    report_lock_hold(
        items,
        bytes,
        started.elapsed().as_millis(),
        advance_watermark,
    );
    Ok(())
}

/// 在既有事务里落一个切片，返回本次处理了多少项、多少字节载荷。
fn apply_step(
    connection: &rusqlite::Connection,
    prepared: &PreparedBatch,
    step: &WriteStep,
    start_sequence: u64,
    context: &WriteContext<'_>,
) -> Result<(usize, usize), RuntimeStoreError> {
    let mut items = 0usize;
    let mut bytes = 0usize;
    let activities = &prepared.activities[step.activities.clone()];
    if !activities.is_empty() {
        write_turn_activities(connection, activities, context.now_ms)?;
        items = items.saturating_add(activities.len());
        bytes = bytes.saturating_add(activities.iter().map(activity_bytes).sum::<usize>());
    }
    let metrics = &prepared.metrics[step.metrics.clone()];
    for row in metrics {
        apply_turn_metrics_in(
            connection,
            context.session_id,
            row,
            context.origin_channel,
            context.now_ms,
        )?;
    }
    items = items.saturating_add(metrics.len());
    bytes = bytes.saturating_add(metrics.len().saturating_mul(METRICS_ROW_BYTES));
    let frames = &context.events[step.frames.clone()];
    if !frames.is_empty() {
        /*
         * 会话级事实按帧窗口落库：窗口内的帧数与载荷都有上界，事务内的候选判定因此有界。
         * 哪些帧真的落行由 `session_facts_projection` 判定，这里不预筛，避免在第二个
         * 地方维护一份事件类型与载荷标记的口径。
         */
        let window_start =
            start_sequence.saturating_add(u64::try_from(step.frames.start).unwrap_or(0));
        project_session_facts_in(
            connection,
            context.session_id.as_str(),
            window_start,
            frames,
            context.now_ms,
        )?;
        /*
         * 上下文读数同窗口落库：读数取「窗口里最后一次可用读数」，窗口按序提交，最后一个
         * 读到读数的那一窗写进去的值就是整批的最后一次读数，与整批一次写入等价。
         */
        project_context_snapshot_in(connection, context.session_id, frames, context.now_ms)?;
        items = items.saturating_add(frames.len());
        bytes = bytes.saturating_add(
            frames
                .iter()
                .map(|(event_type, payload)| event_type.len().saturating_add(payload.len()))
                .sum::<usize>(),
        );
    }
    Ok((items, bytes))
}

/// 单事务持锁偏慢时留痕；单测另外把每次规模与耗时收走，用于证明上界。
fn report_lock_hold(items: usize, bytes: usize, elapsed_ms: u128, watermark_advanced: bool) {
    if elapsed_ms >= SLOW_WRITE_TX_MS {
        axon_logger::warning(&format!(
            "投影写事务持锁偏慢（上界 {}ms）：项数={items} 载荷={bytes}B 耗时={elapsed_ms}ms \
             水位推进={watermark_advanced}",
            SLOW_WRITE_TX_MS
        ));
    }
    #[cfg(test)]
    tests::record(items, bytes, elapsed_ms, watermark_advanced);
}

#[cfg(test)]
#[path = "projection_batch_tests.rs"]
mod tests;
