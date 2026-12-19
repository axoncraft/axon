//! 多会话吞吐压测（B0/B1/B2/B4），在真实 DaemonHost + SQLite 上替换 Provider 执行。
//!
//! 触发：`cargo test -p axon-daemon --release --lib daemon_host_throughput -- --ignored --nocapture`
//! 环境变量：
//! - `AXON_BENCH_CONCURRENCIES`：逗号分隔并发档，默认 `1,4,16,64,256,512`
//! - `AXON_BENCH_TURNS`：每档 turn 总数，默认 `1000`
//! - `AXON_BENCH_FRAMES`：每 turn 生成事件数，默认 `20`
//! - `AXON_BENCH_DELAY_MS`：Stub 执行器固定延迟，默认 `0`
//! - `AXON_BENCH_OUTPUT`：JSONL 落盘路径；设置后每档追加一行原始指标

use super::*;
use axon_session::SessionQueryService;
use axon_session::ports::EventLogStore;
use axon_session_runtime::model::TURN_COMPLETED_EVENT;
use axon_session_runtime::{RuntimeEvent, TurnEventSink, TurnExecutionError, TurnExecutionOutcome};
use std::{
    fs::OpenOptions,
    io::Write,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const BENCH_CONCURRENCIES_ENV: &str = "AXON_BENCH_CONCURRENCIES";
const BENCH_TURNS_ENV: &str = "AXON_BENCH_TURNS";
const BENCH_TURNS_PER_SESSION_ENV: &str = "AXON_BENCH_TURNS_PER_SESSION";
const BENCH_FRAMES_ENV: &str = "AXON_BENCH_FRAMES";
const BENCH_DELAY_MS_ENV: &str = "AXON_BENCH_DELAY_MS";
const BENCH_OUTPUT_ENV: &str = "AXON_BENCH_OUTPUT";
const BENCH_READ_SESSIONS_ENV: &str = "AXON_BENCH_READ_SESSIONS";
const BENCH_READ_TURNS_ENV: &str = "AXON_BENCH_READ_TURNS";
const DEFAULT_CONCURRENCIES: &[usize] = &[1, 4, 16, 64, 256, 512];
const READ_PROBE_INTERVAL: Duration = Duration::from_millis(10);
/// 与 `DaemonHost::new` 的 action lease 保持一致；重排前必须等它过期。
const ACTION_LEASE_MS: u64 = 2_000;
const MAX_STALE_REQUEUE_CALLS: u32 = 12;
/// 事件面每轮除执行器的 `frames + TURN_COMPLETED` 外，还有入站 `user_message`
/// 与收口 `turn_metrics` 两条派生事件，故回放步长为 `frames + 3`。
fn replay_events_per_turn(frames: usize) -> usize {
    frames.saturating_add(3)
}

#[derive(Default)]
struct BenchStats {
    turns: AtomicU64,
    events: AtomicU64,
    locked: AtomicU64,
    requeued: AtomicU64,
    history_integrity_errors: AtomicU64,
    turn_latencies: Mutex<Vec<Duration>>,
    tick_latencies: Mutex<Vec<Duration>>,
    read_latencies: Mutex<Vec<Duration>>,
    history_latencies: Mutex<Vec<Duration>>,
    errors: Mutex<Vec<String>>,
}

#[derive(Clone)]
struct StubTurnExecutor {
    frames: usize,
    delay_ms: u64,
    stats: Arc<BenchStats>,
}

impl StubTurnExecutor {
    fn outcome(&self, request: &ActionExecutionRequest) -> TurnExecutionOutcome {
        let started = Instant::now();
        if self.delay_ms > 0 {
            thread::sleep(Duration::from_millis(self.delay_ms));
        }
        let action_id = request.action.action_id.to_string();
        let mut events = Vec::with_capacity(self.frames + 1);
        for index in 0..self.frames {
            events.push(RuntimeEvent {
                event_type: "bench.frame".to_owned(),
                payload_json: serde_json::json!({
                    "index": index,
                    "action": action_id,
                })
                .to_string(),
            });
        }
        events.push(RuntimeEvent {
            event_type: TURN_COMPLETED_EVENT.to_owned(),
            payload_json: serde_json::json!({ "response": "bench" }).to_string(),
        });
        self.stats.turns.fetch_add(1, Ordering::Relaxed);
        self.stats
            .events
            .fetch_add((self.frames + 1) as u64, Ordering::Relaxed);
        self.stats
            .turn_latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(started.elapsed());
        TurnExecutionOutcome {
            events,
            next_execution: None,
            checkpoint: CheckpointTelemetry::default(),
        }
    }
}

impl TurnExecutor for StubTurnExecutor {
    fn execute(
        &self,
        request: ActionExecutionRequest,
    ) -> Result<TurnExecutionOutcome, TurnExecutionError> {
        Ok(self.outcome(&request))
    }

    fn execute_streaming(
        &self,
        request: ActionExecutionRequest,
        _sink: Option<&dyn TurnEventSink>,
    ) -> Result<TurnExecutionOutcome, TurnExecutionError> {
        Ok(self.outcome(&request))
    }
}

#[derive(Clone)]
struct BenchPublisher;

/// 压测使用真实墙钟：写锁失败后的租约必须能随真实时间过期恢复，
/// 固定时钟会让未结算的 work_item 永久卡在 active 状态并让后续领取返回 0。
#[derive(Clone, Copy)]
struct BenchClock;

impl BenchClock {
    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }
}

impl RuntimeClock for BenchClock {
    fn now_ms(&self) -> u64 {
        BenchClock::now_ms()
    }
}

impl EventPublisher for BenchPublisher {
    fn publish(&self, _event: &SessionEventRecord, _cursor: &ConsumerCursor) -> Result<(), String> {
        Ok(())
    }
}

/// CI 容量守卫：16 并发 + 写中读必须零锁冲突、零重排且全量收敛。
#[test]
fn single_writer_capacity_guard() {
    let report = run_throughput_case("capacity_guard", 16, 160, 1, 4, 0, true);
    assert_eq!(report["converged"], true, "容量守卫必须收敛: {report}");
    assert_eq!(
        report["database_is_locked"], 0,
        "不得出现写锁冲突: {report}"
    );
    assert_eq!(report["requeued_stale"], 0, "不得出现运行期重排: {report}");
    assert_eq!(report["settled_turns"], 160, "不得丢失 turn: {report}");
}

#[test]
#[ignore = "多会话吞吐压测，用 cargo test --release -- --ignored 显式触发"]
fn multisession_throughput_matrix() {
    let concurrencies = env_usize_list(BENCH_CONCURRENCIES_ENV, DEFAULT_CONCURRENCIES);
    let turns = env_usize(BENCH_TURNS_ENV, 1000);
    let turns_per_session = env_usize(BENCH_TURNS_PER_SESSION_ENV, 1);
    let frames = env_usize(BENCH_FRAMES_ENV, 20);
    let delay_ms = env_u64(BENCH_DELAY_MS_ENV, 0);
    let output = std::env::var(BENCH_OUTPUT_ENV).ok();
    assert!(turns > 0, "turn 总数必须大于 0");

    let mut baseline: Option<(f64, f64)> = None;
    for concurrency in concurrencies {
        let report = run_throughput_case(
            "B1_burst",
            concurrency,
            turns,
            turns_per_session,
            frames,
            delay_ms,
            false,
        );
        let line = report.to_string();
        println!("{line}");
        append_report(output.as_deref(), &line);
        if baseline.is_none() {
            baseline = Some((
                report["turns_per_s"].as_f64().unwrap_or_default(),
                report["turn_p95_ms"].as_f64().unwrap_or_default(),
            ));
        }
    }

    // 持续写中读：64 会话、每会话 5 turn，同时并发查询会话列表与运行健康。
    let read_sessions = env_usize(BENCH_READ_SESSIONS_ENV, 64);
    let read_turns = env_usize(BENCH_READ_TURNS_ENV, 5);
    let report = run_throughput_case(
        "B4_read_while_write",
        read_sessions,
        read_sessions * read_turns,
        read_turns,
        frames,
        delay_ms,
        true,
    );
    let line = report.to_string();
    println!("{line}");
    append_report(output.as_deref(), &line);

    if let Some((base_tps, base_p95)) = baseline {
        println!("summary baseline_turns_per_s={base_tps:.2} baseline_p95_ms={base_p95:.2}");
    }
}

fn run_throughput_case(
    case: &str,
    concurrency: usize,
    total_turns: usize,
    turns_per_session: usize,
    frames: usize,
    delay_ms: u64,
    read_probe: bool,
) -> serde_json::Value {
    assert!(concurrency > 0 && total_turns > 0 && turns_per_session > 0);
    let sessions = total_turns.div_ceil(turns_per_session);
    let directory = axon_test_support::test_temp_dir();
    let store = SqliteRuntimeStore::new(directory.path().join(CAPACITY_DB_FILE_NAME));
    store.initialize().expect("初始化吞吐库");
    let scope = register_capacity_workspace(&store, directory.path());

    let seed_started = Instant::now();
    for session_index in 0..sessions {
        let session_id =
            DaemonSessionId::new(format!("bench-session-{session_index}")).expect("Session ID");
        store
            .create_session(&session_id, &directory.path().to_string_lossy(), 10)
            .expect("创建 Session");
        for turn in 0..turns_per_session {
            let suffix = format!("{session_index}-{turn}");
            enqueue_seeded_action(&store, &scope, &session_id, &suffix).expect("入队 Interaction");
        }
    }
    let seed_ms = seed_started.elapsed().as_millis();

    let stats = Arc::new(BenchStats::default());
    let host = DaemonHost::new(
        store.clone(),
        StubTurnExecutor {
            frames,
            delay_ms,
            stats: Arc::clone(&stats),
        },
        BenchPublisher,
        BenchClock,
        CapacityProcess,
        RuntimeHostId::new("daemon-throughput-host").expect("Host ID"),
        30_000,
        2_000,
    )
    .with_primary_turn_max_concurrency(concurrency);
    let mut host = host;
    host.start().expect("启动吞吐 Host");

    let stop = Arc::new(AtomicBool::new(false));
    let reader = read_probe.then(|| {
        let store = store.clone();
        let stop = Arc::clone(&stop);
        let stats = Arc::clone(&stats);
        let history_session = DaemonSessionId::new("bench-session-0").expect("历史会话 ID");
        let expected_events = turns_per_session.saturating_mul(replay_events_per_turn(frames));
        thread::spawn(move || {
            let query = SessionQueryService::new(store.clone());
            while !stop.load(Ordering::Acquire) {
                let started = Instant::now();
                for result in [
                    query
                        .list_sessions()
                        .map(|_| ())
                        .map_err(|error| error.to_string()),
                    store
                        .read_runtime_health(BenchClock::now_ms())
                        .map(|_| ())
                        .map_err(|error| error.to_string()),
                ] {
                    if let Err(error) = result {
                        let message = error;
                        if message.contains("database is locked") {
                            stats.locked.fetch_add(1, Ordering::Relaxed);
                        }
                        stats
                            .errors
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(message);
                    }
                }
                stats
                    .read_latencies
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(started.elapsed());
                // 历史会话加载：回放已有事件并校验序号连续与终态事件齐全。
                // 写中读允许读到「正在追加的半轮」（增量帧可见），但序号必须连续、
                // 终态事件必须与完整轮数一致；收口后另做一次全量完整性断言。
                let load_started = Instant::now();
                match store.replay_events(&history_session, 0, 10_000) {
                    Ok(records) => {
                        let mut contiguous = true;
                        let mut completed = 0_usize;
                        for (index, record) in records.iter().enumerate() {
                            if record.sequence != (index as u64) + 1 {
                                contiguous = false;
                                break;
                            }
                            if record.event_type == TURN_COMPLETED_EVENT {
                                completed = completed.saturating_add(1);
                            }
                        }
                        if !contiguous
                            || records.len() > expected_events
                            || completed != records.len() / replay_events_per_turn(frames)
                        {
                            stats
                                .history_integrity_errors
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Err(_) => {
                        stats
                            .history_integrity_errors
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
                stats
                    .history_latencies
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(load_started.elapsed());
                thread::sleep(READ_PROBE_INTERVAL);
            }
        })
    });

    let started = Instant::now();
    let mut settled = 0_usize;
    let mut zero_settled = 0_usize;
    let mut rejected_total = 0_u32;
    let mut consecutive_locked = 0_usize;
    let mut requeue_calls = 0_u32;
    let mut diverged = false;
    while settled < total_turns {
        let remaining = (total_turns - settled) as u32;
        let tick_started = Instant::now();
        match host.primary_turn_tick(remaining) {
            Ok(report) => {
                stats
                    .tick_latencies
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(tick_started.elapsed());
                consecutive_locked = 0;
                rejected_total = rejected_total.saturating_add(report.rejected);
                for failure in &report.failures {
                    let message = format!("{failure:?}");
                    if message.contains("database is locked") {
                        stats.locked.fetch_add(1, Ordering::Relaxed);
                    }
                    stats
                        .errors
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(message);
                }
                // 以 understood（真正结算成功）推进进度：claimed 含运行失败的轮次，
                // 失败轮的 work_item 会带着租约留在库里等待到期重领。
                let finished = report.understood as usize;
                if finished > 0 {
                    settled = settled.saturating_add(finished);
                    zero_settled = 0;
                } else {
                    // 生产侧 requeue_stale_running 只在启动时调用；运行期一次写锁失败
                    // 就可能把 work_items 留在 running 且再不被领取。压测里等 action lease
                    // 过期后显式重排，以继续测剩余容量并量化滞留次数；不打断在途 worker。
                    if requeue_calls >= MAX_STALE_REQUEUE_CALLS {
                        let health = store.read_runtime_health(BenchClock::now_ms());
                        let errors = stats
                            .errors
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone();
                        eprintln!(
                            "[BENCH_DIVERGED] 重排超过 {MAX_STALE_REQUEUE_CALLS} 次仍不收敛: settled={settled}/{total_turns}, requeued_stale={}, health={health:?}, errors={}, sample={:?}",
                            stats.requeued.load(Ordering::Relaxed),
                            errors.len(),
                            &errors[..errors.len().min(5)]
                        );
                        diverged = true;
                        break;
                    }
                    if zero_settled == 0 {
                        thread::sleep(Duration::from_millis(ACTION_LEASE_MS + 100));
                    }
                    let requeued = store
                        .requeue_stale_running(BenchClock::now_ms())
                        .expect("重排过期工作项");
                    requeue_calls = requeue_calls.saturating_add(1);
                    stats
                        .requeued
                        .fetch_add(u64::from(requeued), Ordering::Relaxed);
                    if requeued > 0 {
                        zero_settled = 0;
                    } else {
                        zero_settled = zero_settled.saturating_add(1);
                        if zero_settled >= 150 {
                            eprintln!("[BENCH_DIVERGED] 连续 150 轮零结算且无可重排工作项");
                            diverged = true;
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
            Err(error) => {
                stats
                    .tick_latencies
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(tick_started.elapsed());
                let message = error.to_string();
                if !message.contains("database is locked") {
                    panic!("吞吐 tick 必须成功: {error}");
                }
                stats.locked.fetch_add(1, Ordering::Relaxed);
                stats
                    .errors
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(message);
                consecutive_locked = consecutive_locked.saturating_add(1);
                if consecutive_locked >= 200 {
                    eprintln!("[BENCH_DIVERGED] 连续 200 次 database is locked，写锁饥饿");
                    diverged = true;
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
    let total_ms = started.elapsed().as_millis();
    stop.store(true, Ordering::Release);
    if let Some(reader) = reader {
        reader.join().expect("写中读线程");
    }

    let mut turn_latencies = std::mem::take(
        &mut *stats
            .turn_latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let mut tick_latencies = std::mem::take(
        &mut *stats
            .tick_latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let mut read_latencies = std::mem::take(
        &mut *stats
            .read_latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let mut history_latencies = std::mem::take(
        &mut *stats
            .history_latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let errors = std::mem::take(
        &mut *stats
            .errors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    if !diverged {
        assert_eq!(settled, total_turns, "不得丢失 turn");
        if read_probe {
            let history_session = DaemonSessionId::new("bench-session-0").expect("历史会话 ID");
            let expected_events = turns_per_session * replay_events_per_turn(frames);
            let records = store
                .replay_events(&history_session, 0, 10_000)
                .expect("收口后历史会话回放");
            assert_eq!(records.len(), expected_events, "收口后历史会话事件数不完整");
            assert!(
                records
                    .iter()
                    .enumerate()
                    .all(|(index, record)| record.sequence == (index as u64) + 1),
                "收口后历史会话序号不连续"
            );
            assert_eq!(
                records
                    .iter()
                    .filter(|record| record.event_type == TURN_COMPLETED_EVENT)
                    .count(),
                turns_per_session,
                "收口后历史会话终态事件数不匹配"
            );
        }
        assert!(
            stats.turns.load(Ordering::Relaxed) as usize >= total_turns,
            "执行器 turn 数少于结算数"
        );
        assert!(
            stats.events.load(Ordering::Relaxed) as usize >= total_turns * (frames + 1),
            "事件生成数少于每轮帧数下限"
        );
    }
    let seconds = total_ms.max(1) as f64 / 1000.0;
    let turns_per_s = total_turns as f64 / seconds;
    let events_per_s = stats.events.load(Ordering::Relaxed) as f64 / seconds;
    let db_locked = stats.locked.load(Ordering::Relaxed);
    let (db_bytes, wal_bytes) = dir_sqlite_bytes(directory.path());
    serde_json::json!({
        "case": case,
        "concurrency": concurrency,
        "sessions": sessions,
        "turns_per_session": turns_per_session,
        "frames_per_turn": frames,
        "delay_ms": delay_ms,
        "total_turns": total_turns,
        "settled_turns": settled,
        "converged": !diverged,
        "turns_executed": stats.turns.load(Ordering::Relaxed),
        "total_events": stats.events.load(Ordering::Relaxed),
        "seed_ms": seed_ms,
        "total_ms": total_ms,
        "turns_per_s": turns_per_s,
        "events_per_s": events_per_s,
        "turn_p50_ms": percentile_ms(&mut turn_latencies, 50.0),
        "turn_p95_ms": percentile_ms(&mut turn_latencies, 95.0),
        "turn_p99_ms": percentile_ms(&mut turn_latencies, 99.0),
        "tick_p50_ms": percentile_ms(&mut tick_latencies, 50.0),
        "tick_p95_ms": percentile_ms(&mut tick_latencies, 95.0),
        "read_samples": read_latencies.len(),
        "read_p50_ms": percentile_ms(&mut read_latencies, 50.0),
        "read_p95_ms": percentile_ms(&mut read_latencies, 95.0),
        "history_load_samples": history_latencies.len(),
        "history_load_p50_ms": percentile_ms(&mut history_latencies, 50.0),
        "history_load_p95_ms": percentile_ms(&mut history_latencies, 95.0),
        "history_integrity_errors": stats.history_integrity_errors.load(Ordering::Relaxed),
        "errors": errors.len(),
        "error_samples": errors.iter().take(5).cloned().collect::<Vec<_>>(),
        "rejected": rejected_total,
        "database_is_locked": db_locked,
        "requeued_stale": stats.requeued.load(Ordering::Relaxed),
        "rss_after_bytes": resident_memory_bytes(),
        "wal_bytes": wal_bytes,
        "db_bytes": db_bytes,
    })
}

/// 统计目录中 SQLite 主库与 WAL 字节数；`SqliteRuntimeStore` 固定使用
/// `control.sqlite3` / `outbox.sqlite3`，不采用传入的文件名。
fn dir_sqlite_bytes(directory: &Path) -> (u64, u64) {
    let mut db_bytes = 0_u64;
    let mut wal_bytes = 0_u64;
    let Ok(entries) = std::fs::read_dir(directory) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if name.ends_with(CAPACITY_WAL_SUFFIX) {
            wal_bytes = wal_bytes.saturating_add(metadata.len());
        } else if name.ends_with(".sqlite3") {
            db_bytes = db_bytes.saturating_add(metadata.len());
        }
    }
    (db_bytes, wal_bytes)
}

fn append_report(path: Option<&str>, report: &str) {
    if let Some(path) = path {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("打开压测输出文件");
        writeln!(file, "{report}").expect("写入压测指标");
    }
}

fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

fn env_usize_list(key: &str, default: &[usize]) -> Vec<usize> {
    let Ok(raw) = std::env::var(key) else {
        return default.to_vec();
    };
    let values = raw
        .split(',')
        .filter_map(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .collect::<Vec<_>>();
    if values.is_empty() {
        default.to_vec()
    } else {
        values
    }
}
