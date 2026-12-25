//! Memory 自治反馈写回。

use std::collections::BTreeSet;

use axon_domain::{AxonError, AxonResult, MemorySourceOrigin, MemoryState};
use serde::Serialize;

use axon_memory::MemoryCardRecord;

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
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryAutonomyFeedbackInput {
    /// 当前 SQLite 权威记录视图。
    pub records: Vec<MemoryCardRecord>,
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
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryAutonomyFeedbackOutput {
    /// 写回后的卡片记录视图。
    pub records: Vec<MemoryCardRecord>,
    /// 本轮触发自治遗忘的卡片 ID 列表（由外层移入 `.trash/`）。
    pub forgotten_memory_ids: Vec<u64>,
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
        let mut forgotten_memory_ids = Vec::new();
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
            if adopted && !scope_mismatch && run_completed && !blamed {
                boost_record(record, now_ms);
                report.boosted_records = report.boosted_records.saturating_add(1);
                if is_procedural(record) {
                    report.procedural_health_boosted_records =
                        report.procedural_health_boosted_records.saturating_add(1);
                }
                continue;
            }
            if downranked && !is_protected_from_autonomy(record) {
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
                    forget_record(record, now_ms);
                    forgotten_memory_ids.push(record.record.id.0);
                    report.forgotten_records = report.forgotten_records.saturating_add(1);
                } else if should_archive_after_downrank(record, now_ms) {
                    record.record.state = MemoryState::Archived;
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
        Ok(MemoryAutonomyFeedbackOutput {
            records,
            forgotten_memory_ids,
            report,
        })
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
const SAMPLE_FORGET_FAILURE_MARGIN: u32 = 5;

fn is_protected_from_autonomy(record: &MemoryCardRecord) -> bool {
    record.palace_anchor
        || matches!(
            record.memory_kind,
            axon_domain::MemoryKind::Profile | axon_domain::MemoryKind::Preference
        )
}

fn boost_record(record: &mut MemoryCardRecord, now_ms: u64) {
    record.success_count = record.success_count.saturating_add(1);
    apply_sample_weighted_scores(record);
    record.last_active_at_ms = now_ms;
    record.updated_at_ms = now_ms;
    if record.success_count.saturating_add(record.fail_count) >= SAMPLE_MIN_OBSERVATIONS_FOR_STRONG
        && record.confidence_basis_points >= 8_000
        && record.importance_basis_points >= 7_000
    {
        record.record.state = MemoryState::Active;
    }
}

fn downrank_record(record: &mut MemoryCardRecord, now_ms: u64) {
    record.fail_count = record.fail_count.saturating_add(1);
    apply_sample_weighted_scores(record);
    record.updated_at_ms = now_ms;
}

/// 平滑成功率映射到目标区间：先验把冷启动拉向中性，样本越多越贴近真实成功率。
fn sample_target(success_count: u32, fail_count: u32, floor: u16) -> f64 {
    let success = f64::from(success_count);
    let total = success + f64::from(fail_count);
    let rate = (success + SAMPLE_PRIOR_OBSERVATIONS * 0.5) / (total + SAMPLE_PRIOR_OBSERVATIONS);
    f64::from(floor) + rate * SAMPLE_TARGET_SPAN
}

/// 按样本量做指数滑动：样本越少单步越小，一次偶然结果不会跳档。
fn apply_sample_weighted_scores(record: &mut MemoryCardRecord) {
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

fn should_forget(record: &MemoryCardRecord, strong: bool) -> bool {
    if !strong
        || record.archived_at_ms.is_some()
        || is_protected_from_autonomy(record)
        || !is_command_like(record)
    {
        return false;
    }
    let failures_dominate = record.fail_count
        >= record
            .success_count
            .saturating_add(SAMPLE_FORGET_FAILURE_MARGIN);
    let score = governance_score_basis_points(record);
    (failures_dominate && score < 4_500)
        || score < MEMORY_AUTONOMY_FORGET_SCORE_THRESHOLD_BASIS_POINTS
}

/// 降级后是否立即归档：与定时治理共用 `axon_memory::should_archive` 的衰减口径。
///
/// 不能用未经衰减的置信度/重要度中点：同一个 1500 阈值在中点口径下几乎永不触发，
/// 会让自治反馈永远停在"只降不归档"，与定时治理形成两套互不相容的判定。
fn should_archive_after_downrank(record: &MemoryCardRecord, now_ms: u64) -> bool {
    axon_memory::should_archive(record, now_ms)
}

fn governance_score_basis_points(record: &MemoryCardRecord) -> u16 {
    u16::try_from(u32::midpoint(
        u32::from(record.confidence_basis_points),
        u32::from(record.importance_basis_points),
    ))
    .unwrap_or(u16::MAX)
}

fn forget_record(record: &mut MemoryCardRecord, now_ms: u64) {
    record.record.state = MemoryState::Archived;
    record.archived_at_ms = Some(now_ms);
    record.record.content_ref = None;
    record.updated_at_ms = now_ms;
}

fn strong_negative(run_completed: bool, failed_tool_count: usize) -> bool {
    !run_completed || failed_tool_count > 0
}

fn correction_reason(
    record: &MemoryCardRecord,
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
fn record_blamed_by(record: &MemoryCardRecord, failed_tool_count: usize) -> bool {
    failed_tool_count > 0 && is_command_like(record)
}

fn is_command_like(record: &MemoryCardRecord) -> bool {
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

fn is_procedural(record: &MemoryCardRecord) -> bool {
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
#[path = "memory_autonomy_tests.rs"]
mod tests;
