//! 本地性能基准（不进 CI 硬墙钟门禁）：`cargo test -p axon-memory --release --test sidecar_bench -- --ignored --nocapture`。

use std::path::Path;
use std::time::Instant;

use axon_memory::{LibraryRuntime, MemoryHybridQuery, MemoryHybridScope};

fn write_md_direct(root: &Path, i: usize) {
    let dir = root.join("cards").join("knowledge");
    std::fs::create_dir_all(&dir).unwrap();
    let ts = 1_790_000_000_000 + i as u64;
    let raw = format!(
        "---\ncard_id: \"{id}\"\nuri: \"mem://w/bench/{i}\"\nsummary: \"向量检索 调优经验 编号 bench{i} token\"\nkind: knowledge\nnamespace_ref: \"workspace:bench\"\ncreated_at_ms: {ts}\nupdated_at_ms: {ts}\ntitle: \"bench title {i}\"\ntrigger_cue: \"性能基准查询优化\"\ntags: [\"bench\", \"group{g}\"]\npalace_anchor: {anchor}\nconfidence_bp: 8500\nimportance_bp: 8500\n---\n\n<!-- embedding-status: disabled -->\n\n向量检索调优经验\n\n## 证据\n\nbench evidence case {i}\n",
        id = 10_000 + i,
        g = i % 20,
        anchor = i.is_multiple_of(100),
    );
    std::fs::write(dir.join(format!("card-{i}.md")), raw).unwrap();
}

fn run_bench(n: usize) {
    let dir = tempfile::tempdir().unwrap();
    let lib_root = dir.path().join("lib");
    for i in 0..n {
        write_md_direct(&lib_root, i);
    }
    let vec_store = std::sync::Arc::new(axon_memory::embedding::MemoryVectorStore::default());
    for i in 0..n {
        let mut v = vec![0.0_f32; 256];
        for (j, item) in v.iter_mut().enumerate() {
            *item = ((i * 31 + j * 17) % 97) as f32 / 97.0;
        }
        vec_store.put(&format!("mem://w/bench/{i}"), v);
    }
    let lib = LibraryRuntime::open(lib_root, false).unwrap();
    lib.attach_vector_store(std::sync::Arc::clone(&vec_store));
    assert!(lib.compact_now(true).unwrap());

    let mut qv = vec![0.0_f32; 256];
    for (j, item) in qv.iter_mut().enumerate() {
        *item = ((j * 17 + 31) % 97) as f32 / 97.0;
    }
    let query = MemoryHybridQuery {
        query_text: "向量检索".to_owned(),
        query_embedding: Some(qv.clone()),
        limit: 10,
        now_ms: 1_790_100_000_000,
        scope: Some(MemoryHybridScope {
            user_ref: None,
            namespace_ref: "workspace:bench".to_owned(),
        }),
        kinds: None,
        time_range: None,
        max_tokens: Some(1_800),
        modality: None,
    };
    for _ in 0..100 {
        let _ = lib.search(&query, Some(&qv), &vec_store);
    }
    let mut samples_ms = Vec::with_capacity(2_000);
    for _ in 0..2_000 {
        let t0 = Instant::now();
        let hits = lib.search(&query, Some(&qv), &vec_store);
        assert!(!hits.is_empty());
        samples_ms.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }
    samples_ms.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f64| samples_ms[((samples_ms.len() - 1) as f64 * p).round() as usize];
    println!(
        "BENCH sidecar n={n}: P50={:.3}ms P95={:.3}ms P99={:.3}ms max={:.3}ms",
        pct(0.50),
        pct(0.95),
        pct(0.99),
        samples_ms.last().copied().unwrap_or(0.0)
    );
}

#[test]
#[ignore = "local perf benchmark, run explicitly in release"]
fn bench_291_cards_p99() {
    run_bench(291);
}

#[test]
#[ignore = "local perf benchmark, run explicitly in release"]
fn bench_5000_cards_p99() {
    run_bench(5_000);
}
