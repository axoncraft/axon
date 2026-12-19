//! Cron 定时任务加载与领取/结算的性能基线。
//!
//! 用法：`AXON_CRON_BENCH=1 AXON_CRON_BENCH_OUT=<path> <test-bin> cron_perf_bench --ignored --nocapture`
//! 可选：`AXON_CRON_BENCH_JOBS`、`AXON_CRON_BENCH_SAMPLES`。

use std::{env, fs, time::Instant};

use axon_domain::{CronJob, CronJobInput};
use rusqlite::Connection;

use super::repository::CronRepository;

fn env_usize(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(default)
}

fn job(index: usize, now_ms: u64, due: bool) -> CronJob {
    CronJob::new(
        CronJobInput {
            job_id: format!("bench.cron.job-{index:04}"),
            name: format!("压测任务 {index}"),
            schedule: "*/5 * * * *".to_owned(),
            prompt: format!("第 {index} 个定时唤醒提示词"),
            skills: Vec::new(),
            wake: None,
            workdir: None,
            no_agent: false,
            script: None,
        },
        now_ms,
        Some(if due {
            now_ms.saturating_sub(1_000)
        } else {
            now_ms + 3_600_000
        }),
    )
    .expect("合法 cron 任务")
}

fn summarize(
    label: &str,
    latencies_us: &mut [u64],
    ok: usize,
    total: usize,
    output: &mut Option<fs::File>,
) {
    latencies_us.sort_unstable();
    let percentile = |percent: usize| -> u64 {
        let rank = latencies_us
            .len()
            .saturating_mul(percent)
            .div_ceil(100)
            .max(1);
        latencies_us[rank - 1]
    };
    let total_us: u128 = latencies_us.iter().map(|value| u128::from(*value)).sum();
    let rps = if total_us == 0 {
        0.0
    } else {
        total as f64 * 1_000_000.0 / total_us as f64
    };
    let line = format!(
        "CRONBENCH {label} ok={ok}/{total} p50_us={} p95_us={} p99_us={} max_us={} rps={rps:.2}",
        percentile(50),
        percentile(95),
        percentile(99),
        latencies_us.last().copied().unwrap_or(0)
    );
    println!("{line}");
    if let Some(file) = output.as_mut() {
        use std::io::Write as _;
        let _ = writeln!(file, "{line}");
    }
}

#[test]
fn cached_jobs_invalidate_on_write() {
    let directory = axon_test_support::test_temp_dir();
    let repository = CronRepository::open(directory.path()).expect("打开 cron 库");
    let now_ms = crate::cron_commands::now_ms();
    repository
        .save_job(&job(0, now_ms, false))
        .expect("落库任务");
    assert_eq!(repository.jobs(false).expect("首次加载").len(), 1);
    assert_eq!(repository.jobs(false).expect("缓存命中").len(), 1);
    assert!(
        repository
            .find_job("bench.cron.job-0000")
            .expect("缓存查询")
            .is_some()
    );

    repository
        .save_job(&job(1, now_ms, true))
        .expect("写入新任务");
    assert_eq!(repository.jobs(false).expect("写入后失效").len(), 2);
    assert!(
        repository
            .find_job("bench.cron.job-0001")
            .expect("新任务可见")
            .is_some()
    );
}

#[test]
#[ignore = "性能基线：需显式设置 AXON_CRON_BENCH=1"]
fn cron_perf_bench() {
    if env::var("AXON_CRON_BENCH").as_deref() != Ok("1") {
        return;
    }
    let jobs = env_usize("AXON_CRON_BENCH_JOBS", 120);
    let samples = env_usize("AXON_CRON_BENCH_SAMPLES", 60);
    let mut output = env::var("AXON_CRON_BENCH_OUT")
        .ok()
        .map(|path| fs::File::create(path).expect("创建压测输出文件"));
    let directory = axon_test_support::test_temp_dir();
    let repository = CronRepository::open(directory.path()).expect("打开 cron 库");
    let now_ms = crate::cron_commands::now_ms();
    for index in 0..jobs {
        let due = index % 3 == 0;
        repository
            .save_job(&job(index, now_ms, due))
            .expect("落库任务");
    }

    let mut load_us = Vec::with_capacity(samples);
    let mut loaded = 0;
    for _ in 0..samples {
        let started = Instant::now();
        let records = repository.jobs(false).expect("读取任务列表");
        loaded = records.len();
        load_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    assert_eq!(loaded, jobs, "cron 任务加载数量不一致");
    summarize("load_jobs", &mut load_us, samples, samples, &mut output);

    let mut find_us = Vec::with_capacity(samples);
    let mut found = 0;
    for index in 0..samples {
        let id = format!("bench.cron.job-{:04}", index % jobs);
        let started = Instant::now();
        if repository.find_job(&id).expect("查询任务").is_some() {
            found += 1;
        }
        find_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    assert_eq!(found, samples);
    summarize("find_job", &mut find_us, samples, samples, &mut output);

    let mut conn_us = Vec::with_capacity(samples);
    for _ in 0..samples {
        let started = Instant::now();
        let connection = repository.connection().expect("取得池化连接");
        conn_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
        drop(connection);
    }
    summarize(
        "connection_pool",
        &mut conn_us,
        samples,
        samples,
        &mut output,
    );

    // 到期领取 + 顺延结算：覆盖一次真实 cron 触发的最小完整闭环（含事务与 JSON 读写）。
    let mut tick_us = Vec::with_capacity(samples);
    let mut claimed = 0;
    for _ in 0..samples {
        let started = Instant::now();
        let Some(claim) = repository.claim_due(now_ms).expect("领取到期任务") else {
            panic!("压测库应始终存在到期任务");
        };
        let mut next = claim.job.clone();
        next.revision = next.revision.saturating_add(1);
        next.next_run_at_ms = Some(now_ms.saturating_sub(1_000));
        repository
            .reschedule_claim(&claim, &next)
            .expect("结算认领");
        claimed += 1;
        tick_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    assert_eq!(claimed, samples);
    summarize("claim_settle", &mut tick_us, samples, samples, &mut output);

    // 优化前每次操作都要重跑的引导开销：全新连接 + WAL/auto_vacuum/user_version/建表 PRAGMA。
    // 与 load_jobs（池化复用 + 一次性引导）同机对照，量化每调用引导成本。
    let cron_db = directory.path().join("cron").join("cron.sqlite3");
    let mut legacy_us = Vec::with_capacity(samples);
    for _ in 0..samples {
        let started = Instant::now();
        let connection = Connection::open(&cron_db).expect("打开 cron SQLite");
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON; \
                 PRAGMA auto_vacuum; PRAGMA user_version; \
                 CREATE TABLE IF NOT EXISTS cron_agent_config ( \
                    job_id TEXT PRIMARY KEY, model TEXT NOT NULL, reasoning_effort TEXT NOT NULL); \
                 CREATE TABLE IF NOT EXISTS cron_agent_inflight ( \
                    job_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, job_revision INTEGER NOT NULL, \
                    job_payload_json TEXT NOT NULL, interaction_json TEXT NOT NULL, \
                    interaction_id TEXT NOT NULL, started_at_ms INTEGER NOT NULL, \
                    trigger_at_ms INTEGER NOT NULL, scheduled INTEGER NOT NULL, \
                    observer_pid INTEGER NOT NULL, observer_until_ms INTEGER NOT NULL, \
                    created_at_ms INTEGER NOT NULL); \
                 SELECT COUNT(*) FROM pragma_table_info('cron_agent_inflight') \
                  WHERE name = 'observer_token';",
            )
            .expect("执行旧引导");
        drop(connection);
        legacy_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    summarize(
        "legacy_bootstrap",
        &mut legacy_us,
        samples,
        samples,
        &mut output,
    );
}
