//! Memory 质量评估的 golden set 与任务断言用例。
//!
//! 从 `memory_quality.rs` 拆出：单文件 700 行上限是架构硬约束，
//! 用例与实现分离后两边都留出增长空间。

use super::*;

fn case(case_id: &str, task_assertions: Option<MemoryGoldenTaskAssertions>) -> MemoryGoldenCase {
    MemoryGoldenCase {
        case_id: case_id.to_owned(),
        query_text: format!("query-{case_id}"),
        expected_content_ref: format!("mem:{case_id}"),
        forbidden_content_refs: Vec::new(),
        task_assertions,
    }
}

fn hits(case_id: &str) -> MemoryGoldenCaseHits {
    MemoryGoldenCaseHits {
        case_id: case_id.to_owned(),
        hits: vec![MemoryGoldenHit {
            content_ref: format!("mem:{case_id}"),
            rank: 1,
            score_basis_points: 9_000,
        }],
    }
}

fn assertions(
    must_call: &[&str],
    must_not_call: &[&str],
    expected_verdict: Option<MemoryGoldenTaskVerdict>,
) -> MemoryGoldenTaskAssertions {
    MemoryGoldenTaskAssertions {
        must_call: must_call.iter().map(|value| (*value).to_owned()).collect(),
        must_not_call: must_not_call
            .iter()
            .map(|value| (*value).to_owned())
            .collect(),
        expected_verdict,
    }
}

fn observation(
    case_id: &str,
    called_tools: &[&str],
    verdict: Option<MemoryGoldenTaskVerdict>,
) -> MemoryGoldenTaskObservation {
    MemoryGoldenTaskObservation {
        case_id: case_id.to_owned(),
        called_tools: called_tools
            .iter()
            .map(|value| (*value).to_owned())
            .collect(),
        verdict,
    }
}

#[test]
fn retrieval_only_cases_report_no_task_rate() {
    let report = MemoryQualityEvaluationRuntime
        .evaluate_golden_set(&MemoryGoldenSetEvaluationInput {
            cases: vec![case("a", None)],
            hits_by_case: vec![hits("a")],
            task_observations: Vec::new(),
        })
        .expect("golden set 评估应成功");

    assert_eq!(report.expected_hits, 1);
    assert_eq!(report.task_cases, 0);
    assert_eq!(report.task_success_rate_basis_points, None);
    assert_eq!(report.case_results[0].task_passed, None);
}

#[test]
fn tool_sequence_mismatch_fails_task_without_touching_retrieval() {
    let report = MemoryQualityEvaluationRuntime
        .evaluate_golden_set(&MemoryGoldenSetEvaluationInput {
            cases: vec![case("a", Some(assertions(&["read_file"], &[], None)))],
            hits_by_case: vec![hits("a")],
            task_observations: vec![observation("a", &["shell_command"], None)],
        })
        .expect("golden set 评估应成功");

    assert_eq!(report.expected_hits, 1);
    assert_eq!(report.task_cases, 1);
    assert_eq!(report.task_successes, 0);
    assert_eq!(report.task_success_rate_basis_points, Some(0));
    assert_eq!(report.case_results[0].task_passed, Some(false));
}

#[test]
fn satisfied_assertions_and_verdict_pass_the_task() {
    let report = MemoryQualityEvaluationRuntime
        .evaluate_golden_set(&MemoryGoldenSetEvaluationInput {
            cases: vec![case(
                "a",
                Some(assertions(
                    &["read_file"],
                    &["shell_command"],
                    Some(MemoryGoldenTaskVerdict::Pass),
                )),
            )],
            hits_by_case: vec![hits("a")],
            task_observations: vec![observation(
                "a",
                &["read_file"],
                Some(MemoryGoldenTaskVerdict::Pass),
            )],
        })
        .expect("golden set 评估应成功");

    assert_eq!(report.task_successes, 1);
    assert_eq!(report.task_success_rate_basis_points, Some(10_000));
    assert_eq!(report.case_results[0].task_passed, Some(true));
}

#[test]
fn forbidden_tool_fails_the_task() {
    let report = MemoryQualityEvaluationRuntime
        .evaluate_golden_set(&MemoryGoldenSetEvaluationInput {
            cases: vec![case("a", Some(assertions(&[], &["shell_command"], None)))],
            hits_by_case: vec![hits("a")],
            task_observations: vec![observation("a", &["read_file", "shell_command"], None)],
        })
        .expect("golden set 评估应成功");

    assert_eq!(report.task_successes, 0);
    assert_eq!(report.case_results[0].task_passed, Some(false));
}

#[test]
fn missing_observation_fails_the_task() {
    let report = MemoryQualityEvaluationRuntime
        .evaluate_golden_set(&MemoryGoldenSetEvaluationInput {
            cases: vec![case("a", Some(assertions(&["read_file"], &[], None)))],
            hits_by_case: vec![hits("a")],
            task_observations: Vec::new(),
        })
        .expect("golden set 评估应成功");

    assert_eq!(report.task_cases, 1);
    assert_eq!(report.task_successes, 0);
    assert_eq!(report.case_results[0].task_passed, Some(false));
}
