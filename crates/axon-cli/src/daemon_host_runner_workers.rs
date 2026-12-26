//! Daemon 后台 Worker 线程的循环与失败处理。

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use super::{
    CliDaemonHost, DaemonMaintenanceSignal, HOST_RENEW_INTERVAL_MS, MAINTENANCE_TIMER_INTERVAL_MS,
    RELEASE_GC_INTERVAL_MS, SCHEDULE_LEASE_DURATION_MS, SUPERVISOR_BATCH_LIMIT,
};

pub(super) fn start_background_workers(
    host: &CliDaemonHost,
    cron_adapter: crate::cron_commands::CronDaemonAdapter,
    config_path: std::path::PathBuf,
    workers_running: Arc<AtomicBool>,
    host_fenced: Arc<AtomicBool>,
    maintenance_signal: Arc<DaemonMaintenanceSignal>,
    primary_turn_signal: Arc<DaemonMaintenanceSignal>,
    active_primary_turns: crate::run_commands::run_steer::ActivePrimaryTurnRegistry,
) {
    crate::daemon_memory_maintenance::startup_sync_memory(config_path.clone());
    crate::daemon_governance_worker::start_resident_governance_worker(
        config_path.clone(),
        Arc::clone(&workers_running),
    );
    start_lease_worker(
        host.clone(),
        Arc::clone(&workers_running),
        Arc::clone(&host_fenced),
    );
    // 写批次由维护循环累加、由回写线程消费：需要的是「自上次回写以来提交了多少批」。
    let write_batches = Arc::new(WriteBatchCounter);
    start_primary_turn_worker(
        host.clone(),
        Arc::clone(&workers_running),
        Arc::clone(&host_fenced),
        primary_turn_signal,
        Arc::clone(&maintenance_signal),
        Arc::clone(&write_batches),
    );
    start_supervisor_worker(
        host.clone(),
        active_primary_turns,
        Arc::clone(&workers_running),
        host_fenced,
        maintenance_signal,
        Arc::clone(&write_batches),
    );
    /*
     * WAL 回写单独占一条线程：它要做一次真正的磁盘回写，挂在监督循环里会让每秒一次的
     * 租约续期与维护 tick 一起排到回写后面。
     */
    start_checkpoint_worker(
        host.clone(),
        config_path,
        Arc::clone(&workers_running),
        write_batches,
    );
    crate::cron_commands::start_cron_worker(
        cron_adapter,
        workers_running,
        SUPERVISOR_BATCH_LIMIT as usize,
    );
}

/// 两次续租重试之间的退避。
const LEASE_RENEW_RETRY_DELAY: Duration = Duration::from_millis(750);
/// 持续失败的告警节流：每约 30 秒留一条 WARNING，风暴期间不刷日志。
const LEASE_RENEW_WARN_EVERY: u32 = 40;

fn start_lease_worker(host: CliDaemonHost, running: Arc<AtomicBool>, fenced: Arc<AtomicBool>) {
    thread::spawn(move || {
        while running.load(Ordering::Acquire) {
            if let Err(error) =
                renew_until_fenced(|| host.renew(), &running, LEASE_RENEW_RETRY_DELAY)
            {
                axon_logger::error(&format!(
                    "Daemon Host 已失去 lease，后台 Worker 将停止: {error}"
                ));
                // 只停 Worker 会留下「活着但不干活」的僵尸：必须把 fence 交给进程退出判据，
                // 运行函数据此以非零码退出，服务管理器才会重启。
                fenced.store(true, Ordering::Release);
                running.store(false, Ordering::Release);
                break;
            }
            thread::sleep(Duration::from_millis(HOST_RENEW_INTERVAL_MS));
        }
    });
}

/// 续租直到成功或被 fence。
///
/// 只有 `is_fenced()` 是终态：另一个 Host 已经接管，继续运行必须立刻停。存储抖动
/// （`database is locked` 这类）**不是**终态，必须按固定退避一直重试，上一版把重试次数钉成
/// 8 次（约 6 秒），任何几十秒的写锁风暴都会停掉全部后台 Worker，而进程既不退出也不再干活。
/// 租约搬去独立库之后，续租不再受业务库抖动影响，这条重试只剩「独立库自己也慢」一种情形。
fn renew_until_fenced<F>(
    mut renew: F,
    running: &AtomicBool,
    retry_delay: Duration,
) -> Result<(), axon_daemon::DaemonHostError>
where
    F: FnMut() -> Result<(), axon_daemon::DaemonHostError>,
{
    let mut attempt: u32 = 0;
    loop {
        match renew() {
            Ok(()) => {
                if attempt > 0 {
                    axon_logger::warning(&format!(
                        "Daemon Host 续租在第 {attempt} 次重试后恢复，后台 Worker 继续运行"
                    ));
                }
                return Ok(());
            }
            Err(error) if error.is_fenced() => return Err(error),
            Err(error) => {
                attempt = attempt.saturating_add(1);
                if attempt % LEASE_RENEW_WARN_EVERY == 1 {
                    axon_logger::warning(&format!(
                        "Daemon Host 续租遇到存储抖动，按 {}ms 持续重试（累计 {attempt} 次）: {error}",
                        LEASE_RENEW_RETRY_DELAY.as_millis()
                    ));
                }
                if !running.load(Ordering::Acquire) {
                    return Ok(());
                }
                thread::sleep(retry_delay);
            }
        }
    }
}

fn start_primary_turn_worker(
    host: CliDaemonHost,
    running: Arc<AtomicBool>,
    fenced: Arc<AtomicBool>,
    signal: Arc<DaemonMaintenanceSignal>,
    maintenance_signal: Arc<DaemonMaintenanceSignal>,
    write_batches: Arc<WriteBatchCounter>,
) {
    thread::spawn(move || {
        run_primary_turn_loop(
            host,
            running,
            fenced,
            signal,
            maintenance_signal,
            write_batches,
        );
    });
}

fn run_primary_turn_loop(
    host: CliDaemonHost,
    running: Arc<AtomicBool>,
    fenced: Arc<AtomicBool>,
    signal: Arc<DaemonMaintenanceSignal>,
    maintenance_signal: Arc<DaemonMaintenanceSignal>,
    _write_batches: Arc<WriteBatchCounter>,
) {
    while running.load(Ordering::Acquire) {
        let result = host.primary_turn_tick(SUPERVISOR_BATCH_LIMIT);
        handle_primary_turn_failures(&result);
        let backlog_remains = result
            .as_ref()
            .is_ok_and(|report| report.claimed >= SUPERVISOR_BATCH_LIMIT);
        let completed_work = result.as_ref().is_ok_and(|report| report.claimed > 0);
        if !handle_host_tick(result, &running, &fenced, "Primary Turn") {
            break;
        }
        if completed_work {
            maintenance_signal.notify();
        }
        if !backlog_remains {
            signal.wait(Duration::from_millis(MAINTENANCE_TIMER_INTERVAL_MS));
        }
    }
}

fn start_supervisor_worker(
    host: CliDaemonHost,
    active_primary_turns: crate::run_commands::run_steer::ActivePrimaryTurnRegistry,
    running: Arc<AtomicBool>,
    fenced: Arc<AtomicBool>,
    signal: Arc<DaemonMaintenanceSignal>,
    write_batches: Arc<WriteBatchCounter>,
) {
    thread::spawn(move || {
        run_supervisor_loop(
            host,
            active_primary_turns,
            running,
            fenced,
            signal,
            write_batches,
        );
    });
}

fn run_supervisor_loop(
    host: CliDaemonHost,
    active_primary_turns: crate::run_commands::run_steer::ActivePrimaryTurnRegistry,
    running: Arc<AtomicBool>,
    fenced: Arc<AtomicBool>,
    signal: Arc<DaemonMaintenanceSignal>,
    _write_batches: Arc<WriteBatchCounter>,
) {
    let mut last_release_gc = Instant::now();
    let mut last_lsp_sample = Instant::now();
    let mut last_lsp_active = None;
    let mut last_active_turns = None;
    while running.load(Ordering::Acquire) {
        cleanup_releases_if_due(&mut last_release_gc);
        sample_and_broadcast_lsp_if_due(
            &host,
            &active_primary_turns,
            &mut last_lsp_sample,
            &mut last_lsp_active,
            &mut last_active_turns,
        );
        let scheduler = host.scheduler_tick(SCHEDULE_LEASE_DURATION_MS, SUPERVISOR_BATCH_LIMIT);
        if !handle_host_tick(scheduler, &running, &fenced, "Scheduler") {
            break;
        }
        let supervisor = host.supervisor_tick(SUPERVISOR_BATCH_LIMIT);
        if !handle_host_tick(supervisor, &running, &fenced, "Supervisor") {
            break;
        }
        signal.wait(Duration::from_millis(MAINTENANCE_TIMER_INTERVAL_MS));
    }
}

/// 自上次回写以来，Daemon 维护线程提交过的写批次数。
///
/// 连接池没有统一的提交入口，只能由写者自己记：维护 tick 回执里每一条领取、结算或收敛都
/// 对应至少一次已提交的写事务，因此都按一个写批次累加。这是保守下界，少记只让回写稍晚
/// （周期兜底仍在），多记只多一次空回写（`PASSIVE` 拿不到帧就返回）。
#[derive(Debug, Default)]
struct WriteBatchCounter;

impl WriteBatchCounter {
    /// 进程级写批次计数由存储层在每次事件追加提交后累加：它覆盖真正的写入源，
    /// 而不是 tick 回执里的交互件数。
    fn since_last_checkpoint(&self) -> u64 {
        axon_session::pending_write_batches()
    }

    fn reset_after_checkpoint(&self) {
        axon_session::reset_write_batches();
    }
}

/// WAL 回写独立线程：按写批次数或固定周期做一次 `PASSIVE` 回写，并按 6h 周期调度记忆维护。
fn start_checkpoint_worker(
    host: CliDaemonHost,
    config_path: std::path::PathBuf,
    running: Arc<AtomicBool>,
    write_batches: Arc<WriteBatchCounter>,
) {
    thread::spawn(move || {
        let mut last_checkpoint_at = Instant::now();
        let mut last_memory_maintenance = Instant::now();
        let mut health = CheckpointHealth::default();
        while running.load(Ordering::Acquire) {
            checkpoint_wal_if_due(&host, &write_batches, &mut last_checkpoint_at, &mut health);
            crate::daemon_memory_maintenance::maintain_memory_if_due(
                &config_path,
                &mut last_memory_maintenance,
            );
            thread::sleep(Duration::from_millis(CHECKPOINT_WORKER_TICK_MS));
        }
    });
}

/// 回写线程的唤醒粒度：比回写周期短得多，因此只做一次比较就回去睡。它同时是写批次判据
/// 的检测延迟上界：批次越过阈值到真正回写，最多晚一个 tick。
const CHECKPOINT_WORKER_TICK_MS: u64 = 30_000;

fn cleanup_releases_if_due(last_release_gc: &mut Instant) {
    if last_release_gc.elapsed() < Duration::from_millis(RELEASE_GC_INTERVAL_MS) {
        return;
    }
    crate::upgrade_commands::cleanup_releases_after_startup();
    *last_release_gc = Instant::now();
}

const LSP_OBSERVATION_SAMPLE_INTERVAL_MS: u64 = 3_000;

/// 写批次触发阈值：自上次回写以来累计到这么多写批次就立即回写，不等固定周期。
///
/// 不按 `-wal` 长度触发：`journal_size_limit` 会把文件截到 16 MiB 高水位，此后任意一次
/// 写入都让长度严格大于阈值，按长度触发会退化成每个 tick 都回写一次。批次是单调累积的
/// 提交计数，回写后归零，与高水位无关。
///
/// 取 512：2026-12-02 的现场证明 4096 批（约合数十 MiB）太贪心。一次回写要拷贝数十 MiB，
/// 期间独占写锁，实测把 671 字节的投影写排到 1266 ms；而同一份库空闲时单帧只要 0.03 ms，
/// 差四个数量级。512 批约合 2 至 4 MiB，单次回写量与持锁时间同比降到 1/8。
const WRITE_BATCH_CHECKPOINT_THRESHOLD: u64 = 512;

/// WAL 回写周期：写批次没到阈值时的兜底。
///
/// 上述阈值只在「有写入」时生效；慢速累积的库拿不到批次，只能靠周期兜底。取 60 秒：
/// 原来 5 分钟允许 WAL 攒到十几 MiB 再一次性回写，正是写者排队秒级的来源；60 秒把
/// 单周期可积累的量压到 1/5，配合阈值一起把「一次回写多大」按下去。
const WAL_CHECKPOINT_INTERVAL_MS: u64 = 60 * 1_000;

/// 这一轮是否该回写：写批次到阈值优先，否则按固定周期兜底。
fn checkpoint_due(write_batches: u64, since_last_checkpoint: Duration) -> bool {
    write_batches >= WRITE_BATCH_CHECKPOINT_THRESHOLD
        || since_last_checkpoint >= Duration::from_millis(WAL_CHECKPOINT_INTERVAL_MS)
}

/// `-wal` 后缀：SQLite 的 WAL 文件名固定为主库文件名加上它。
const WAL_FILE_SUFFIX: &str = "-wal";
/// WAL 体量告警阈值（字节）。
///
/// 依据 2026-12-02 现网读数：主库 6.36 MiB、WAL 25.79 MiB 却一条 WARN 都没有。取 16 MiB
/// 约为事故主库的 2.5 倍，既能提前一轮发现失控，又不会被一次大事务的正常回写尾巴误报。
const WAL_SIZE_WARN_BYTES: u64 = 16 * 1024 * 1024;

/// 体量告警的节流间隔：不节流就变成「每 30 秒一条 WARN」，日志自身成为 IO 放大器。
const WAL_SIZE_WARN_INTERVAL_MS: u64 = 10 * 60 * 1_000;

/// 连续多少轮回写都是 busy 才告警。单次 busy 很常见（有长读者在场）；连续三轮（90 秒）
/// 仍拿不到干净窗口，说明回写已经实质性不收敛。
const WAL_CHECKPOINT_BUSY_WARN_STREAK: u32 = 3;

/// 回写健康度：体量告警节流与连续 busy 计数（固定两个字段，无淘汰问题）。
#[derive(Debug, Default)]
struct CheckpointHealth {
    busy_streak: u32,
    last_size_warn_at: Option<Instant>,
}

impl CheckpointHealth {
    /// 体量告警是否到了可以再报一次的时机。
    fn size_warn_due(&self) -> bool {
        self.last_size_warn_at
            .is_none_or(|at| at.elapsed() >= Duration::from_millis(WAL_SIZE_WARN_INTERVAL_MS))
    }
}

/// 读取运行态库 `-wal` 的文件长度；读不到按 0 处理。
///
/// 每个回写 tick（30 秒）只调用一次（2 次 `stat`/分钟），不引入 `PRAGMA` 查询，
/// 也不碰 `connection_pool` 的既有配置。
fn wal_file_bytes(host: &CliDaemonHost) -> u64 {
    let mut name = host.store().path().as_os_str().to_owned();
    name.push(WAL_FILE_SUFFIX);
    std::fs::metadata(std::path::Path::new(&name))
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

fn checkpoint_wal_if_due(
    host: &CliDaemonHost,
    write_batches: &WriteBatchCounter,
    last_checkpoint_at: &mut Instant,
    health: &mut CheckpointHealth,
) {
    // 体量观测与「该不该回写」解耦：回写没到点也可能已经失控，这行必须在提前返回之前。
    let wal_bytes = wal_file_bytes(host);
    if wal_bytes >= WAL_SIZE_WARN_BYTES && health.size_warn_due() {
        health.last_size_warn_at = Some(Instant::now());
        axon_logger::warning(&format!(
            "运行态库 WAL 已涨到 {:.2} MiB（阈值 {} MiB），回写未收敛；请检查长读者与回写线程",
            wal_bytes as f64 / (1024.0 * 1024.0),
            WAL_SIZE_WARN_BYTES / (1024 * 1024)
        ));
    }
    let batches = write_batches.since_last_checkpoint();
    if !checkpoint_due(batches, last_checkpoint_at.elapsed()) {
        return;
    }
    if batches >= WRITE_BATCH_CHECKPOINT_THRESHOLD {
        axon_logger::debug(&format!(
            "自上次回写已提交 {batches} 个写批次，跳过周期等待，立即回写"
        ));
    }
    // 先回写、成功才清计数与时间：忙等或失败说明这一轮没写成，清掉计数会把重试推到下一个
    // 5 分钟周期。失败时保留计数与时间，下一个 tick（30 秒）会再试。
    match host.store().checkpoint_wal() {
        Ok(checkpoint) if checkpoint.busy => {
            health.busy_streak = health.busy_streak.saturating_add(1);
            if health.busy_streak == WAL_CHECKPOINT_BUSY_WARN_STREAK {
                axon_logger::warning(&format!(
                    "WAL 回写连续 {} 轮被并发读者挡住（剩余 {} 帧），回写未收敛；WAL 当前 {:.2} MiB",
                    health.busy_streak,
                    checkpoint
                        .log_frames
                        .saturating_sub(checkpoint.checkpointed_frames),
                    wal_bytes as f64 / (1024.0 * 1024.0)
                ));
            }
            axon_logger::debug(&format!(
                "WAL 回写被并发读者挡住，剩余 {} 帧留给下一轮",
                checkpoint
                    .log_frames
                    .saturating_sub(checkpoint.checkpointed_frames)
            ));
        }
        Ok(checkpoint) => {
            health.busy_streak = 0;
            *last_checkpoint_at = Instant::now();
            write_batches.reset_after_checkpoint();
            if checkpoint.checkpointed_frames > 0 {
                axon_logger::debug(&format!(
                    "WAL 回写完成：{} 帧已落主库",
                    checkpoint.checkpointed_frames
                ));
            }
        }
        Err(error) => axon_logger::warning(&format!("WAL 回写失败，将在下一轮重试: {error}")),
    }
}

fn sample_and_broadcast_lsp_if_due(
    host: &CliDaemonHost,
    active_primary_turns: &crate::run_commands::run_steer::ActivePrimaryTurnRegistry,
    last_sample_at: &mut Instant,
    last_active_clients: &mut Option<usize>,
    last_active_turns: &mut Option<usize>,
) {
    if last_sample_at.elapsed() < Duration::from_millis(LSP_OBSERVATION_SAMPLE_INTERVAL_MS) {
        return;
    }
    *last_sample_at = Instant::now();
    let stats = axon_agent_runtime::LspClientPoolRuntime::stats_snapshot();
    let current_active_turns = active_primary_turns.active_count();
    if *last_active_clients == Some(stats.active_clients)
        && *last_active_turns == Some(current_active_turns)
    {
        return;
    }
    *last_active_clients = Some(stats.active_clients);
    *last_active_turns = Some(current_active_turns);
    let frame = axon_domain::RuntimeObservationFrame::new(axon_time::unix_now_ms(), "", "")
        .with_lsp(axon_domain::LspMetricsSnapshot {
            active_clients: stats.active_clients,
            pending_requests: 0,
            diagnostics_count: 0,
            last_latency_ms: 0,
        })
        .with_gateway(axon_domain::GatewayMetrics {
            active_turn_count: current_active_turns,
        });
    host.stream_bridge().broadcast_observation(&frame);
}

fn handle_host_tick<T>(
    result: Result<T, axon_daemon::DaemonHostError>,
    running: &AtomicBool,
    fenced: &AtomicBool,
    component: &str,
) -> bool {
    match result {
        Ok(_) => true,
        // 代际失效是唯一终态。只停 Worker 会留下「活着但不干活」的僵尸，必须同时置位
        // fence 判据，由运行函数以非零码退出，把重启交给服务管理器。
        Err(error) if !error.is_retryable() => {
            axon_logger::error(&format!(
                "Daemon Host 已失去 lease（code={}），停止后台 {component}: {error}",
                error.code()
            ));
            // 多个 Worker 可能同时撞上 fence，置位必须幂等。
            fenced.store(true, Ordering::Release);
            running.store(false, Ordering::Release);
            false
        }
        // 库忙与普通 Worker 失败都可重试：记录、原地重试，绝不停止 Supervisor。上一版把
        // `Fenced` 与 `Worker` 混在同一条通道里，真被接管时也当成瞬时故障无限重试。
        Err(error) if error.is_storage_busy() => {
            axon_logger::warning(&format!(
                "Daemon {component} tick 撞上库忙（code={}），本轮跳过、下一拍重试: {error}",
                error.code()
            ));
            true
        }
        Err(error) => {
            axon_logger::error(&format!(
                "Daemon {component} tick 失败（code={}），将在下一次事件或定时维护重试: {error}",
                error.code()
            ));
            true
        }
    }
}

/// 主 turn 拒绝原因必须留下可诊断证据；用户可见失败由统一 durable terminal 投影。
///
/// 按 error 级留痕：这条日志是「本轮被后端拒绝」唯一能指向真因的地方，而默认
/// `log_level = "error"` 会把 warn 整条吞掉。
fn handle_primary_turn_failures(
    result: &Result<axon_daemon::PrimaryTurnTickReport, axon_daemon::DaemonHostError>,
) {
    let Ok(report) = result else {
        return;
    };
    for failure in &report.failures {
        axon_logger::error(&format!(
            "Daemon Primary Turn 拒绝 Interaction {}: layer={:?} message={}",
            failure.interaction_id.as_str(),
            failure.layer,
            failure.message
        ));
    }
}

#[cfg(test)]
mod lease_renew_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn storage_error() -> axon_daemon::DaemonHostError {
        axon_daemon::DaemonHostError::Store(axon_session::RuntimeStoreError::Storage(
            "database is locked".to_owned(),
        ))
    }

    fn running() -> AtomicBool {
        AtomicBool::new(true)
    }

    #[test]
    fn transient_storage_failure_is_retried_until_it_succeeds() {
        let mut calls = 0_u32;
        let outcome = renew_until_fenced(
            || {
                calls = calls.saturating_add(1);
                if calls < 3 {
                    Err(storage_error())
                } else {
                    Ok(())
                }
            },
            &running(),
            Duration::ZERO,
        );

        assert!(
            outcome.is_ok(),
            "写锁抖动必须被重试吃掉，不得停掉后台 Worker"
        );
        assert_eq!(calls, 3);
    }

    #[test]
    fn fenced_lease_stops_immediately_without_retrying() {
        let mut calls = 0_u32;
        let outcome = renew_until_fenced(
            || {
                calls = calls.saturating_add(1);
                Err(axon_daemon::DaemonHostError::Store(
                    axon_session::RuntimeStoreError::Fenced,
                ))
            },
            &running(),
            Duration::ZERO,
        );

        assert!(outcome.is_err());
        assert!(outcome.err().is_some_and(|error| error.is_fenced()));
        assert_eq!(calls, 1, "代际失效不可重试：另一个 Host 已经接管");
    }

    /// 存储长期不可用也不许「放弃」：那正是僵尸 Daemon 的成因。上一版在 8 次重试后直接
    /// 返回错误并停掉全部 Worker，进程却继续收任务。现在只有停机请求或代际失效才能退出。
    #[test]
    fn persistent_storage_failure_keeps_retrying_until_stop_is_requested() {
        let running = std::sync::Arc::new(AtomicBool::new(true));
        let mut calls = 0_u32;
        let stopper = std::sync::Arc::clone(&running);
        let outcome = renew_until_fenced(
            || {
                calls = calls.saturating_add(1);
                if calls == 5 {
                    stopper.store(false, Ordering::Release);
                }
                Err(storage_error())
            },
            &running,
            Duration::ZERO,
        );

        assert!(outcome.is_ok(), "停机请求是正常退出路径，不是失败");
        assert_eq!(calls, 5, "停机请求必须在下一个重试点生效");
    }

    /// fence 必须交给进程退出判据：只停 Worker 会留下「活着但不干活」的僵尸进程，
    /// 服务管理器的失败重启策略永远不会被触发。
    #[test]
    fn fenced_host_tick_marks_the_host_for_non_zero_exit() {
        let running = running();
        let fenced = AtomicBool::new(false);
        let keep_going = handle_host_tick(
            Err::<(), _>(axon_daemon::DaemonHostError::Store(
                axon_session::RuntimeStoreError::Fenced,
            )),
            &running,
            &fenced,
            "Supervisor",
        );

        assert!(!keep_going, "fence 之后 tick 循环必须退出");
        assert!(
            fenced.load(Ordering::Acquire),
            "fence 结论必须交给退出判据，否则进程会以零退出码留下"
        );
        assert!(
            !running.load(Ordering::Acquire),
            "fence 同时停掉后台 Worker"
        );
    }

    /// 存储抖动只是重试信号：它不是终态，不得把进程推向退出。
    #[test]
    fn transient_tick_failure_does_not_mark_the_host_fenced() {
        let running = running();
        let fenced = AtomicBool::new(false);
        let keep_going = handle_host_tick(
            Err::<(), _>(storage_error()),
            &running,
            &fenced,
            "Supervisor",
        );

        assert!(keep_going, "写锁抖动必须原地重试");
        assert!(!fenced.load(Ordering::Acquire), "抖动不是 fence");
        assert!(running.load(Ordering::Acquire), "抖动不得停掉后台 Worker");
    }
}

#[cfg(test)]
mod checkpoint_tests {
    use super::*;

    /// 空闲时批次不涨，周期兜底仍然生效。
    #[test]
    fn idle_daemon_still_checkpoints_on_the_interval() {
        let interval = Duration::from_millis(WAL_CHECKPOINT_INTERVAL_MS);
        assert!(checkpoint_due(0, interval));
        assert!(!checkpoint_due(0, interval / 2));
    }

    /// 写批次攒够阈值时，即使还没到周期也立即回写。
    #[test]
    fn enough_write_batches_trigger_before_the_interval() {
        assert!(checkpoint_due(
            WRITE_BATCH_CHECKPOINT_THRESHOLD,
            Duration::ZERO
        ));
        assert!(checkpoint_due(
            WRITE_BATCH_CHECKPOINT_THRESHOLD + 1,
            Duration::ZERO
        ));
    }

    /// 批次不足且未到周期不回写。
    #[test]
    fn insufficient_write_batches_before_the_interval_do_not_trigger() {
        let interval = Duration::from_millis(WAL_CHECKPOINT_INTERVAL_MS);
        assert!(!checkpoint_due(
            WRITE_BATCH_CHECKPOINT_THRESHOLD - 1,
            interval / 2
        ));
        assert!(!checkpoint_due(1, Duration::ZERO));
    }

    /// 计数来自存储层记录的真实写批次数，回写后归零。
    #[test]
    fn write_batches_come_from_the_store_counter() {
        axon_session::reset_write_batches();
        for _ in 0..3 {
            axon_session::record_write_batch();
        }
        assert_eq!(WriteBatchCounter.since_last_checkpoint(), 3);
        WriteBatchCounter.reset_after_checkpoint();
        assert_eq!(WriteBatchCounter.since_last_checkpoint(), 0);
    }
}
