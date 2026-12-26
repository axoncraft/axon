//! `axon memory bench`：在临时目录内构造合成记忆库并测算混合检索延迟分布（P50/P95/P99/max）。

use std::time::Instant;

use axon_domain::MemoryKind;
use axon_memory::{CardWriteDraft, MemoryHub, MemoryHybridQuery, MemoryHybridScope};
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

pub(crate) fn run_bench_in_dir(
    root: &std::path::Path,
    cards: usize,
    dim: usize,
    queries: usize,
) -> Result<serde_json::Value, String> {
    let hub = MemoryHub::for_axon_root(root.to_path_buf(), true, dim);
    let scope = MemoryHybridScope {
        user_ref: Some("bench".to_owned()),
        namespace_ref: "personal:bench".to_owned(),
    };
    let ts = now_ms();
    for i in 0..cards {
        let draft = CardWriteDraft {
            kind: MemoryKind::Preference,
            summary: format!("bench card {i} prefers concise rust diagnostics"),
            evidence: format!("bench evidence {i}"),
            title: Some(format!("bench-{i}")),
            trigger_cue: Some(format!("trigger {i}")),
            anti_pattern: None,
            tags: vec![format!("tag{}", i % 16)],
            body: None,
            supersedes_ids: Vec::new(),
            confidence_bp: 8_500,
            importance_bp: 8_000,
            source_session: None,
            palace_anchor: i % 50 == 0,
            depends_on: Vec::new(),
            derived_from: Vec::new(),
            caused_by: Vec::new(),
        };
        let outcome = hub
            .write_card_for_scope(
                MemoryKind::Preference,
                &scope,
                draft,
                ts + i as u64,
                None,
                None,
            )
            .map_err(|e| format!("写入基准卡片失败: {e}"))?;
        let vec = pseudo_vector(i + 1, dim);
        hub.vector_store().put(&outcome.card.uri, vec);
    }

    let compact_start = Instant::now();
    let compacted = hub.compact_all_libraries_force();
    let compact_ms = compact_start.elapsed().as_millis() as u64;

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
            now_ms: ts + cards as u64,
        };
        let start = Instant::now();
        let _hits = hub
            .personal_library()
            .map_err(|e| format!("打开个人库失败: {e}"))?
            .search(&query, Some(&qv), hub.vector_store());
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
        "compactedLibraries": compacted,
        "compactMs": compact_ms,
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
