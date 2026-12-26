use std::path::PathBuf;

use axon_agent_runtime::{
    MemoryGoldenCase, MemoryGoldenHit, MemoryGoldenTaskAssertions, MemoryGoldenTaskObservation,
    MemoryQualityEvaluationInput, MemoryQualityEvaluationRuntime,
};
use axon_memory::MemoryHybridQuery;
use clap::Args;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    CliRunResult, OutputFormat,
    management_commands::{cli_error, json_result},
};

use super::render::render_value;
use super::{MemoryCliContext, now_ms};

const MEMORY_QUALITY_DEFAULT_GOLDEN_SET_NAME: &str = "memory-golden-set.json";

/// `axon memory quality` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemoryQualityCommand {
    /// Golden set JSON 文件路径。
    #[arg(long)]
    pub golden_set: Option<PathBuf>,
    /// 任务级观测 JSON 文件路径；不提供时任务指标为 n/a。
    #[arg(long)]
    pub task_observations: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryGoldenSetFile {
    cases: Vec<MemoryGoldenCaseFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryGoldenCaseFile {
    case_id: String,
    query_text: String,
    expected_content_ref: String,
    #[serde(default)]
    forbidden_content_refs: Vec<String>,
    #[serde(default)]
    task_assertions: Option<MemoryGoldenTaskAssertions>,
}

pub(super) fn run_memory_quality(
    format: OutputFormat,
    context: &MemoryCliContext,
    command: &MemoryQualityCommand,
) -> CliRunResult {
    let now = now_ms();
    let report = match MemoryQualityEvaluationRuntime.evaluate(&MemoryQualityEvaluationInput {
        orchestrator: &context.orchestrator,
        now_ms: now,
    }) {
        Ok(report) => report,
        Err(error) => return cli_error(error.to_string()),
    };
    let mut payload = json!({
        "status": "memory_quality_ready",
        "memoryDir": super::display_path(&context.orchestrator.config().memory_dir),
        "generatedAtMs": now,
        "totalRecords": report.total_records,
        "activeRecords": report.active_records,
        "pollutionRecords": report.pollution_records,
        "staleFactResidualRecords": report.stale_fact_residual_records,
        "falseRecallRiskRecords": report.false_recall_risk_records,
        "duplicateActiveResidualRecords": report.duplicate_active_residual_records,
        "pollutionBasisPoints": report.pollution_basis_points,
        "staleFactBasisPoints": report.stale_fact_basis_points,
        "falseRecallBasisPoints": report.false_recall_basis_points,
        "duplicateActiveResidualBasisPoints": report.duplicate_active_residual_basis_points,
        "runtime": report.runtime,
        "refOnly": report.ref_only,
        "disputedRecords": report.disputed_records,
        "disputedBasisPoints": report.disputed_basis_points,
        "highExposureUnreferencedRecords": report.high_exposure_unreferenced_records,
        "unreferencedExposureBasisPoints": report.unreferenced_exposure_basis_points,
        "negativeConfidenceOffsetRecords": report.negative_confidence_offset_records,
        "mediaCatalogedRecords": report.media_cataloged_records,
        "graphLinkedRecords": report.graph_linked_records,
        "orphanActiveRecords": report.orphan_active_records,
        "graphConnectivityBasisPoints": report.graph_connectivity_basis_points,
        "coactivationPairCount": report.coactivation_pair_count,
        "unresolvedContradictionCount": report.unresolved_contradiction_count,
        "qualityGatePassed": report.quality_gate_passed,
        "reason": report.reason,
    });

    let golden_path = command.golden_set.clone().or_else(|| {
        let default_path = context
            .axon_root
            .join("data")
            .join(MEMORY_QUALITY_DEFAULT_GOLDEN_SET_NAME);
        default_path.exists().then_some(default_path)
    });
    if let Some(path) = golden_path {
        match read_golden_set(&path) {
            Ok(cases) => {
                let task_observations = match command.task_observations.as_ref() {
                    Some(p) => match fs_read_observations(p) {
                        Ok(obs) => obs,
                        Err(error) => return cli_error(error),
                    },
                    None => Vec::new(),
                };
                match MemoryQualityEvaluationRuntime.evaluate_golden_set(
                    &axon_agent_runtime::MemoryGoldenSetEvaluationInput {
                        cases: cases.clone(),
                        hits_by_case: cases
                            .iter()
                            .map(|case| {
                                let limit = 20;
                                let hits = hub_golden_search(
                                    &context.orchestrator,
                                    &case.query_text,
                                    limit,
                                );
                                axon_agent_runtime::MemoryGoldenCaseHits {
                                    case_id: case.case_id.clone(),
                                    hits,
                                }
                            })
                            .collect(),
                        task_observations,
                    },
                ) {
                    Ok(golden) => {
                        let case_results: Vec<Value> = golden
                            .case_results
                            .iter()
                            .map(|r| {
                                json!({
                                    "caseId": r.case_id,
                                    "queryText": r.query_text,
                                    "expectedContentRef": r.expected_content_ref,
                                    "expectedHit": r.expected_hit,
                                    "forbiddenHit": r.forbidden_hit,
                                    "expectedRank": r.expected_rank,
                                    "topContentRef": r.top_content_ref,
                                    "taskPassed": r.task_passed,
                                })
                            })
                            .collect();
                        let golden_view = json!({
                            "totalCases": golden.total_cases,
                            "expectedHits": golden.expected_hits,
                            "forbiddenHits": golden.forbidden_hits,
                            "missingCases": golden.missing_cases,
                            "passBasisPoints": golden.pass_basis_points,
                            "avoidanceHits": golden.avoidance_hits,
                            "avoidanceBasisPoints": golden.avoidance_basis_points,
                            "goldenGatePassed": golden.golden_gate_passed,
                            "caseResults": case_results,
                            "taskCases": golden.task_cases,
                            "taskSuccesses": golden.task_successes,
                            "taskSuccessRateBasisPoints": golden.task_success_rate_basis_points,
                            "reason": golden.reason,
                        });
                        if let Some(map) = payload.as_object_mut() {
                            map.insert("golden".to_owned(), golden_view);
                            map.insert(
                                "goldenGatePassed".to_owned(),
                                Value::Bool(golden.golden_gate_passed),
                            );
                        }
                    }
                    Err(error) => return cli_error(error.to_string()),
                }
            }
            Err(error) => return cli_error(error),
        }
    }

    match format {
        OutputFormat::Json => json_result(&payload),
        _ => render_value(format, &payload),
    }
}

fn hub_golden_search(
    hub: &axon_memory::MemoryHub,
    query: &str,
    limit: usize,
) -> Vec<MemoryGoldenHit> {
    let mut all: Vec<(u16, String, u16)> = Vec::new();
    for lib in hub.all_libraries_including_registered() {
        for hit in lib.search(
            &MemoryHybridQuery {
                query_text: query.to_owned(),
                query_embedding: None,
                limit,
                now_ms: now_ms(),
                scope: None,
                kinds: None,
                time_range: None,
                max_tokens: None,
                modality: None,
            },
            None,
            hub.vector_store(),
        ) {
            if let Some(content_ref) = hit.record.record.content_ref.clone() {
                all.push((
                    hit.score_basis_points,
                    content_ref,
                    hit.record.decayed_score_basis_points,
                ));
            }
        }
    }
    all.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.2.cmp(&a.2)));
    all.into_iter()
        .take(limit)
        .enumerate()
        .map(|(idx, (_, content_ref, score))| MemoryGoldenHit {
            content_ref,
            rank: idx + 1,
            score_basis_points: score,
        })
        .collect()
}

fn read_golden_set(path: &std::path::Path) -> Result<Vec<MemoryGoldenCase>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|_| "无法读取 Memory golden set 文件".to_owned())?;
    let file: MemoryGoldenSetFile =
        serde_json::from_str(&text).map_err(|_| "Memory golden set JSON 无效".to_owned())?;
    Ok(file
        .cases
        .into_iter()
        .map(|c| MemoryGoldenCase {
            case_id: c.case_id,
            query_text: c.query_text,
            expected_content_ref: c.expected_content_ref,
            forbidden_content_refs: c.forbidden_content_refs,
            task_assertions: c.task_assertions,
        })
        .collect())
}

fn fs_read_observations(
    path: &std::path::Path,
) -> Result<Vec<MemoryGoldenTaskObservation>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|_| "无法读取 Memory 任务观测文件".to_owned())?;
    serde_json::from_str(&text).map_err(|_| "Memory 任务观测 JSON 无效".to_owned())
}
