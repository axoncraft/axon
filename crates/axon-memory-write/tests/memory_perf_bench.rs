//! 记忆检索与写入性能基线。
//!
//! 用法：`AXON_MEMORY_BENCH=1 AXON_MEMORY_BENCH_OUT=<path> <test-bin> memory_perf_bench --ignored --nocapture`
//! 可选：`AXON_MEMORY_BENCH_WRITES`、`AXON_MEMORY_BENCH_QUERIES`、`AXON_MEMORY_BENCH_DIM`。

use std::{
    env, fs,
    path::PathBuf,
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use axon_domain::{
    MemoryCandidate, MemoryCandidateId, MemoryCandidateKind, MemoryId, MemoryKind,
    MemoryRetentionPolicy, MemorySensitivity, MemorySourceOrigin, MemorySourceTrace,
    MemoryVerification,
};
use axon_memory::{MemoryConfig, MemoryHybridQuery, MemoryOrchestrator};
use axon_memory_write::{MemoryWriteScope, MemoryWriteTriggerInput, MemoryWriteTriggerRuntime};

fn env_usize(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(default)
}

fn embedding(dimension: usize, seed: usize) -> Vec<f32> {
    let mut values = Vec::with_capacity(dimension);
    let mut state = (seed as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(1);
    for index in 0..dimension {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let raw = ((state % 2000) as f32 / 1000.0) - 1.0;
        values.push(if index % 17 == 0 { 1.0 } else { raw });
    }
    values
}

fn candidate(index: usize) -> MemoryCandidate {
    let summary = format!("benchtoken{index} 记忆性能基线条目 alpha beta gamma");
    MemoryCandidate {
        id: MemoryCandidateId(index as u64 + 1),
        source_trace: Some(MemorySourceTrace {
            origin: MemorySourceOrigin::AgentKnowledge,
            session_id: None,
            cell_id: None,
            summary,
            evidence_ref: Some(format!("bench://ref/{index}")),
        }),
        candidate_kind: MemoryCandidateKind::Knowledge,
        content_ref: format!("bench://content/{index}"),
        confidence_basis_points: 9_000,
        sensitivity: MemorySensitivity::Public,
        proposed_retention: MemoryRetentionPolicy::LongTerm,
        verification: MemoryVerification::UserVerified,
    }
}

fn write_input(
    index: usize,
    dimension: usize,
    scope: &MemoryWriteScope,
    now_ms: u64,
) -> MemoryWriteTriggerInput {
    MemoryWriteTriggerInput {
        candidate: candidate(index),
        memory_kind: MemoryKind::Knowledge,
        memory_id: MemoryId(index as u64 + 1),
        supersedes_memory_ids: Vec::new(),
        scope: scope.clone(),
        now_ms,
        ttl_expires_at_ms: None,
        importance_basis_points: 8_000,
        embedding: Some(embedding(dimension, index)),
        embedding_model_ref: Some("bench-model".to_owned()),
    }
}

fn summarize(
    label: &str,
    latencies_us: &mut [u64],
    ok: usize,
    total: usize,
    output: &mut Option<fs::File>,
) {
    latencies_us.sort_unstable();
    let p = |percent: usize| -> u64 {
        let idx = (latencies_us.len().saturating_mul(percent) / 100)
            .min(latencies_us.len().saturating_sub(1));
        latencies_us.get(idx).copied().unwrap_or(0)
    };
    let total_us: u128 = latencies_us.iter().map(|value| u128::from(*value)).sum();
    let rps = if total_us == 0 {
        0.0
    } else {
        total as f64 * 1_000_000.0 / total_us as f64
    };
    let line = format!(
        "MEMBENCH {label} ok={ok}/{total} p50_us={} p95_us={} p99_us={} max_us={} rps={rps:.2}",
        p(50),
        p(95),
        p(99),
        latencies_us.last().copied().unwrap_or(0)
    );
    println!("{line}");
    if let Some(file) = output.as_mut() {
        use std::io::Write as _;
        let _ = writeln!(file, "{line}");
    }
}

#[test]
#[ignore = "写入分项耗时归因"]
fn memory_perf_profile() {
    if env::var("AXON_MEMORY_BENCH").as_deref() != Ok("1") {
        return;
    }
    use axon_memory::{
        MemoryPipelineJobKind, MemoryPipelineJobStatus, MemoryPipelineStateStore,
        MemoryTextDocument,
    };
    let writes = env_usize("AXON_MEMORY_BENCH_WRITES", 96);
    let dimension = env_usize("AXON_MEMORY_BENCH_DIM", 64);
    let root = env::temp_dir().join("axon-memory-perf-profile");
    let _ = fs::remove_dir_all(&root);
    let config = MemoryConfig::from_config_dir(&root, true, dimension).expect("Memory 配置");
    let orchestrator = MemoryOrchestrator::init(config).expect("初始化 Memory orchestrator");
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1_700_000_000_000, |elapsed| elapsed.as_millis() as u64);

    let mut file_lock_us = Vec::new();
    let mut pipeline_us = Vec::new();
    let mut sqlite_us = Vec::new();
    let mut text_us = Vec::new();
    let mut vector_us = Vec::new();

    for index in 1..=writes {
        let id = MemoryId(index as u64 + 1);
        let started = Instant::now();
        let _lock =
            axon_memory::MemoryFileLock::acquire(&root.join("write_pipeline")).expect("文件锁");
        file_lock_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));

        let started = Instant::now();
        MemoryPipelineStateStore::open(orchestrator.config())
            .and_then(|store| {
                store.upsert_job(
                    MemoryPipelineJobKind::ExplicitWrite,
                    &format!("memory:{}", id.0),
                    MemoryPipelineJobStatus::Running,
                    now_ms,
                )
            })
            .expect("pipeline 状态");
        pipeline_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));

        let started = Instant::now();
        let input = write_input(
            index,
            dimension,
            &MemoryWriteScope {
                namespace_ref: "bench-namespace".to_owned(),
                repo_ref: None,
                user_ref: None,
            },
            now_ms,
        );
        let record = candidate(index);
        let sqlite_record = axon_memory::MemorySqliteRecord {
            record: axon_domain::MemoryRecord {
                id,
                candidate_id: MemoryCandidateId(index as u64 + 1),
                state: axon_domain::MemoryState::Strong,
                content_ref: Some(record.content_ref.clone()),
                tombstone: None,
                source_trace: record.source_trace.clone(),
            },
            memory_kind: MemoryKind::Knowledge,
            namespace_ref: Some("bench-namespace".to_owned()),
            repo_ref: None,
            user_ref: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            last_active_at_ms: now_ms,
            ttl_expires_at_ms: None,
            confidence_basis_points: 9_000,
            importance_basis_points: 8_000,
            success_count: 0,
            fail_count: 0,
            vector_id: Some(i64::try_from(id.0).expect("vector id")),
            archived_at_ms: None,
            prompt_text_persisted: false,
            raw_payload_persisted: false,
            remote_write_allowed: false,
        };
        orchestrator
            .sqlite_store()
            .expect("sqlite")
            .upsert_record(&sqlite_record)
            .expect("写入记录");
        sqlite_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));

        let started = Instant::now();
        orchestrator
            .text_index()
            .expect("文本索引")
            .upsert_document(&MemoryTextDocument {
                memory_id: id,
                content_ref: Some(record.content_ref.clone()),
                evidence_ref: None,
                tombstone_ref: None,
                memory_summary: record.source_trace.as_ref().map(|t| t.summary.clone()),
            })
            .expect("写入文本索引");
        text_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));

        let started = Instant::now();
        let _ = input;
        orchestrator
            .vector_index()
            .expect("向量索引")
            .expect("向量索引已启用")
            .upsert_vector(axon_memory::MemoryVectorDocument {
                vector_id: i64::try_from(id.0).expect("vector id"),
                embedding: embedding(dimension, index),
            })
            .expect("写入向量索引");
        vector_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    let mut out = None;
    summarize(
        "profile_file_lock",
        &mut file_lock_us,
        writes,
        writes,
        &mut out,
    );
    summarize(
        "profile_pipeline",
        &mut pipeline_us,
        writes,
        writes,
        &mut out,
    );
    summarize("profile_sqlite", &mut sqlite_us, writes, writes, &mut out);
    summarize("profile_text", &mut text_us, writes, writes, &mut out);
    summarize("profile_vector", &mut vector_us, writes, writes, &mut out);
}

#[test]
#[ignore = "重启与并发写入稳定性验收"]
fn memory_perf_stability() {
    if env::var("AXON_MEMORY_BENCH").as_deref() != Ok("1") {
        return;
    }
    let dimension = 64;
    let root = env::temp_dir().join(format!("axon-memory-stability-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let config = MemoryConfig::from_config_dir(&root, true, dimension).expect("Memory 配置");
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1_700_000_000_000, |elapsed| elapsed.as_millis() as u64);
    let scope = MemoryWriteScope {
        namespace_ref: "bench-namespace".to_owned(),
        repo_ref: None,
        user_ref: None,
    };
    let runtime = MemoryWriteTriggerRuntime;

    {
        let orchestrator = MemoryOrchestrator::init(config.clone()).expect("初始化");
        for index in 1..=24 {
            runtime
                .trigger(
                    &orchestrator,
                    &write_input(index, dimension, &scope, now_ms),
                )
                .expect("写入");
        }
    }
    // 重新打开目录：验证延迟提交的 Tantivy 投影在最后一个句柄 Drop 时已落盘。
    let orchestrator = MemoryOrchestrator::init(config.clone()).expect("重启");
    for index in 1..=24 {
        let query = MemoryHybridQuery {
            query_text: format!("benchtoken{index}"),
            query_embedding: Some(embedding(dimension, index)),
            limit: 8,
            now_ms,
            scope: None,
            kinds: None,
            time_range: None,
        };
        let hits = orchestrator.hybrid_search(&query).expect("重启后检索");
        assert!(
            hits.iter()
                .any(|hit| hit.record.record.id == MemoryId(index as u64 + 1)),
            "重启后缺失记忆 {index}"
        );
    }

    let shared = Arc::new(orchestrator);
    let handles: Vec<_> = (0..4)
        .map(|thread_id| {
            let orchestrator = Arc::clone(&shared);
            let scope = scope.clone();
            std::thread::spawn(move || {
                for offset in 0..8 {
                    let index = 100 + thread_id * 8 + offset;
                    runtime
                        .trigger(
                            &orchestrator,
                            &write_input(index, dimension, &scope, now_ms),
                        )
                        .expect("并发写入");
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("并发写入线程");
    }
    let store = shared.sqlite_store().expect("治理 store");
    for index in 100..132 {
        assert!(
            store
                .get_record(MemoryId(index as u64 + 1))
                .expect("读取")
                .is_some(),
            "并发写入后缺失记忆 {index}"
        );
    }
    println!("MEMBENCH stability ok=restart(24)+concurrent(32)");
}

#[test]
#[ignore = "性能基线：需显式设置 AXON_MEMORY_BENCH=1"]
fn memory_perf_bench() {
    if env::var("AXON_MEMORY_BENCH").as_deref() != Ok("1") {
        return;
    }
    let writes = env_usize("AXON_MEMORY_BENCH_WRITES", 96);
    let queries = env_usize("AXON_MEMORY_BENCH_QUERIES", 96);
    let dimension = env_usize("AXON_MEMORY_BENCH_DIM", 64);
    let root: PathBuf = env::var("AXON_MEMORY_BENCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| env::temp_dir().join("axon-memory-perf-bench"));
    let mut output = env::var("AXON_MEMORY_BENCH_OUT")
        .ok()
        .map(|path| fs::File::create(path).expect("创建压测输出文件"));

    let _ = fs::remove_dir_all(&root);
    let config = MemoryConfig::from_config_dir(&root, true, dimension).expect("Memory 配置");
    let orchestrator = MemoryOrchestrator::init(config).expect("初始化 Memory orchestrator");
    let scope = MemoryWriteScope {
        namespace_ref: "bench-namespace".to_owned(),
        repo_ref: Some("bench-repo".to_owned()),
        user_ref: None,
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1_700_000_000_000, |elapsed| elapsed.as_millis() as u64);
    let runtime = MemoryWriteTriggerRuntime;

    // 写入预热：让 schema、索引目录与 HNSW 镜像进入稳态，基线只测稳定读写循环。
    let warm = write_input(0, dimension, &scope, now_ms);
    runtime.trigger(&orchestrator, &warm).expect("预热写入");

    let mut write_us = Vec::with_capacity(writes);
    let mut write_ok = 0;
    for index in 1..=writes {
        let input = write_input(index, dimension, &scope, now_ms);
        let started = Instant::now();
        if runtime.trigger(&orchestrator, &input).is_ok() {
            write_ok += 1;
        }
        write_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    summarize("write", &mut write_us, write_ok, writes, &mut output);

    let store = orchestrator.sqlite_store().expect("打开治理 store");
    let persisted = (1..=writes)
        .filter(|index| {
            store
                .get_record(MemoryId(*index as u64 + 1))
                .is_ok_and(|item| item.is_some())
        })
        .count();
    assert_eq!(persisted, writes, "写入后治理记录数不一致");

    let mut text_us = Vec::with_capacity(queries);
    let mut text_ok = 0;
    for index in 1..=queries {
        let query = MemoryHybridQuery {
            query_text: format!("benchtoken{}", index % writes + 1),
            query_embedding: None,
            limit: 8,
            now_ms,
            scope: None,
            kinds: None,
            time_range: None,
        };
        let started = Instant::now();
        if orchestrator.hybrid_search(&query).is_ok() {
            text_ok += 1;
        }
        text_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    summarize("search_text", &mut text_us, text_ok, queries, &mut output);

    let mut hybrid_us = Vec::with_capacity(queries);
    let mut hybrid_ok = 0;
    let mut hybrid_hits = 0_usize;
    for index in 1..=queries {
        let query = MemoryHybridQuery {
            query_text: format!("benchtoken{}", index % writes + 1),
            query_embedding: Some(embedding(dimension, index % writes + 1)),
            limit: 8,
            now_ms,
            scope: None,
            kinds: None,
            time_range: None,
        };
        let started = Instant::now();
        if let Ok(hits) = orchestrator.hybrid_search(&query) {
            hybrid_ok += 1;
            hybrid_hits += hits.len();
        }
        hybrid_us.push(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    assert!(hybrid_hits > 0, "混合检索未返回任何命中");
    summarize(
        "search_hybrid",
        &mut hybrid_us,
        hybrid_ok,
        queries,
        &mut output,
    );

    let shared = Arc::new(orchestrator);
    let threads = 8_usize;
    let per_thread = (queries / threads).max(1);
    let started = Instant::now();
    let results: Vec<usize> = (0..threads)
        .map(|thread_id| {
            let orchestrator = Arc::clone(&shared);
            std::thread::spawn(move || {
                let mut hits_total = 0;
                for index in 0..per_thread {
                    let seed = thread_id * per_thread + index + 1;
                    let query = MemoryHybridQuery {
                        query_text: format!("benchtoken{}", seed % writes + 1),
                        query_embedding: Some(embedding(dimension, seed % writes + 1)),
                        limit: 8,
                        now_ms,
                        scope: None,
                        kinds: None,
                        time_range: None,
                    };
                    hits_total += orchestrator
                        .hybrid_search(&query)
                        .map_or(0, |hits| hits.len());
                }
                hits_total
            })
        })
        .map(|handle| handle.join().expect("并发检索线程"))
        .collect();
    let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let concurrent_total = threads * per_thread;
    let concurrent_rps = concurrent_total as f64 * 1_000_000.0 / elapsed_us as f64;
    let line = format!(
        "MEMBENCH search_concurrent ok={}/{} hits={} elapsed_us={elapsed_us} rps={concurrent_rps:.2}",
        results.iter().sum::<usize>().min(concurrent_total),
        concurrent_total,
        results.iter().sum::<usize>()
    );
    println!("{line}");
    if let Some(file) = output.as_mut() {
        use std::io::Write as _;
        let _ = writeln!(file, "{line}");
    }
}
