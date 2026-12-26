use std::path::Path;

use axon_agent_runtime::{
    MemoryAutonomyFeedbackInput, MemoryAutonomyFeedbackReport, MemoryAutonomyFeedbackRuntime,
};
use axon_config::AxonConfig;
use axon_memory::{MemoryCardRecord, MemoryHub, global_stats};

use super::{RunRequest, run_execution::now_ms, run_memory_usefulness::RunMemoryUsefulnessEvent};

pub(super) fn apply_memory_autonomy_feedback(
    config_path: &Path,
    config: &AxonConfig,
    request: &RunRequest,
    usefulness: Option<&RunMemoryUsefulnessEvent>,
    run_completed: bool,
) -> Option<MemoryAutonomyFeedbackReport> {
    match run_feedback(config_path, config, request, usefulness, run_completed) {
        Ok(report) => {
            record_governance(
                config_path,
                usefulness,
                run_completed,
                Some(&report),
                "applied",
            );
            Some(report)
        }
        Err(skip) => {
            // 常规路径（无可用性事件 / 无召回）不落样本：日配额共享，
            // 每轮都写会把真正有信息量的 applied 样本挤掉。
            if let Some(status) = skip.telemetry_status() {
                record_governance(config_path, usefulness, run_completed, None, status);
            }
            None
        }
    }
}

/// 治理反馈未能执行的原因；只用于遥测标签，不影响调用方。
enum GovernanceSkip {
    /// 本轮没有可用性事件。
    NoUsefulness,
    /// 本轮没有记忆召回。
    NoRecall,
    /// 记忆编排器初始化失败。
    Orchestrator,
    /// 自治反馈计算失败。
    Apply,
    /// 治理结果写回失败。
    Persist,
}

impl GovernanceSkip {
    /// 返回遥测状态标签；`None` 表示常规路径，不需要落样本。
    fn telemetry_status(&self) -> Option<&'static str> {
        match self {
            Self::NoUsefulness | Self::NoRecall => None,
            Self::Orchestrator => Some("failed:orchestrator"),
            Self::Apply => Some("failed:apply"),
            Self::Persist => Some("failed:persist"),
        }
    }
}

fn run_feedback(
    config_path: &Path,
    config: &AxonConfig,
    request: &RunRequest,
    usefulness: Option<&RunMemoryUsefulnessEvent>,
    run_completed: bool,
) -> Result<MemoryAutonomyFeedbackReport, GovernanceSkip> {
    let usefulness = usefulness.ok_or(GovernanceSkip::NoUsefulness)?;
    let recall = request
        .memory_recall
        .as_ref()
        .ok_or(GovernanceSkip::NoRecall)?;
    let orchestrator = MemoryHub::shared_for_config(config_path, config)
        .map_err(|_| GovernanceSkip::Orchestrator)?;
    let current_ms = now_ms();
    let mut libs = Vec::new();
    let mut originals: Vec<MemoryCardRecord> = Vec::new();
    for id in &recall.hit_memory_ids {
        if let Some((lib, rec)) = orchestrator.find_card_anywhere(*id, current_ms) {
            libs.push(lib);
            originals.push(rec);
        }
    }
    let records = originals.clone();
    let output = MemoryAutonomyFeedbackRuntime
        .apply(MemoryAutonomyFeedbackInput {
            records,
            adopted_hit_refs: usefulness.adopted_hit_refs.clone(),
            downrank_hit_refs: usefulness.downrank_recommended_hit_refs.clone(),
            scope_mismatch_hit_refs: recall
                .trace
                .iter()
                .filter(|hit| hit.scope_match == "scope_mismatch")
                .map(|hit| hit.content_ref.clone())
                .collect(),
            failed_tool_count: usefulness.failed_tool_count,
            run_completed,
            now_ms: current_ms,
        })
        .map_err(|_| GovernanceSkip::Apply)?;
    for (lib, (before, after)) in libs.iter().zip(originals.iter().zip(&output.records)) {
        let card_id = before.record.id.0;
        let success_delta = i32::try_from(after.success_count)
            .unwrap_or(i32::MAX)
            .saturating_sub(i32::try_from(before.success_count).unwrap_or(i32::MAX));
        let fail_delta = i32::try_from(after.fail_count)
            .unwrap_or(i32::MAX)
            .saturating_sub(i32::try_from(before.fail_count).unwrap_or(i32::MAX));
        let confidence_delta_bp =
            i32::from(after.confidence_basis_points) - i32::from(before.confidence_basis_points);
        let importance_delta_bp =
            i32::from(after.importance_basis_points) - i32::from(before.importance_basis_points);
        if success_delta != 0
            || fail_delta != 0
            || confidence_delta_bp != 0
            || importance_delta_bp != 0
            || after.last_active_at_ms > before.last_active_at_ms
        {
            global_stats()
                .apply_feedback_delta_with_scores(
                    &lib.library_root,
                    card_id,
                    success_delta,
                    fail_delta,
                    confidence_delta_bp,
                    importance_delta_bp,
                    current_ms,
                )
                .map_err(|_| GovernanceSkip::Persist)?;
        }
        let forgotten = output.forgotten_memory_ids.contains(&card_id);
        if forgotten {
            lib.forget_card(card_id, current_ms)
                .map_err(|_| GovernanceSkip::Persist)?;
        } else if before.archived_at_ms.is_none() && after.archived_at_ms.is_some() {
            lib.set_archived(card_id, true, current_ms)
                .map_err(|_| GovernanceSkip::Persist)?;
        }
    }
    // Hebbian 共现记录：本轮成功完成且同库采纳 >= 2 张卡片时写入 telemetry/coactivation.json
    if run_completed && usefulness.adopted_hit_refs.len() >= 2 {
        let mut by_lib: std::collections::BTreeMap<std::path::PathBuf, Vec<u64>> =
            std::collections::BTreeMap::new();
        for (lib, before) in libs.iter().zip(originals.iter()) {
            if usefulness.adopted_hit_refs.iter().any(|r| r == &before.uri) {
                by_lib
                    .entry(lib.library_root.clone())
                    .or_default()
                    .push(before.record.id.0);
            }
        }
        for (root, ids) in by_lib {
            if ids.len() >= 2 {
                let _ = axon_memory::record_coactivations(&root, &ids, current_ms);
            }
        }
    }
    Ok(output.report)
}

fn record_governance(
    config_path: &Path,
    usefulness: Option<&RunMemoryUsefulnessEvent>,
    run_completed: bool,
    report: Option<&MemoryAutonomyFeedbackReport>,
    status: &str,
) {
    let correction_reasons = report
        .map(|report| {
            report
                .correction_events
                .iter()
                .map(|event| event.reason)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    crate::runtime_memory_metrics::record_governance(
        config_path,
        crate::runtime_memory_metrics::MemoryGovernanceSample {
            sampled_at_ms: crate::runtime_memory_metrics::current_ms(),
            pid: std::process::id(),
            status: status.to_owned(),
            run_completed,
            failed_tool_count: u32::try_from(usefulness.map_or(0, |event| event.failed_tool_count))
                .unwrap_or(u32::MAX),
            scanned_records: u32::try_from(report.map_or(0, |report| report.scanned_records))
                .unwrap_or(u32::MAX),
            adopted_hit_count: u32::try_from(report.map_or(0, |report| report.adopted_hit_count))
                .unwrap_or(u32::MAX),
            downrank_hit_count: u32::try_from(report.map_or(0, |report| report.downrank_hit_count))
                .unwrap_or(u32::MAX),
            boosted: u32::try_from(report.map_or(0, |report| report.boosted_records))
                .unwrap_or(u32::MAX),
            downranked: u32::try_from(report.map_or(0, |report| report.downranked_records))
                .unwrap_or(u32::MAX),
            archived: u32::try_from(report.map_or(0, |report| report.archived_records))
                .unwrap_or(u32::MAX),
            forgotten: u32::try_from(report.map_or(0, |report| report.forgotten_records))
                .unwrap_or(u32::MAX),
            correction_reasons: crate::runtime_memory_metrics::limited_reasons(&correction_reasons),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::GovernanceSkip;

    /// 常规路径不落样本，异常路径必须带可区分的状态标签。
    #[test]
    fn telemetry_status_distinguishes_regular_and_failed_paths() {
        assert!(GovernanceSkip::NoUsefulness.telemetry_status().is_none());
        assert!(GovernanceSkip::NoRecall.telemetry_status().is_none());
        assert_eq!(
            GovernanceSkip::Orchestrator.telemetry_status(),
            Some("failed:orchestrator")
        );
        assert_eq!(
            GovernanceSkip::Apply.telemetry_status(),
            Some("failed:apply")
        );
        assert_eq!(
            GovernanceSkip::Persist.telemetry_status(),
            Some("failed:persist")
        );
    }
}
