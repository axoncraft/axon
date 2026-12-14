use std::path::Path;

use axon_agent_runtime::{
    MemoryAutonomyFeedbackInput, MemoryAutonomyFeedbackReport, MemoryAutonomyFeedbackRuntime,
};
use axon_config::AxonConfig;
use axon_domain::MemoryId;
use axon_memory_read::init_memory_orchestrator;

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
    /// SQLite 存储不可用。
    SqliteStore,
    /// 按记忆 ID 回查记录失败。
    Records,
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
            Self::SqliteStore => Some("failed:sqliteStore"),
            Self::Records => Some("failed:records"),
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
    let orchestrator =
        init_memory_orchestrator(config_path, config).map_err(|_| GovernanceSkip::Orchestrator)?;
    let store = orchestrator
        .sqlite_store()
        .map_err(|_| GovernanceSkip::SqliteStore)?;
    let memory_ids = recall
        .hit_memory_ids
        .iter()
        .copied()
        .map(MemoryId)
        .collect::<Vec<_>>();
    let records = store
        .records_by_memory_ids(&memory_ids)
        .map_err(|_| GovernanceSkip::Records)?;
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
            now_ms: now_ms(),
        })
        .map_err(|_| GovernanceSkip::Apply)?;
    store
        .update_governance_records(&output.records)
        .map_err(|_| GovernanceSkip::Persist)?;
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
            GovernanceSkip::SqliteStore.telemetry_status(),
            Some("failed:sqliteStore")
        );
        assert_eq!(
            GovernanceSkip::Records.telemetry_status(),
            Some("failed:records")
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
