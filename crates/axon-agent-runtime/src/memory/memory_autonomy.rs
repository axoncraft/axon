//! Memory 自治反馈写回。

use std::collections::BTreeSet;

use axon_domain::{AxonError, AxonResult, MemorySourceOrigin, MemoryState, MemoryTombstone};
use serde::Serialize;

use crate::MemorySqliteRecord;

/// 记忆纠错：召回 scope 与当前任务不匹配。
pub const MEMORY_AUTONOMY_REASON_SCOPE_MISMATCH: &str = "scopeMismatch";
/// 记忆纠错：历史命令/调试经验复放失败。
pub const MEMORY_AUTONOMY_REASON_FAILED_REPLAY: &str = "failedReplay";
/// 记忆纠错：历史命令已过期或不再适合当前任务。
pub const MEMORY_AUTONOMY_REASON_STALE_COMMAND: &str = "staleCommand";
/// 记忆自治遗忘：强负反馈下记忆已不应继续召回。
pub const MEMORY_AUTONOMY_REASON_AUTONOMOUS_FORGET: &str = "autonomousForget";
/// 自治遗忘触发分数阈值，单位 basis point。
const MEMORY_AUTONOMY_FORGET_SCORE_THRESHOLD_BASIS_POINTS: u16 = 1_000;

/// 单次 run 结束后的 AI 自观测反馈。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryAutonomyFeedbackInput {
    /// 当前 SQLite 权威记录视图。
    pub records: Vec<MemorySqliteRecord>,
    /// 本轮被模型采用/引用的 content refs。
    pub adopted_hit_refs: Vec<String>,
    /// usefulness 判定需要降权的 content refs。
    pub downrank_hit_refs: Vec<String>,
    /// scope mismatch 的 content refs。
    pub scope_mismatch_hit_refs: Vec<String>,
    /// 失败工具数。
    pub failed_tool_count: usize,
    /// run 是否完成。
    pub run_completed: bool,
    /// 当前时间。
    pub now_ms: u64,
}

/// AI 自生成的记忆纠错事件；只包含 ref 和原因。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryAutonomyCorrectionEvent {
    /// 被纠错的 content ref。
    pub content_ref: String,
    /// 纠错原因。
    pub reason: &'static str,
}

/// AI 自治反馈报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryAutonomyFeedbackReport {
    /// 扫描记录数。
    pub scanned_records: usize,
    /// 本轮采用的记忆数。
    pub adopted_hit_count: usize,
    /// 本轮降权候选数。
    pub downrank_hit_count: usize,
    /// 升权记录数。
    pub boosted_records: usize,
    /// 降权记录数。
    pub downranked_records: usize,
    /// 自动归档记录数。
    pub archived_records: usize,
    /// 自动遗忘 tombstone 记录数。
    pub forgotten_records: usize,
    /// procedural/skill 记忆升权数。
    pub procedural_health_boosted_records: usize,
    /// procedural/skill 记忆降权数。
    pub procedural_health_downranked_records: usize,
    /// AI 自生成纠错事件。
    pub correction_events: Vec<MemoryAutonomyCorrectionEvent>,
    /// 是否保持 ref-only。
    pub ref_only: bool,
    /// 是否持久化 prompt 原文。
    pub prompt_text_persisted: bool,
    /// 是否持久化原始 payload。
    pub raw_payload_persisted: bool,
    /// 是否允许远控写入。
    pub remote_write_allowed: bool,
}

/// AI 自治反馈输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryAutonomyFeedbackOutput {
    /// 写回后的 SQLite 权威记录视图。
    pub records: Vec<MemorySqliteRecord>,
    /// 可暴露给 run JSON 的 ref-only 报告。
    pub report: MemoryAutonomyFeedbackReport,
}

/// Memory 自治反馈 runtime。
#[derive(Debug, Default, Clone, Copy)]
pub struct MemoryAutonomyFeedbackRuntime;

impl MemoryAutonomyFeedbackRuntime {
    /// 将 run usefulness 反馈自动写回 ranking 元数据。
    pub fn apply(
        &self,
        input: MemoryAutonomyFeedbackInput,
    ) -> AxonResult<MemoryAutonomyFeedbackOutput> {
        validate_input(&input)?;
        let failed_tool_count = input.failed_tool_count;
        let run_completed = input.run_completed;
        let now_ms = input.now_ms;
        let adopted_refs = ref_set(input.adopted_hit_refs);
        let downrank_refs = ref_set(input.downrank_hit_refs);
        let scope_mismatch_refs = ref_set(input.scope_mismatch_hit_refs);
        let mut records = input.records;
        let mut report = MemoryAutonomyFeedbackReport {
            scanned_records: records.len(),
            adopted_hit_count: adopted_refs.len(),
            downrank_hit_count: downrank_refs.len(),
            boosted_records: 0,
            downranked_records: 0,
            archived_records: 0,
            forgotten_records: 0,
            procedural_health_boosted_records: 0,
            procedural_health_downranked_records: 0,
            correction_events: Vec::new(),
            ref_only: true,
            prompt_text_persisted: false,
            raw_payload_persisted: false,
            remote_write_allowed: false,
        };

        for record in &mut records {
            let Some(content_ref) =
                normalized_ref(record.record.content_ref.as_deref()).map(ToOwned::to_owned)
            else {
                continue;
            };
            let adopted = adopted_refs.contains(&content_ref);
            let scope_mismatch = scope_mismatch_refs.contains(&content_ref);
            let downranked = downrank_refs.contains(&content_ref) || scope_mismatch;
            // 正向强化看「记忆被采纳、轮次完成、且失败没有归到这条记忆头上」：
            // 无关工具的失败不能冻结整轮强化，但命令/调试类经验自身失败要归责。
            let blamed = record_blamed_by(record, failed_tool_count);
            if adopted && !downranked && run_completed && !blamed {
                boost_record(record, now_ms);
                report.boosted_records = report.boosted_records.saturating_add(1);
                if is_procedural(record) {
                    report.procedural_health_boosted_records =
                        report.procedural_health_boosted_records.saturating_add(1);
                }
                continue;
            }
            if downranked {
                let strong = strong_negative(run_completed, failed_tool_count);
                let reason = correction_reason(record, scope_mismatch, failed_tool_count);
                downrank_record(record, now_ms);
                report.downranked_records = report.downranked_records.saturating_add(1);
                if is_procedural(record) {
                    report.procedural_health_downranked_records = report
                        .procedural_health_downranked_records
                        .saturating_add(1);
                }
                if should_forget(record, strong) {
                    tombstone_record(record, &content_ref, now_ms);
                    report.forgotten_records = report.forgotten_records.saturating_add(1);
                } else if should_archive_after_downrank(record, now_ms) {
                    record.archived_at_ms = Some(now_ms);
                    report.archived_records = report.archived_records.saturating_add(1);
                }
                report
                    .correction_events
                    .push(MemoryAutonomyCorrectionEvent {
                        content_ref,
                        reason,
                    });
            }
        }
        report.correction_events.sort_by(|left, right| {
            left.content_ref
                .cmp(&right.content_ref)
                .then(left.reason.cmp(right.reason))
        });
        report.correction_events.dedup();
        Ok(MemoryAutonomyFeedbackOutput { records, report })
    }
}

fn validate_input(input: &MemoryAutonomyFeedbackInput) -> AxonResult<()> {
    if input.now_ms == 0 {
        return Err(AxonError::runtime_failure("Memory 自治反馈输入无效"));
    }
    Ok(())
}

fn ref_set(values: Vec<String>) -> BTreeSet<String> {
    values
        .into_iter()
        .filter_map(|value| {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        })
        .collect()
}

fn normalized_ref(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// 冷启动先验观测数：等价于 4 次中性观测，第一次真实观测只移动约 1/5。
const SAMPLE_PRIOR_OBSERVATIONS: f64 = 4.0;
/// 进入 Strong 前至少要积累的观测次数：单次成功不该直接升格。
const SAMPLE_MIN_OBSERVATIONS_FOR_STRONG: u32 = 3;
/// 置信度目标区间下界，单位 basis point。
const SAMPLE_CONFIDENCE_FLOOR_BP: u16 = 3_000;
/// 重要度目标区间下界，单位 basis point。
const SAMPLE_IMPORTANCE_FLOOR_BP: u16 = 2_000;
/// 目标区间跨度，两个维度共用。
const SAMPLE_TARGET_SPAN: f64 = 7_000.0;
/// 遗忘所需的失败领先余量：失败数超出成功数这么多才判「已占绝对多数」。
const SAMPLE_FORGET_FAILURE_MARGIN: u32 = 3;

fn boost_record(record: &mut MemorySqliteRecord, now_ms: u64) {
    record.success_count = record.success_count.saturating_add(1);
    apply_sample_weighted_scores(record);
    record.last_active_at_ms = now_ms;
    record.updated_at_ms = now_ms;
    if record.success_count.saturating_add(record.fail_count) >= SAMPLE_MIN_OBSERVATIONS_FOR_STRONG
        && record.confidence_basis_points >= 8_000
        && record.importance_basis_points >= 7_000
    {
        record.record.state = MemoryState::Strong;
    }
}

fn downrank_record(record: &mut MemorySqliteRecord, now_ms: u64) {
    record.fail_count = record.fail_count.saturating_add(1);
    apply_sample_weighted_scores(record);
    record.updated_at_ms = now_ms;
    if record.record.state == MemoryState::Strong && record.confidence_basis_points < 5_000 {
        record.record.state = MemoryState::Weak;
    }
}

/// 平滑成功率映射到目标区间：先验把冷启动拉向中性，样本越多越贴近真实成功率。
fn sample_target(success_count: u32, fail_count: u32, floor: u16) -> f64 {
    let success = f64::from(success_count);
    let total = success + f64::from(fail_count);
    let rate = (success + SAMPLE_PRIOR_OBSERVATIONS * 0.5) / (total + SAMPLE_PRIOR_OBSERVATIONS);
    f64::from(floor) + rate * SAMPLE_TARGET_SPAN
}

/// 按样本量做指数滑动：样本越少单步越小，一次偶然结果不会跳档。
fn apply_sample_weighted_scores(record: &mut MemorySqliteRecord) {
    let total = f64::from(record.success_count) + f64::from(record.fail_count);
    let alpha = 1.0 / (total + SAMPLE_PRIOR_OBSERVATIONS);
    record.confidence_basis_points = blend_toward(
        record.confidence_basis_points,
        sample_target(
            record.success_count,
            record.fail_count,
            SAMPLE_CONFIDENCE_FLOOR_BP,
        ),
        alpha,
        SAMPLE_CONFIDENCE_FLOOR_BP,
    );
    record.importance_basis_points = blend_toward(
        record.importance_basis_points,
        sample_target(
            record.success_count,
            record.fail_count,
            SAMPLE_IMPORTANCE_FLOOR_BP,
        ),
        alpha,
        SAMPLE_IMPORTANCE_FLOOR_BP,
    );
}

/// 向目标值滑动一步，并夹在目标区间下界与满分之间。
fn blend_toward(current: u16, target: f64, alpha: f64, floor: u16) -> u16 {
    let next = f64::from(current) + alpha * (target - f64::from(current));
    next.clamp(f64::from(floor), 10_000.0).round() as u16
}

fn should_forget(record: &MemorySqliteRecord, strong: bool) -> bool {
    if !strong || record.archived_at_ms.is_some() {
        return false;
    }
    // 分数已被样本量平滑，单次失败不再一次打穿遗忘阈值；
    // 补一条「失败已占绝对多数」的判据，保证连续坏记忆仍然会退出召回。
    let failures_dominate = record.fail_count
        >= record
            .success_count
            .saturating_add(SAMPLE_FORGET_FAILURE_MARGIN);
    failures_dominate
        || governance_score_basis_points(record)
            < MEMORY_AUTONOMY_FORGET_SCORE_THRESHOLD_BASIS_POINTS
}

/// 降级后是否立即归档：与定时治理共用 `axon_memory::should_archive` 的衰减口径。
///
/// 不能用未经衰减的置信度/重要度中点：同一个 1500 阈值在中点口径下几乎永不触发，
/// 会让自治反馈永远停在"只降不归档"，与定时治理形成两套互不相容的判定。
fn should_archive_after_downrank(record: &MemorySqliteRecord, now_ms: u64) -> bool {
    axon_memory::should_archive(record, now_ms)
}

fn governance_score_basis_points(record: &MemorySqliteRecord) -> u16 {
    u16::try_from(u32::midpoint(
        u32::from(record.confidence_basis_points),
        u32::from(record.importance_basis_points),
    ))
    .unwrap_or(u16::MAX)
}

fn tombstone_record(record: &mut MemorySqliteRecord, blocked_ref: &str, now_ms: u64) {
    record.record.state = MemoryState::Tombstone;
    record.archived_at_ms = Some(now_ms);
    record.record.content_ref = None;
    record.record.tombstone = Some(MemoryTombstone {
        blocked_ref: blocked_ref.to_owned(),
        reason: MEMORY_AUTONOMY_REASON_AUTONOMOUS_FORGET.to_owned(),
    });
    record.updated_at_ms = now_ms;
}

fn strong_negative(run_completed: bool, failed_tool_count: usize) -> bool {
    !run_completed || failed_tool_count > 0
}

fn correction_reason(
    record: &MemorySqliteRecord,
    scope_mismatch: bool,
    failed_tool_count: usize,
) -> &'static str {
    if scope_mismatch {
        return MEMORY_AUTONOMY_REASON_SCOPE_MISMATCH;
    }
    if is_command_like(record) && failed_tool_count > 0 {
        return MEMORY_AUTONOMY_REASON_STALE_COMMAND;
    }
    MEMORY_AUTONOMY_REASON_FAILED_REPLAY
}

/// 类型级归责：只把工具失败算到命令/调试类经验头上。
///
/// 现有采集只有失败计数、没有失败工具类型（那是调用级归因的前置改造），
/// 因此这里用记忆自身来源做当前数据结构能支撑的最细粒度归责：命令类经验
/// 在出现工具失败时不再享受正向强化；其余类型的记忆不受无关失败牵连。
fn record_blamed_by(record: &MemorySqliteRecord, failed_tool_count: usize) -> bool {
    failed_tool_count > 0 && is_command_like(record)
}

fn is_command_like(record: &MemorySqliteRecord) -> bool {
    matches!(
        record
            .record
            .source_trace
            .as_ref()
            .map(|trace| trace.origin),
        Some(
            MemorySourceOrigin::AgentExperience
                | MemorySourceOrigin::CommandCompletionFeedback
                | MemorySourceOrigin::DebuggingExperience
        )
    )
}

fn is_procedural(record: &MemorySqliteRecord) -> bool {
    matches!(
        record
            .record
            .source_trace
            .as_ref()
            .map(|trace| trace.origin),
        Some(MemorySourceOrigin::AgentProcedure)
    )
}

#[cfg(test)]
mod tests {
    use axon_domain::{MemoryCandidateId, MemoryId, MemoryKind, MemoryRecord, MemorySourceTrace};

    use super::*;

    #[test]
    fn boosts_adopted_success_and_downranks_failed_replay() {
        let output = MemoryAutonomyFeedbackRuntime
            .apply(MemoryAutonomyFeedbackInput {
                records: vec![
                    record(1, "mem:good", Some(MemorySourceOrigin::AgentProcedure)),
                    record(
                        2,
                        "mem:bad",
                        Some(MemorySourceOrigin::CommandCompletionFeedback),
                    ),
                ],
                adopted_hit_refs: vec!["mem:good".to_owned()],
                downrank_hit_refs: vec!["mem:bad".to_owned()],
                scope_mismatch_hit_refs: Vec::new(),
                failed_tool_count: 0,
                run_completed: true,
                now_ms: 2_000,
            })
            .expect("自治反馈应成功");
        assert_eq!(output.report.boosted_records, 1);
        assert_eq!(output.report.downranked_records, 1);
        assert_eq!(output.report.procedural_health_boosted_records, 1);
        assert_eq!(
            output.report.correction_events[0].reason,
            MEMORY_AUTONOMY_REASON_FAILED_REPLAY
        );
        assert!(output.records[0].confidence_basis_points > 7_000);
        assert!(output.records[1].confidence_basis_points < 7_000);
    }

    #[test]
    fn archives_consecutive_low_value_records() {
        let mut low = record(1, "mem:low", None);
        low.confidence_basis_points = 1_700;
        low.importance_basis_points = 1_700;
        let output = MemoryAutonomyFeedbackRuntime
            .apply(MemoryAutonomyFeedbackInput {
                records: vec![low],
                adopted_hit_refs: Vec::new(),
                downrank_hit_refs: vec!["mem:low".to_owned()],
                scope_mismatch_hit_refs: Vec::new(),
                failed_tool_count: 0,
                run_completed: true,
                now_ms: 2_000,
            })
            .expect("自治反馈应成功");
        assert_eq!(output.report.archived_records, 1);
        assert_eq!(output.records[0].archived_at_ms, Some(2_000));
        assert_eq!(output.records[0].record.state, MemoryState::Weak);
    }

    #[test]
    fn forgets_strong_negative_low_value_records_with_tombstone() {
        let mut low = record(1, "mem:stale", None);
        low.confidence_basis_points = 1_200;
        low.importance_basis_points = 1_200;
        // 样本量加权后单次失败不再直接遗忘：第一刀只降权。
        let first = MemoryAutonomyFeedbackRuntime
            .apply(MemoryAutonomyFeedbackInput {
                records: vec![low],
                adopted_hit_refs: Vec::new(),
                downrank_hit_refs: vec!["mem:stale".to_owned()],
                scope_mismatch_hit_refs: Vec::new(),
                failed_tool_count: 1,
                run_completed: false,
                now_ms: 2_000,
            })
            .expect("自治反馈应成功");
        assert_eq!(first.report.forgotten_records, 0, "单次失败不应直接遗忘");
        assert_ne!(first.records[0].record.state, MemoryState::Tombstone);
        assert_eq!(first.records[0].fail_count, 1);

        // 失败占绝对多数之后才退出召回：每轮都累加计数，
        // 因为退出可能发生在任意一轮，最后一轮未必还有动作。
        let mut forgotten = first.report.forgotten_records;
        let mut archived = first.report.archived_records;
        let mut pending = first.records;
        let mut last = None;
        for step in 0..2_u64 {
            let next = MemoryAutonomyFeedbackRuntime
                .apply(MemoryAutonomyFeedbackInput {
                    records: pending,
                    adopted_hit_refs: Vec::new(),
                    downrank_hit_refs: vec!["mem:stale".to_owned()],
                    scope_mismatch_hit_refs: Vec::new(),
                    failed_tool_count: 1,
                    run_completed: false,
                    now_ms: 2_100 + step,
                })
                .expect("自治反馈应成功");
            forgotten += next.report.forgotten_records;
            archived += next.report.archived_records;
            pending = next.records.clone();
            last = Some(next);
        }
        let output = last.expect("至少执行一次反馈");
        // 连续强负反馈后必须退出召回：墓碑（遗忘）与归档都算退出，
        // 具体走哪条取决于衰减口径，测试只锁「最终不再被召回」。
        assert!(
            forgotten + archived >= 1,
            "连续强负反馈必须让记忆退出召回（遗忘 {forgotten} / 归档 {archived}）"
        );
        if forgotten > 0 {
            assert_eq!(output.records[0].record.state, MemoryState::Tombstone);
            assert_eq!(output.records[0].record.content_ref, None);
            assert_eq!(
                output.records[0]
                    .record
                    .tombstone
                    .as_ref()
                    .map(|item| item.blocked_ref.as_str()),
                Some("mem:stale")
            );
            assert_eq!(
                output.records[0]
                    .record
                    .tombstone
                    .as_ref()
                    .map(|item| item.reason.as_str()),
                Some(MEMORY_AUTONOMY_REASON_AUTONOMOUS_FORGET)
            );
        } else {
            assert!(
                output.records[0].archived_at_ms.is_some(),
                "未走遗忘路径时必须以归档退出召回"
            );
        }
    }

    fn record(
        memory_id: u64,
        content_ref: &str,
        source_origin: Option<MemorySourceOrigin>,
    ) -> MemorySqliteRecord {
        MemorySqliteRecord {
            memory_kind: MemoryKind::Knowledge,
            record: MemoryRecord {
                id: MemoryId(memory_id),
                candidate_id: MemoryCandidateId(memory_id),
                state: MemoryState::Weak,
                content_ref: Some(content_ref.to_owned()),
                source_trace: source_origin.map(|origin| MemorySourceTrace {
                    origin,
                    session_id: None,
                    cell_id: None,
                    summary: format!("summary-{memory_id}"),
                    evidence_ref: Some(format!("evidence-{memory_id}")),
                }),
                tombstone: None,
            },
            namespace_ref: Some("memory-scope:local".to_owned()),
            repo_ref: None,
            user_ref: None,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
            last_active_at_ms: 1_000,
            ttl_expires_at_ms: None,
            confidence_basis_points: 7_000,
            importance_basis_points: 7_000,
            success_count: 0,
            fail_count: 0,
            vector_id: None,
            archived_at_ms: None,
            prompt_text_persisted: false,
            raw_payload_persisted: false,
            remote_write_allowed: false,
        }
    }

    #[test]
    fn blames_only_command_like_records_on_tool_failure() {
        let output = MemoryAutonomyFeedbackRuntime
            .apply(MemoryAutonomyFeedbackInput {
                records: vec![
                    record(
                        1,
                        "mem:cmd",
                        Some(MemorySourceOrigin::CommandCompletionFeedback),
                    ),
                    record(2, "mem:note", Some(MemorySourceOrigin::AgentProcedure)),
                ],
                adopted_hit_refs: vec!["mem:cmd".to_owned(), "mem:note".to_owned()],
                downrank_hit_refs: Vec::new(),
                scope_mismatch_hit_refs: Vec::new(),
                failed_tool_count: 1,
                run_completed: true,
                now_ms: 2_000,
            })
            .expect("自治反馈应成功");
        assert_eq!(output.report.boosted_records, 1);
        assert_eq!(output.records[0].confidence_basis_points, 7_000);
        assert!(output.records[1].confidence_basis_points > 7_000);
    }

    #[test]
    fn boosts_all_adopted_records_without_failures() {
        let output = MemoryAutonomyFeedbackRuntime
            .apply(MemoryAutonomyFeedbackInput {
                records: vec![
                    record(
                        1,
                        "mem:cmd",
                        Some(MemorySourceOrigin::CommandCompletionFeedback),
                    ),
                    record(2, "mem:note", Some(MemorySourceOrigin::AgentProcedure)),
                ],
                adopted_hit_refs: vec!["mem:cmd".to_owned(), "mem:note".to_owned()],
                downrank_hit_refs: Vec::new(),
                scope_mismatch_hit_refs: Vec::new(),
                failed_tool_count: 0,
                run_completed: true,
                now_ms: 2_000,
            })
            .expect("自治反馈应成功");
        assert_eq!(output.report.boosted_records, 2);
        assert!(output.records[0].confidence_basis_points > 7_000);
        assert!(output.records[1].confidence_basis_points > 7_000);
    }

    #[test]
    fn incomplete_run_blocks_every_boost() {
        let output = MemoryAutonomyFeedbackRuntime
            .apply(MemoryAutonomyFeedbackInput {
                records: vec![
                    record(
                        1,
                        "mem:cmd",
                        Some(MemorySourceOrigin::CommandCompletionFeedback),
                    ),
                    record(2, "mem:note", Some(MemorySourceOrigin::AgentProcedure)),
                ],
                adopted_hit_refs: vec!["mem:cmd".to_owned(), "mem:note".to_owned()],
                downrank_hit_refs: Vec::new(),
                scope_mismatch_hit_refs: Vec::new(),
                failed_tool_count: 0,
                run_completed: false,
                now_ms: 2_000,
            })
            .expect("自治反馈应成功");
        assert_eq!(output.report.boosted_records, 0);
        assert_eq!(output.records[0].confidence_basis_points, 7_000);
        assert_eq!(output.records[1].confidence_basis_points, 7_000);
    }
    #[test]
    fn boost_is_monotonic_under_repeated_success() {
        let mut target = record(1, "mem:mono", Some(MemorySourceOrigin::AgentProcedure));
        let mut previous = target.confidence_basis_points;
        for step in 0..30_u64 {
            boost_record(&mut target, 2_000 + step);
            assert!(
                target.confidence_basis_points >= previous,
                "连续成功下置信度不得回落：第 {step} 次 {} < {previous}",
                target.confidence_basis_points
            );
            previous = target.confidence_basis_points;
        }
        assert_eq!(target.success_count, 30);
        assert_eq!(target.fail_count, 0);
    }

    #[test]
    fn sample_weighted_scores_stay_bounded() {
        let mut target = record(1, "mem:bounded", Some(MemorySourceOrigin::AgentProcedure));
        for step in 0..60_u64 {
            if step % 2 == 0 {
                boost_record(&mut target, 2_000 + step);
            } else {
                downrank_record(&mut target, 2_000 + step);
            }
            assert!(
                target.confidence_basis_points >= SAMPLE_CONFIDENCE_FLOOR_BP
                    && target.confidence_basis_points <= 10_000,
                "置信度越界：{}",
                target.confidence_basis_points
            );
            assert!(
                target.importance_basis_points >= SAMPLE_IMPORTANCE_FLOOR_BP
                    && target.importance_basis_points <= 10_000,
                "重要度越界：{}",
                target.importance_basis_points
            );
        }
    }

    #[test]
    fn alternating_outcomes_stay_within_noise_after_convergence() {
        let mut target = record(1, "mem:noise", Some(MemorySourceOrigin::AgentProcedure));
        // 先跑 40 次交替，让分数收敛到当前成功率的稳态。
        for step in 0..40_u64 {
            if step % 2 == 0 {
                boost_record(&mut target, 2_000 + step);
            } else {
                downrank_record(&mut target, 2_000 + step);
            }
        }
        let baseline = target.confidence_basis_points;
        for step in 0..20_u64 {
            if step % 2 == 0 {
                boost_record(&mut target, 3_000 + step);
            } else {
                downrank_record(&mut target, 3_000 + step);
            }
        }
        let drift = target.confidence_basis_points.abs_diff(baseline);
        assert!(
            drift < 500,
            "交替 20 次后置信度漂移应在 500bp 内，实际 {drift}"
        );
    }
}
