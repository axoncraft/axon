//! `axon memory bench`：在临时目录内并行直写合成 `.md` 卡片并测算全量扫描、压实、冷启动与检索延迟分布。

use std::time::Instant;

use axon_memory::{MemoryHub, MemoryHybridQuery, MemoryHybridScope};
use clap::Args;
use serde_json::json;

use crate::{CliRunResult, OutputFormat};

use super::{now_ms, render::render_value};

/// `axon memory bench` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemoryBenchCommand {
    /// 合成卡片数量（默认 1000，范围 1..=50000）。
    #[arg(long, default_value_t = 1_000)]
    pub cards: usize,
    /// 向量维度（默认 128，范围 8..=3072）。
    #[arg(long, default_value_t = 128)]
    pub dim: usize,
    /// 执行检索次数（默认 200，范围 1..=5000）。
    #[arg(long, default_value_t = 200)]
    pub queries: usize,
}

fn pseudo_vector(seed: usize, dim: usize) -> Vec<f32> {
    let mut v = Vec::with_capacity(dim);
    let mut norm_sq = 0.0_f32;
    for d in 0..dim {
        let x = ((seed * 31 + d * 17) as f32 * 0.073).sin();
        norm_sq += x * x;
        v.push(x);
    }
    let norm = norm_sq.sqrt().max(1e-6);
    for x in &mut v {
        *x /= norm;
    }
    v
}

pub(super) fn run_memory_bench(format: OutputFormat, command: &MemoryBenchCommand) -> CliRunResult {
    let cards = command.cards.clamp(1, 50_000);
    let dim = command.dim.clamp(8, 3_072);
    let queries = command.queries.clamp(1, 5_000);

    let tmp_dir = std::env::temp_dir().join(format!(
        "axon-memory-bench-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let result = run_bench_in_dir(&tmp_dir, cards, dim, queries);
    let _ = std::fs::remove_dir_all(&tmp_dir);

    match result {
        Ok(payload) => render_value(format, &payload),
        Err(err) => crate::management_commands::cli_error(err),
    }
}

fn write_synthetic_cards_parallel(
    cards_dir: &std::path::Path,
    cards: usize,
    ts: u64,
) -> Result<(), String> {
    std::fs::create_dir_all(cards_dir).map_err(|e| format!("创建基准卡片目录失败: {e}"))?;
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(cards.max(1));
    let chunk = cards.div_ceil(threads);
    std::thread::scope(|s| -> Result<(), String> {
        let mut handles = Vec::with_capacity(threads);
        for tid in 0..threads {
            let start = tid * chunk;
            let end = (start + chunk).min(cards);
            if start >= end {
                continue;
            }
            handles.push(s.spawn(move || -> Result<(), String> {
                for i in start..end {
                    let card_id = 10_000_u64 + i as u64;
                    let anchor = i % 50 == 0;
                    let tag = format!("tag{}", i % 16);
                    let ts_i = ts + i as u64;
                    let raw = format!(
                        "---\ncard_id: \"{card_id}\"\nuri: \"mem://p/bench-{i}\"\ntitle: \"bench-{i}\"\nsummary: \"bench card {i} prefers concise rust diagnostics\"\ntrigger_cue: \"trigger {i}\"\nanti_pattern: \"\"\nkind: preference\ntags: [\"{tag}\"]\narchived: false\npalace_anchor: {anchor}\ndepends_on: []\nderived_from: []\ncaused_by: []\nconfidence_bp: 8500\nimportance_bp: 8000\nsupersedes: []\nsuperseded_by: \"\"\nnamespace_ref: \"personal:bench\"\nworkspace_root: \"\"\nuser_ref: \"bench\"\nsource_origin: \"agent_user_context\"\nsource_session: \"\"\ncreated_at_ms: {ts_i}\nupdated_at_ms: {ts_i}\n---\n\n<!-- embedding-status: disabled -->\n\n## 证据\n\nbench evidence {i}\n"
                    );
                    let path = cards_dir.join(format!("bench-{i}.md"));
                    std::fs::write(&path, raw)
                        .map_err(|e| format!("写入基准卡片 {i} 失败: {e}"))?;
                }
                Ok(())
            }));
        }
        for h in handles {
            h.join().map_err(|_| "基准写入线程异常退出".to_owned())??;
        }
        Ok(())
    })
}

pub(crate) fn run_bench_in_dir(
    root: &std::path::Path,
    cards: usize,
    dim: usize,
    queries: usize,
) -> Result<serde_json::Value, String> {
    let ts = now_ms();
    let cards_dir = root.join("memory").join("cards").join("preference");
    write_synthetic_cards_parallel(&cards_dir, cards, ts)?;

    let scan_start = Instant::now();
    let hub = MemoryHub::for_axon_root(root.to_path_buf(), true, dim);
    let lib = hub
        .personal_library()
        .map_err(|e| format!("打开个人库失败: {e}"))?;
    let scan_ms = scan_start.elapsed().as_millis() as u64;
    let loaded_cards = lib.snapshot().cards_by_path.len();
    if loaded_cards != cards {
        return Err(format!(
            "基准加载卡片数不一致: loaded={loaded_cards} expected={cards}"
        ));
    }

    for i in 0..cards {
        let vec = pseudo_vector(i + 1, dim);
        hub.vector_store().put(&format!("mem://p/bench-{i}"), vec);
    }

    let compact_start = Instant::now();
    let compacted = hub.compact_all_libraries_force();
    let compact_ms = compact_start.elapsed().as_millis() as u64;

    let sq8_bytes = std::fs::read_to_string(lib.library_root.join(".index").join("CURRENT"))
        .ok()
        .and_then(|cur| {
            let gen_name = cur.split_whitespace().next()?.to_owned();
            std::fs::metadata(
                lib.library_root
                    .join(".index")
                    .join(gen_name)
                    .join("vectors_sq8.bin"),
            )
            .ok()
            .map(|m| m.len())
        })
        .unwrap_or(0);

    let t0 = Instant::now();
    let _snap = axon_memory::retrieval::sidecar_snapshot::IndexSnapshot::open_from_current(
        &lib.library_root,
    );
    let cold_open_us = t0.elapsed().as_micros() as u64;

    let scope = MemoryHybridScope {
        user_ref: Some("bench".to_owned()),
        namespace_ref: "personal:bench".to_owned(),
    };
    let first_qv = pseudo_vector(9_999, dim);
    let first_query = MemoryHybridQuery {
        query_text: "concise rust tag0".to_owned(),
        query_embedding: None,
        scope: Some(scope.clone()),
        kinds: None,
        time_range: None,
        limit: 8,
        max_tokens: Some(800),
        modality: None,
        now_ms: ts + cards as u64,
    };
    let fq_start = Instant::now();
    let _ = lib.search(&first_query, Some(&first_qv), hub.vector_store());
    let first_query_us = fq_start.elapsed().as_micros() as u64;

    let mut samples_us = Vec::with_capacity(queries);
    for q in 0..queries {
        let qv = pseudo_vector(q + 10_000, dim);
        let query = MemoryHybridQuery {
            query_text: format!("concise rust tag{}", q % 16),
            query_embedding: None,
            scope: Some(scope.clone()),
            kinds: None,
            time_range: None,
            limit: 8,
            max_tokens: Some(800),
            modality: None,
            now_ms: ts + cards as u64,
        };
        let start = Instant::now();
        let _hits = lib.search(&query, Some(&qv), hub.vector_store());
        samples_us.push(start.elapsed().as_micros() as u64);
    }
    samples_us.sort_unstable();
    let pct = |p: f64| -> u64 {
        let idx = (((samples_us.len() - 1) as f64) * p).round() as usize;
        samples_us[idx.min(samples_us.len() - 1)]
    };
    let mean_us = if samples_us.is_empty() {
        0
    } else {
        samples_us.iter().sum::<u64>() / samples_us.len() as u64
    };
    Ok(json!({
        "status": "memory_bench_ok",
        "cards": cards,
        "dim": dim,
        "queries": queries,
        "scanMs": scan_ms,
        "compactedLibraries": compacted,
        "compactMs": compact_ms,
        "coldOpenUs": cold_open_us,
        "firstQueryUs": first_query_us,
        "sq8Bytes": sq8_bytes,
        "p50Us": pct(0.50),
        "p95Us": pct(0.95),
        "p99Us": pct(0.99),
        "maxUs": samples_us.last().copied().unwrap_or(0),
        "meanUs": mean_us,
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn memory_bench_runs_in_isolated_temp_dir() {
        let tmp = std::env::temp_dir().join(format!(
            "axon-mem-bench-unit-{}-{}",
            std::process::id(),
            super::now_ms()
        ));
        let _ = std::fs::create_dir_all(&tmp);
        let out = super::run_bench_in_dir(&tmp, 32, 32, 5).expect("基准应成功");
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(out["status"], "memory_bench_ok");
        assert_eq!(out["cards"], 32);
        assert_eq!(out["queries"], 5);
    }
}
