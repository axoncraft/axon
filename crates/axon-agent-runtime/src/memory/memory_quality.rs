//! Memory 质量评估与离线 golden set 守门（基于 Markdown 卡片内核）。

use std::collections::{BTreeMap, BTreeSet};

use axon_domain::{AxonError, AxonResult, MemoryState};
use axon_memory::{
    MemoryArchiveStatus, MemoryCardRecord, MemoryHub, MemoryHybridQuery,
    MemoryRuntimeQualityReport, MemoryRuntimeQualityStore, MemoryVisibility, is_active_recallable,
};
use serde::{Deserialize, Serialize};

const MEMORY_DEFAULT_NAMESPACE_REF: &str = "memory-scope:local";

/// 最大污染率，单位 basis point。
pub const MEMORY_QUALITY_MAX_POLLUTION_BASIS_POINTS: u16 = 0;
/// 最大旧事实残留率，单位 basis point。
pub const MEMORY_QUALITY_MAX_STALE_FACT_BASIS_POINTS: u16 = 0;
/// 最大误召回风险率，单位 basis point。
pub const MEMORY_QUALITY_MAX_FALSE_RECALL_BASIS_POINTS: u16 = 500;
/// 最大活跃重复残留率，单位 basis point。
pub const MEMORY_QUALITY_MAX_DUPLICATE_ACTIVE_RESIDUAL_BASIS_POINTS: u16 = 0;
/// Golden set 最低通过率，单位 basis point。
pub const MEMORY_QUALITY_MIN_GOLDEN_PASS_BASIS_POINTS: u16 = 9_000;
/// Memory 质量评估通过原因。
pub const MEMORY_QUALITY_REASON_PASSED: &str = "memory quality gate passed";
/// Memory 质量评估失败原因。
pub const MEMORY_QUALITY_REASON_FAILED: &str = "memory quality gate failed";
/// Golden set 评估通过原因。
pub const MEMORY_QUALITY_GOLDEN_REASON_PASSED: &str = "memory golden set gate passed";
/// Golden set 评估失败原因。
pub const MEMORY_QUALITY_GOLDEN_REASON_FAILED: &str = "memory golden set gate failed";

/// Memory 质量评估输入。
#[derive(Debug, Clone)]
pub struct MemoryQualityEvaluationInput<'a> {
    /// Memory 编排器。
    pub orchestrator: &'a MemoryHub,
    /// 当前时间。
    pub now_ms: u64,
}

/// Memory 质量评估报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryQualityEvaluationReport {
    /// 总记录数。
    pub total_records: usize,
    /// 活跃记录数。
    pub active_records: usize,
    /// 污染记录数。
    pub pollution_records: usize,
    /// 旧事实残留记录数。
    pub stale_fact_residual_records: usize,
    /// 误召回风险记录数。
    pub false_recall_risk_records: usize,
    /// 活跃重复记录残留数。
    pub duplicate_active_residual_records: usize,
    /// 污染率，单位 basis point。
    pub pollution_basis_points: u16,
    /// 旧事实残留率，单位 basis point。
    pub stale_fact_basis_points: u16,
    /// 误召回风险率，单位 basis point。
    pub false_recall_basis_points: u16,
    /// 活跃重复残留率，单位 basis point。
    pub duplicate_active_residual_basis_points: u16,
    /// 运行时质量指标（来自 JSONL 观测聚合）。
    pub runtime: MemoryRuntimeQualityReport,
    /// 是否仍保持 ref-only。
    pub ref_only: bool,
    /// 争议/待复核卡片数（非锚点且有效置信度低于 0.4）。
    pub disputed_records: usize,
    /// 争议/待复核卡片占比（basis points）。
    pub disputed_basis_points: u16,
    /// 高曝光未引用卡片数（unreferenced_streak >= 10）。
    pub high_exposure_unreferenced_records: usize,
    /// 高曝光未引用卡片占比（basis points）。
    pub unreferenced_exposure_basis_points: u16,
    /// 存在负向置信度偏移的卡片数。
    pub negative_confidence_offset_records: usize,
    /// 已编目非文本模态卡片数。
    pub media_cataloged_records: usize,
    /// 携带图谱边的卡片数。
    pub graph_linked_records: usize,
    /// 无任何显式图谱边的活跃孤岛卡片数。
    pub orphan_active_records: usize,
    /// 活跃卡片图谱连通率（basis points）。
    pub graph_connectivity_basis_points: u16,
    /// Hebbian 共现记忆对数（count >= 2）。
    pub coactivation_pair_count: usize,
    /// 尚未解决的活跃极性矛盾卡对数。
    pub unresolved_contradiction_count: usize,
    /// 是否通过质量门禁。
    pub quality_gate_passed: bool,
    /// 报告原因。
    pub reason: &'static str,
}

/// 任务级终态判定；只接受外部可判定的结果，不采信模型自述。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MemoryGoldenTaskVerdict {
    /// 外部验证通过。
    Pass,
    /// 外部验证失败。
    Fail,
}

/// 任务级断言：检索命中之外，再核对这条记忆是否真的把任务做对。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryGoldenTaskAssertions {
    /// 必须被调用的工具名；空表示不限制。
    pub must_call: Vec<String>,
    /// 禁止调用的工具名；命中即判失败。
    pub must_not_call: Vec<String>,
    /// 外部可判定的终态；None 表示该样本只校验工具序列。
    pub expected_verdict: Option<MemoryGoldenTaskVerdict>,
}

/// 单条样本的任务级观测：由回放或人工盲评产出，不由被测系统自报。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryGoldenTaskObservation {
    /// 样本 ID。
    pub case_id: String,
    /// 实际调用过的工具名。
    pub called_tools: Vec<String>,
    /// 外部判定的终态。
    pub verdict: Option<MemoryGoldenTaskVerdict>,
}

/// Memory golden set 单条样本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryGoldenCase {
    /// 样本 ID。
    pub case_id: String,
    /// 查询文本。
    pub query_text: String,
    /// 期望命中的 content ref。
    pub expected_content_ref: String,
    /// 不允许命中的 content ref。
    pub forbidden_content_refs: Vec<String>,
    /// 任务级断言；None 表示该样本只计检索分。
    pub task_assertions: Option<MemoryGoldenTaskAssertions>,
}

/// Memory golden set 单条命中摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryGoldenHit {
    /// 命中的 content ref。
    pub content_ref: String,
    /// 排名，从 1 开始。
    pub rank: usize,
    /// 分数，单位 basis point。
    pub score_basis_points: u16,
}

/// Memory golden set 单条结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryGoldenCaseResult {
    /// 样本 ID。
    pub case_id: String,
    /// 查询文本。
    pub query_text: String,
    /// 期望命中的 content ref。
    pub expected_content_ref: String,
    /// 是否命中期望。
    pub expected_hit: bool,
    /// 是否命中禁召回项。
    pub forbidden_hit: bool,
    /// 期望命中排名。
    pub expected_rank: Option<usize>,
    /// 首条命中 content ref。
    pub top_content_ref: Option<String>,
    /// 任务级判定；None 表示该样本没有任务断言，不计入任务成功率。
    pub task_passed: Option<bool>,
}

/// Memory golden set 评估输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryGoldenSetEvaluationInput {
    /// 固定样本集合。
    pub cases: Vec<MemoryGoldenCase>,
    /// 每个 case 的实际召回命中。
    pub hits_by_case: Vec<MemoryGoldenCaseHits>,
    /// 每个 case 的任务级观测；缺观测视为任务失败，不默认通过。
    pub task_observations: Vec<MemoryGoldenTaskObservation>,
}

/// Memory golden set case 命中集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryGoldenCaseHits {
    /// 样本 ID。
    pub case_id: String,
    /// 实际召回命中。
    pub hits: Vec<MemoryGoldenHit>,
}

/// Memory golden set 评估报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryGoldenSetEvaluationReport {
    /// 样本数。
    pub total_cases: usize,
    /// 期望命中数。
    pub expected_hits: usize,
    /// 禁召回命中数。
    pub forbidden_hits: usize,
    /// 缺失结果数。
    pub missing_cases: usize,
    /// 通过率，单位 basis point。
    pub pass_basis_points: u16,
    /// 防踩坑命中数。
    pub avoidance_hits: usize,
    /// 防踩坑命中率，单位 basis point。
    pub avoidance_basis_points: u16,
    /// 是否通过 golden set 门禁。
    pub golden_gate_passed: bool,
    /// 每个 case 的详细结果。
    pub case_results: Vec<MemoryGoldenCaseResult>,
    /// 带任务断言的样本数。
    pub task_cases: usize,
    /// 任务级通过数。
    pub task_successes: usize,
    /// 任务成功率，单位 basis point；无任务断言样本时为 None，不是 0。
    pub task_success_rate_basis_points: Option<u16>,
    /// 报告原因。
    pub reason: &'static str,
}

/// Memory 质量评估 runtime。
#[derive(Debug, Default, Clone, Copy)]
pub struct MemoryQualityEvaluationRuntime;

impl MemoryQualityEvaluationRuntime {
    /// 对当前 Memory 卡片集合执行 O(n) 离线质量评估。
    pub fn evaluate(
        &self,
        input: &MemoryQualityEvaluationInput<'_>,
    ) -> AxonResult<MemoryQualityEvaluationReport> {
        if input.now_ms == 0 {
            return Err(AxonError::runtime_failure("Memory 质量评估输入无效"));
        }
        let records = input.orchestrator.list_timeline(
            None,
            MemoryArchiveStatus::All,
            None,
            MemoryVisibility::All,
            None,
            50_000,
            None,
        );
        let active_records = records
            .iter()
            .filter(|record| record.archived_at_ms.is_none())
            .count();
        let pollution_records = records.iter().filter(|record| is_polluted(record)).count();
        let stale_fact_residual_records = stale_fact_residual_count(&records, input.now_ms);
        let false_recall_risk_records = records
            .iter()
            .filter(|record| is_false_recall_risk(record, input.now_ms))
            .count();
        let duplicate_active_residual_records = duplicate_active_residual_count(&records);
        let ref_only = records
            .iter()
            .all(|record| !record.prompt_text_persisted && !record.raw_payload_persisted);
        let pollution_basis_points = rate_basis_points(pollution_records, records.len());
        let stale_fact_basis_points = rate_basis_points(stale_fact_residual_records, records.len());
        let false_recall_basis_points = rate_basis_points(false_recall_risk_records, records.len());
        let duplicate_active_residual_basis_points =
            rate_basis_points(duplicate_active_residual_records, records.len());
        let runtime = MemoryRuntimeQualityStore::open(&input.orchestrator.config())?.report()?;
        let disputed_records = records.iter().filter(|r| r.disputed).count();
        let disputed_basis_points = rate_basis_points(disputed_records, records.len());
        let high_exposure_unreferenced_records = records
            .iter()
            .filter(|r| r.unreferenced_streak >= 10)
            .count();
        let unreferenced_exposure_basis_points =
            rate_basis_points(high_exposure_unreferenced_records, records.len());
        let negative_confidence_offset_records = records
            .iter()
            .filter(|r| r.confidence_offset_bp < 0)
            .count();
        let media_cataloged_records = records
            .iter()
            .filter(|r| !r.modality.is_empty() && r.modality != "text")
            .count();
        let graph_linked_records = records.iter().filter(|r| r.graph_edge_count > 0).count();
        let active_linked = records
            .iter()
            .filter(|r| r.archived_at_ms.is_none() && r.graph_edge_count > 0)
            .count();
        let orphan_active_records = active_records.saturating_sub(active_linked);
        let graph_connectivity_basis_points = rate_basis_points(active_linked, active_records);
        let coactivation_pair_count = input.orchestrator.count_coactivation_pairs();
        let unresolved_contradiction_count = input.orchestrator.count_unresolved_contradictions();
        let quality_gate_passed = ref_only
            && pollution_basis_points == MEMORY_QUALITY_MAX_POLLUTION_BASIS_POINTS
            && stale_fact_basis_points == MEMORY_QUALITY_MAX_STALE_FACT_BASIS_POINTS
            && false_recall_basis_points <= MEMORY_QUALITY_MAX_FALSE_RECALL_BASIS_POINTS
            && duplicate_active_residual_basis_points
                == MEMORY_QUALITY_MAX_DUPLICATE_ACTIVE_RESIDUAL_BASIS_POINTS;
        Ok(MemoryQualityEvaluationReport {
            total_records: records.len(),
            active_records,
            pollution_records,
            stale_fact_residual_records,
            false_recall_risk_records,
            duplicate_active_residual_records,
            pollution_basis_points,
            stale_fact_basis_points,
            false_recall_basis_points,
            duplicate_active_residual_basis_points,
            runtime,
            ref_only,
            disputed_records,
            disputed_basis_points,
            high_exposure_unreferenced_records,
            unreferenced_exposure_basis_points,
            negative_confidence_offset_records,
            media_cataloged_records,
            graph_linked_records,
            orphan_active_records,
            graph_connectivity_basis_points,
            coactivation_pair_count,
            unresolved_contradiction_count,
            quality_gate_passed,
            reason: if quality_gate_passed {
                MEMORY_QUALITY_REASON_PASSED
            } else {
                MEMORY_QUALITY_REASON_FAILED
            },
        })
    }

    /// 对固定查询集合执行 golden set 质量评估。
    pub fn evaluate_golden_set(
        &self,
        input: &MemoryGoldenSetEvaluationInput,
    ) -> AxonResult<MemoryGoldenSetEvaluationReport> {
        validate_golden_set(input)?;
        let hits_by_case: BTreeMap<String, &MemoryGoldenCaseHits> = input
            .hits_by_case
            .iter()
            .map(|case_hits| (case_hits.case_id.clone(), case_hits))
            .collect();
        let task_observations: BTreeMap<String, &MemoryGoldenTaskObservation> = input
            .task_observations
            .iter()
            .map(|observation| (observation.case_id.clone(), observation))
            .collect();
        let mut expected_hits = 0usize;
        let mut forbidden_hits = 0usize;
        let mut missing_cases = 0usize;
        let mut case_results = Vec::with_capacity(input.cases.len());
        let mut task_cases = 0usize;
        let mut task_successes = 0usize;

        for case in &input.cases {
            let Some(case_hits) = hits_by_case.get(&case.case_id) else {
                missing_cases = missing_cases.saturating_add(1);
                let result = missing_case_result(case);
                if let Some(passed) = result.task_passed {
                    task_cases = task_cases.saturating_add(1);
                    if passed {
                        task_successes = task_successes.saturating_add(1);
                    }
                }
                case_results.push(result);
                continue;
            };
            let expected_rank = expected_rank(case, &case_hits.hits);
            let forbidden_hit = has_forbidden_hit(case, &case_hits.hits);
            let task_verdict = task_passed(case, task_observations.get(&case.case_id).copied());
            if expected_rank.is_some() {
                expected_hits = expected_hits.saturating_add(1);
            }
            if forbidden_hit {
                forbidden_hits = forbidden_hits.saturating_add(1);
            }
            if let Some(passed) = task_verdict {
                task_cases = task_cases.saturating_add(1);
                if passed {
                    task_successes = task_successes.saturating_add(1);
                }
            }
            case_results.push(MemoryGoldenCaseResult {
                case_id: case.case_id.clone(),
                query_text: case.query_text.clone(),
                expected_content_ref: case.expected_content_ref.clone(),
                expected_hit: expected_rank.is_some(),
                forbidden_hit,
                expected_rank,
                top_content_ref: case_hits.hits.first().map(|hit| hit.content_ref.clone()),
                task_passed: task_verdict,
            });
        }

        let pass_basis_points = rate_basis_points(
            expected_hits.saturating_sub(forbidden_hits.saturating_add(missing_cases)),
            input.cases.len(),
        );
        let avoidance_hits = input.cases.len().saturating_sub(forbidden_hits);
        let avoidance_basis_points = rate_basis_points(avoidance_hits, input.cases.len());
        let golden_gate_passed = forbidden_hits == 0
            && missing_cases == 0
            && pass_basis_points >= MEMORY_QUALITY_MIN_GOLDEN_PASS_BASIS_POINTS;
        let task_success_rate_basis_points =
            (task_cases > 0).then(|| rate_basis_points(task_successes, task_cases));
        Ok(MemoryGoldenSetEvaluationReport {
            total_cases: input.cases.len(),
            expected_hits,
            forbidden_hits,
            missing_cases,
            pass_basis_points,
            avoidance_hits,
            avoidance_basis_points,
            golden_gate_passed,
            case_results,
            task_cases,
            task_successes,
            task_success_rate_basis_points,
            reason: if golden_gate_passed {
                MEMORY_QUALITY_GOLDEN_REASON_PASSED
            } else {
                MEMORY_QUALITY_GOLDEN_REASON_FAILED
            },
        })
    }

    /// 按给定搜索闭包计算 golden set 的命中（供 CLI 用真实检索执行 golden 集）。
    pub fn evaluate_golden_with_search<F>(
        &self,
        cases: Vec<MemoryGoldenCase>,
        task_observations: Vec<MemoryGoldenTaskObservation>,
        search: F,
    ) -> AxonResult<MemoryGoldenSetEvaluationReport>
    where
        F: Fn(&str) -> Vec<MemoryGoldenHit>,
    {
        let hits_by_case = cases
            .iter()
            .map(|case| MemoryGoldenCaseHits {
                case_id: case.case_id.clone(),
                hits: search(&case.query_text),
            })
            .collect();
        self.evaluate_golden_set(&MemoryGoldenSetEvaluationInput {
            cases,
            hits_by_case,
            task_observations,
        })
    }
}

fn missing_case_result(case: &MemoryGoldenCase) -> MemoryGoldenCaseResult {
    MemoryGoldenCaseResult {
        case_id: case.case_id.clone(),
        query_text: case.query_text.clone(),
        expected_content_ref: case.expected_content_ref.clone(),
        expected_hit: false,
        forbidden_hit: false,
        expected_rank: None,
        top_content_ref: None,
        task_passed: task_passed(case, None),
    }
}

fn task_passed(
    case: &MemoryGoldenCase,
    observation: Option<&MemoryGoldenTaskObservation>,
) -> Option<bool> {
    let assertions = case.task_assertions.as_ref()?;
    let Some(observation) = observation else {
        return Some(false);
    };
    let called = |tool: &str| observation.called_tools.iter().any(|value| value == tool);
    if !assertions.must_call.iter().all(|tool| called(tool))
        || assertions.must_not_call.iter().any(|tool| called(tool))
    {
        return Some(false);
    }
    match assertions.expected_verdict {
        None => Some(true),
        Some(expected) => Some(observation.verdict == Some(expected)),
    }
}

fn expected_rank(case: &MemoryGoldenCase, hits: &[MemoryGoldenHit]) -> Option<usize> {
    hits.iter()
        .find(|hit| hit.content_ref == case.expected_content_ref)
        .map(|hit| hit.rank)
}

fn has_forbidden_hit(case: &MemoryGoldenCase, hits: &[MemoryGoldenHit]) -> bool {
    hits.iter().any(|hit| {
        case.forbidden_content_refs
            .iter()
            .any(|forbidden| forbidden == &hit.content_ref)
    })
}

fn validate_golden_set(input: &MemoryGoldenSetEvaluationInput) -> AxonResult<()> {
    if input.cases.is_empty() {
        return Err(AxonError::invalid_input("golden set 不能为空"));
    }
    let mut seen = BTreeSet::new();
    for case in &input.cases {
        if case.case_id.trim().is_empty()
            || case.query_text.trim().is_empty()
            || case.expected_content_ref.trim().is_empty()
        {
            return Err(AxonError::invalid_input("golden set 样本字段不能为空"));
        }
        if !seen.insert(case.case_id.as_str()) {
            return Err(AxonError::invalid_input("golden set case_id 不得重复"));
        }
    }
    Ok(())
}

fn is_polluted(record: &MemoryCardRecord) -> bool {
    record.prompt_text_persisted
        || record.raw_payload_persisted
        || record.remote_write_allowed
        || (record.archived_at_ms.is_none()
            && matches!(
                record.record.state,
                MemoryState::Archived | MemoryState::Superseded
            ))
}

fn stale_fact_residual_count(records: &[MemoryCardRecord], now_ms: u64) -> usize {
    let expired_active = records
        .iter()
        .filter(|record| {
            record.archived_at_ms.is_none()
                && record
                    .ttl_expires_at_ms
                    .is_some_and(|expires_at_ms| expires_at_ms <= now_ms)
        })
        .count();
    expired_active.saturating_add(conflicting_active_residual_count(records))
}

fn conflicting_active_residual_count(records: &[MemoryCardRecord]) -> usize {
    let mut grouped = BTreeMap::<String, Vec<String>>::new();
    for record in records.iter().filter(|record| is_active_recallable(record)) {
        let Some(key) = scoped_evidence_key(record) else {
            continue;
        };
        let Some(content_ref) = record.record.content_ref.clone() else {
            continue;
        };
        grouped.entry(key).or_default().push(content_ref);
    }
    grouped
        .into_values()
        .filter(|content_refs| {
            content_refs
                .first()
                .is_some_and(|first| content_refs.iter().any(|value| value != first))
        })
        .map(|content_refs| content_refs.len().saturating_sub(1))
        .sum()
}

fn duplicate_active_residual_count(records: &[MemoryCardRecord]) -> usize {
    let mut grouped = BTreeMap::<String, usize>::new();
    for record in records.iter().filter(|record| is_active_recallable(record)) {
        if let Some(content_ref) = record.record.content_ref.clone() {
            *grouped.entry(content_ref).or_default() += 1;
        }
    }
    grouped
        .into_values()
        .filter(|count| *count > 1)
        .map(|count| count.saturating_sub(1))
        .sum()
}

fn is_false_recall_risk(record: &MemoryCardRecord, now_ms: u64) -> bool {
    let source = record.record.source_trace.as_ref();
    is_active_recallable(record)
        && record
            .ttl_expires_at_ms
            .is_none_or(|expires_at_ms| expires_at_ms > now_ms)
        && source
            .and_then(|trace| trace.evidence_ref.as_ref())
            .is_none_or(|value| value.trim().is_empty())
        && source.is_none_or(|trace| trace.summary.trim().is_empty())
}

fn scoped_evidence_key(record: &MemoryCardRecord) -> Option<String> {
    let source = record.record.source_trace.as_ref()?;
    let evidence_key = source
        .evidence_ref
        .as_ref()
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .or_else(|| (!source.summary.trim().is_empty()).then(|| source.summary.clone()))?;
    Some(format!(
        "{}:{}:{}:{:?}:{}:{}:{evidence_key}",
        record
            .namespace_ref
            .as_deref()
            .unwrap_or(MEMORY_DEFAULT_NAMESPACE_REF),
        record.repo_ref.as_deref().unwrap_or("repo-scope:any"),
        record.user_ref.as_deref().unwrap_or("user-scope:any"),
        source.origin,
        source.session_id.map_or(0, |id| id.0),
        source.cell_id.map_or(0, |id| id.0)
    ))
}

fn rate_basis_points(count: usize, total: usize) -> u16 {
    if total == 0 {
        return 0;
    }
    u16::try_from((count.saturating_mul(10_000) / total).min(10_000)).unwrap_or(u16::MAX)
}

/// 供外部按卡片库执行一次检索并映射为 golden 命中。
pub fn search_golden_hits(hub: &MemoryHub, query: &str, limit: usize) -> Vec<MemoryGoldenHit> {
    hub.all_libraries_including_registered()
        .into_iter()
        .flat_map(|lib| {
            lib.search(
                &MemoryHybridQuery {
                    query_text: query.to_owned(),
                    query_embedding: None,
                    limit,
                    now_ms: crate_now_ms(),
                    scope: None,
                    kinds: None,
                    time_range: None,
                    max_tokens: None,
                    modality: None,
                },
                None,
                hub.vector_store(),
            )
        })
        .collect::<Vec<_>>()
        .into_iter()
        .take(limit)
        .enumerate()
        .filter_map(|(idx, hit)| {
            hit.record
                .record
                .content_ref
                .map(|content_ref| MemoryGoldenHit {
                    content_ref,
                    rank: idx + 1,
                    score_basis_points: hit.score_basis_points,
                })
        })
        .collect()
}

fn crate_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
#[path = "memory_quality_tests.rs"]
mod tests;
