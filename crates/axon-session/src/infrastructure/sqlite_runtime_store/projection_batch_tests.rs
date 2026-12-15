//! 投影切片落库的边界：单事务规模上界、事务数、水位位置与失败记账。
//!
//! 这些用例的价值在「可证伪」：每一条都直接对应一次现场故障的判据，不是常量复述。

use std::cell::RefCell;

use axon_domain::DaemonSessionId;

use super::super::super::projection_watermark;
use super::super::project_events;
use super::*;
use crate::ports::RuntimeStore as _;

/// 一个写事务的观测：规模与实测持锁时间。
#[derive(Debug, Clone, Copy)]
pub(super) struct WriteTxn {
    items: usize,
    bytes: usize,
    elapsed_ms: u128,
    watermark_advanced: bool,
}

thread_local! {
    /// 当前线程正在收集的观测；未开启时 `record` 直接丢弃。
    ///
    /// 用线程本地而不是全局：单测进程里多条用例并行投递投影，全局表会被别的用例污染。
    /// 单测构建下投影就在调用线程同步执行，采集因此是精确的。
    static RECORDING: RefCell<Option<Vec<WriteTxn>>> = const { RefCell::new(None) };
}

/// 开始在当前线程收集写事务观测。
pub(super) fn start() {
    RECORDING.with(|slot| *slot.borrow_mut() = Some(Vec::new()));
}

/// 结束收集并取回观测。
pub(super) fn finish() -> Vec<WriteTxn> {
    RECORDING.with(|slot| slot.borrow_mut().take().unwrap_or_default())
}

/// 记一次写事务观测；未开启收集时什么都不做。
pub(super) fn record(items: usize, bytes: usize, elapsed_ms: u128, watermark_advanced: bool) {
    RECORDING.with(|slot| {
        if let Some(records) = slot.borrow_mut().as_mut() {
            records.push(WriteTxn {
                items,
                bytes,
                elapsed_ms,
                watermark_advanced,
            });
        }
    });
}

fn fixture(name: &str) -> (SqliteRuntimeStore, DaemonSessionId) {
    let directory = axon_test_support::test_temp_path(name);
    let store = SqliteRuntimeStore::new(directory.join("runtime.sqlite3"));
    store.initialize().expect("初始化运行态库");
    let session_id = DaemonSessionId::new("session-projection-batch").expect("session id");
    store
        .create_session(&session_id, ".", 10)
        .expect("建立会话");
    (store, session_id)
}

/// 一批只有一条 `turn_metrics` 的事件，指标是累加量。
fn metrics_event(turn_id: &str, active_ms: u64) -> (String, String) {
    let metrics = TurnMetrics {
        turn_id: turn_id.to_owned(),
        active_ms,
        ..TurnMetrics::default()
    };
    (
        TURN_METRICS_EVENT.to_owned(),
        serde_json::to_string(&metrics).expect("序列化指标"),
    )
}

/// 一条不会产出任何派生行的流式帧：只用来撑大批的帧数。
fn streaming_event(index: usize) -> (String, String) {
    let payload = serde_json::json!({
        "kind": {"type": "textDelta", "payload": {"text": format!("第 {index} 帧")}},
        "recordedAtMs": 1_000 + index,
    });
    ("wire_event".to_owned(), payload.to_string())
}

/// 一条用量帧：上下文读数落库的唯一来源。
fn usage_event(current_context_tokens: u64) -> (String, String) {
    let payload = serde_json::json!({
        "kind": {
            "type": "usageUpdate",
            "payload": {
                "currentContextTokens": current_context_tokens,
                "contextWindow": 200_000,
            },
        },
        "recordedAtMs": 1_500,
    });
    ("wire_event".to_owned(), payload.to_string())
}

/// 一条启动时刻超出 SQLite INTEGER 范围的作业帧：用来构造切片中途失败。
fn overflowing_job_event() -> (String, String) {
    let payload = serde_json::json!({
        "jobId": "job-overflow",
        "kind": "shell",
        "owner": "session-projection-batch",
        "startedAtMs": u64::MAX,
    });
    ("job_started".to_owned(), payload.to_string())
}

/// 常规批（一次事件追加）必须仍然只有一个事务：拆批不得把提交次数放大。
#[test]
fn a_typical_batch_keeps_a_single_transaction() {
    let (store, session_id) = fixture("projection-batch-typical");
    let events = vec![
        metrics_event("turn-1", 800),
        streaming_event(1),
        streaming_event(2),
    ];

    tests::start();
    project_events(&store, &session_id, 1, &events, Some("desktop"), 10).expect("落库");
    let txns = tests::finish();

    assert_eq!(txns.len(), 1, "常规批只许一个事务，实际 {}", txns.len());
    assert!(txns[0].watermark_advanced, "唯一的事务必须同提交推进水位");
    assert_eq!(
        store
            .session_metrics(&session_id)
            .expect("读投影")
            .expect("投影必须存在")
            .turn_count,
        1
    );
}

/// 病态大批必须切成有界小事务，且水位只随最后一个事务提交。
#[test]
fn a_large_batch_is_split_into_bounded_transactions() {
    const ROWS: usize = 384;
    let (store, session_id) = fixture("projection-batch-split");
    let mut events = (0..ROWS)
        .map(|index| metrics_event(&format!("turn-{index}"), 10))
        .collect::<Vec<_>>();
    // 同批再掺入等量流式帧：帧也要计入单事务预算，否则「帧多行少」的批没有上界。
    events.extend((0..ROWS).map(streaming_event));
    // 这一批的载荷远小于一个字节预算，切片数只由行数与帧数决定：
    // 每条独立 `turn_metrics` 同时产出 1 行 `turn_activity` 与 1 行 `session_metrics` 写入。
    let expected = (ROWS * 2)
        .div_ceil(MAX_ROWS_PER_WRITE_TX)
        .max(events.len().div_ceil(MAX_FRAMES_PER_WRITE_TX));
    assert!(expected > 1, "构造的批必须真的触发切片，实际 {expected} 片");

    tests::start();
    project_events(&store, &session_id, 1, &events, None, 10).expect("落库");
    let txns = tests::finish();

    assert_eq!(
        txns.len(),
        expected,
        "切片数必须由预算算出来，实际 {} 片",
        txns.len()
    );
    assert!(
        txns.iter()
            .all(|txn| txn.items <= MAX_ROWS_PER_WRITE_TX + MAX_FRAMES_PER_WRITE_TX),
        "单事务处理的项数必须在上界内"
    );
    assert!(
        txns.iter().all(|txn| txn.bytes <= MAX_BYTES_PER_WRITE_TX),
        "单事务载荷必须在上界内"
    );
    assert_eq!(
        txns.iter().filter(|txn| txn.watermark_advanced).count(),
        1,
        "水位只许在一个事务里推进"
    );
    assert!(
        txns.last().is_some_and(|txn| txn.watermark_advanced),
        "水位必须随最后一个事务提交，否则「水位到齐」不再等于「全部落库」"
    );
    assert_eq!(
        store
            .session_metrics(&session_id)
            .expect("读投影")
            .expect("投影必须存在")
            .turn_count,
        u64::try_from(ROWS).expect("行数"),
        "切片不得丢行也不得重复累加"
    );
}

/// 切片中途失败：整批算失败、水位不动，已提交的前几片留在库里等重建兜底。
#[test]
fn a_failing_slice_keeps_the_watermark_behind() {
    const ROWS: usize = 300;
    let (store, session_id) = fixture("projection-batch-failure");
    let mut events = (0..ROWS)
        .map(|index| metrics_event(&format!("turn-{index}"), 10))
        .collect::<Vec<_>>();
    // 作业帧排在最后：它落在最后一个切片，正好验证「最后一片失败则水位不推」。
    events.push(overflowing_job_event());
    // 每条独立 `turn_metrics` 同时产出 1 行 `turn_activity` 与 1 行 `session_metrics` 写入。
    let expected = (ROWS * 2)
        .div_ceil(MAX_ROWS_PER_WRITE_TX)
        .max(events.len().div_ceil(MAX_FRAMES_PER_WRITE_TX));
    assert!(expected > 1, "构造的批必须真的触发切片");

    tests::start();
    let outcome = project_events(&store, &session_id, 1, &events, None, 10);
    let txns = tests::finish();

    assert!(outcome.is_err(), "切片失败必须如实上报，不得吞掉");
    assert_eq!(
        projection_watermark::watermark(&store, &session_id),
        None,
        "失败批不得推进水位，否则读侧不再回源、这一批永久丢投影"
    );
    assert!(
        txns.iter().all(|txn| !txn.watermark_advanced),
        "失败批里不许有任何事务推进水位"
    );
    assert_eq!(txns.len(), expected - 1, "只有最后一片失败，前面的都已提交");
    let applied = store
        .session_metrics(&session_id)
        .expect("读投影")
        .expect("前几片的投影必须已提交");
    assert_eq!(
        applied.turn_count,
        ROWS as u64 - ROWS as u64 / expected as u64,
        "已提交的切片保留、失败切片之前的行都在"
    );
}

/// 切片之后上下文读数仍取「整批最后一次可用读数」：读数落在前一片时不得丢。
#[test]
fn a_split_batch_keeps_the_last_context_reading() {
    const ROWS: usize = 300;
    let (store, session_id) = fixture("projection-batch-snapshot");
    let mut events = vec![usage_event(12_345)];
    events.extend((0..ROWS).map(|index| metrics_event(&format!("turn-{index}"), 10)));
    assert!(
        ROWS.div_ceil(MAX_ROWS_PER_WRITE_TX) > 1,
        "构造的批必须真的触发切片"
    );

    project_events(&store, &session_id, 1, &events, None, 10).expect("落库");

    let snapshot = store
        .context_snapshot(&session_id)
        .expect("读快照")
        .expect("读数必须落到投影");
    assert_eq!(
        snapshot.current_context_tokens,
        Some(12_345),
        "读数落在前一片时，后面的空窗口不得把它抹掉"
    );
}

/// 切片把单事务持锁窗口压下去：同一批行，整批一次事务与切片落库的实测对比。
#[test]
fn the_lock_window_shrinks_compared_with_one_big_transaction() {
    const ROWS: usize = 2_048;
    let (store, session_id) = fixture("projection-batch-lock-window");
    let metrics = (0..ROWS)
        .map(|index| TurnMetrics {
            turn_id: format!("turn-{index}"),
            active_ms: 10,
            ..TurnMetrics::default()
        })
        .collect::<Vec<_>>();

    // 改前形状：同样的行全部落在一次 IMMEDIATE 事务里，写锁被整批占住。
    let mut connection = store.connection().expect("取连接");
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("开事务");
    let baseline_started = std::time::Instant::now();
    for row in &metrics {
        apply_turn_metrics_in(&transaction, &session_id, row, None, 10).expect("写指标");
    }
    let baseline_ms = baseline_started.elapsed().as_millis();
    transaction.commit().expect("提交基线");

    // 改后形状：同一批走提交入口，由预算决定切片。
    let events = (0..ROWS)
        .map(|index| metrics_event(&format!("turn-{index}"), 10))
        .collect::<Vec<_>>();
    tests::start();
    project_events(&store, &session_id, 1, &events, None, 20).expect("切片落库");
    let txns = tests::finish();
    let mut elapsed = txns.iter().map(|txn| txn.elapsed_ms).collect::<Vec<_>>();
    elapsed.sort_unstable();
    let sliced_median_ms = elapsed[elapsed.len() / 2];
    let sliced_max_ms = elapsed.last().copied().unwrap_or(0);

    println!(
        "持锁对比：整批一次事务={baseline_ms}ms；切片={} 片，单片最小={}ms 中位={sliced_median_ms}ms \
         最大={sliced_max_ms}ms，切片合计={}ms",
        txns.len(),
        elapsed.first().copied().unwrap_or(0),
        elapsed.iter().sum::<u128>()
    );
    // 结构不变量：预算切分必须真的切出多片，且每片不超预算（与墙钟无关，可证伪）。
    assert!(txns.len() > 1, "构造的批必须真的触发切片");
    assert!(
        txns.iter()
            .all(|txn| txn.items <= MAX_ROWS_PER_WRITE_TX + MAX_FRAMES_PER_WRITE_TX),
        "单切片项数不得超出预算"
    );
    // 持锁窗口用中位数比较：共享 runner 上单点毛刺（fsync、调度、杀毒扫描）会把最大值拉爆，
    // 而「切片把单次持锁压下去」是分布性质，中位数才是它的正确度量。
    assert!(
        sliced_median_ms <= baseline_ms,
        "切片后的中位持锁不得高于整批一次事务（中位 {sliced_median_ms}ms 对整批 {baseline_ms}ms；全部切片={elapsed:?}）"
    );
    assert_eq!(
        store
            .session_metrics(&session_id)
            .expect("读投影")
            .expect("投影必须存在")
            .turn_count,
        (ROWS as u64) * 2,
        "基线与切片各写一遍，累计必须是两倍"
    );
}

/// 预算切分本身：覆盖不重不漏，尾部空切片不产生事务。
#[test]
fn slices_cover_every_item_exactly_once() {
    assert_eq!(steps_needed(0, 0, 0), 0, "空批不产生数据事务");
    assert_eq!(steps_needed(1, 1, 1), 1, "常规批一片");
    assert_eq!(
        steps_needed(MAX_ROWS_PER_WRITE_TX + 1, 0, 0),
        2,
        "行数超一个预算即切两片"
    );
    assert_eq!(
        steps_needed(0, MAX_FRAMES_PER_WRITE_TX + 1, 0),
        2,
        "帧数超一个预算即切两片"
    );
    assert_eq!(
        steps_needed(0, 0, MAX_BYTES_PER_WRITE_TX + 1),
        2,
        "字节超一个预算即切两片"
    );

    let ranges = split_evenly(5, 3);
    assert_eq!(
        ranges,
        vec![0..1, 1..3, 3..5],
        "各段相差不超过一项且首尾相接"
    );
    assert_eq!(
        split_evenly(2, 3),
        vec![0..0, 0..1, 1..2],
        "项数少于切片数时前面的段为空，不得越界"
    );
}
