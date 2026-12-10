//! 语义显著性评估输入的 24 KiB UTF-8 硬预算。
//!
//! 评估子代理只消费事实包的裁剪副本：原始 [`TurnOutcomeEnvelope`] 不被就地修改，
//! 归档侧仍保留完整回执，因此裁剪不会让归档失去可核验性。裁剪结果通过
//! [`EnvelopeBudgetReport`] 与告警日志显式可见：舍弃了哪些证据、截断了多少验证引用、
//! 两条摘要各砍掉多少字符。

use std::collections::HashSet;

use axon_agent_runtime::{
    ExecutionEvidenceKind, ExecutionEvidenceRecord, ExecutionEvidenceStatus, TurnOutcomeEnvelope,
};

/// 序列化入口总预算：24 KiB，固定前缀与 JSON 一并计入。
pub(crate) const SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES: usize = 24 * 1024;
/// 进入评估事实包的证据条数上限。
pub(crate) const SEMANTIC_SALIENCE_MAX_EVIDENCE_RECORDS: usize = 64;
/// 单条证据的验证引用上限。
pub(crate) const SEMANTIC_SALIENCE_MAX_VERIFICATION_REFS: usize = 8;
/// 评估消息的固定前缀；字节预算必须把它算进去。
pub(crate) const SEMANTIC_SALIENCE_MESSAGE_PREFIX: &str = "评估以下有界事实包：\n";
/// 文本被裁剪时追加的可见标记。
pub(crate) const TRIM_MARKER: &str = "…[已按24KiB预算裁剪]";
/// 会话、回合、路径等标识字段的单字段转义字节上限，避免超长标识撑爆预算。
const MAX_IDENTIFIER_BYTES: usize = 512;
/// 工具名与 Skill 名的单字段转义字节上限，仅在兜底降级时启用。
const MAX_LABEL_BYTES: usize = 256;
/// 兜底重排次数上限；正常路径一次即可收敛。
const MAX_FIT_ATTEMPTS: usize = 3;
/// 证据优先级分桶数量（0..=4）。
const RECORD_PRIORITY_BUCKETS: u8 = 4;

/// 一次预算裁剪的可核对结果。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct EnvelopeBudgetReport {
    /// 最终送入评估子代理的消息字节数（前缀 + JSON）。
    pub(crate) total_bytes: usize,
    /// 裁剪前的证据条数。
    pub(crate) original_records: usize,
    /// 裁剪后的证据条数。
    pub(crate) kept_records: usize,
    /// 被剔除的验证引用数（越界截断与悬空剔除合并计）。
    pub(crate) dropped_verification_refs: usize,
    /// 因验证引用被全部剔除而从 Verified 降级为 Executed 的记录数。
    pub(crate) downgraded_verified_records: usize,
    /// 因引用悬空被剔除的 Skill 证据引用数。
    pub(crate) dropped_skill_refs: usize,
    /// Skill 执行结论因引用不完整而退回未验证时置真。
    pub(crate) selected_skill_demoted: bool,
    /// 用户意图摘要被裁掉的字符数。
    pub(crate) user_intent_chars_dropped: usize,
    /// 结果摘要被裁掉的字符数。
    pub(crate) assistant_outcome_chars_dropped: usize,
    /// 被截短的标识字段数量。
    pub(crate) identifiers_truncated: usize,
}

impl EnvelopeBudgetReport {
    /// 是否发生了任何裁剪；调用方据此决定是否留痕告警。
    pub(crate) fn trimmed(&self) -> bool {
        self.original_records != self.kept_records
            || self.dropped_verification_refs > 0
            || self.downgraded_verified_records > 0
            || self.dropped_skill_refs > 0
            || self.selected_skill_demoted
            || self.user_intent_chars_dropped > 0
            || self.assistant_outcome_chars_dropped > 0
            || self.identifiers_truncated > 0
    }

    /// 单行中文裁剪明细，供告警日志与排障取证。
    pub(crate) fn summary(&self) -> String {
        format!(
            "总字节={}/{}；证据保留 {}/{} 条；剔除验证引用 {} 条；Verified 降级为 Executed {} 条；剔除 Skill 引用 {} 条；摘要裁剪 user={} 字符、assistant={} 字符；标识截短 {} 个",
            self.total_bytes,
            SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES,
            self.kept_records,
            self.original_records,
            self.dropped_verification_refs,
            self.downgraded_verified_records,
            self.dropped_skill_refs,
            self.user_intent_chars_dropped,
            self.assistant_outcome_chars_dropped,
            self.identifiers_truncated,
        )
    }
}

/// 预算裁剪后的评估输入。
#[derive(Debug, Clone)]
pub(crate) struct BudgetedSemanticPayload {
    /// 直接作为子代理任务消息发送的完整文本。
    pub(crate) message: String,
    /// 裁剪明细。
    pub(crate) report: EnvelopeBudgetReport,
}

/// 把事实包裁剪成不超过 24 KiB 的评估输入。
///
/// 入参不会被修改：所有裁剪都发生在克隆体上，原始归档保持完整可核验。
/// 超出预算且无法安全裁剪时返回中文原因，由调用方按降级路径留痕。
pub(crate) fn budget_semantic_payload(
    envelope: &TurnOutcomeEnvelope,
) -> Result<BudgetedSemanticPayload, String> {
    let mut bounded = envelope.clone();
    let mut report = EnvelopeBudgetReport {
        original_records: bounded.execution_evidence.records.len(),
        ..EnvelopeBudgetReport::default()
    };
    trim_evidence(
        &mut bounded.execution_evidence.records,
        SEMANTIC_SALIENCE_MAX_EVIDENCE_RECORDS,
        &mut report,
    );
    bound_selected_skill(&mut bounded, &mut report);

    let prefix_bytes = SEMANTIC_SALIENCE_MESSAGE_PREFIX.len();
    let base_bytes = ensure_base_fits(&mut bounded, prefix_bytes, &mut report)?;
    let message = fit_summaries(&mut bounded, prefix_bytes, base_bytes, &mut report)?;
    report.kept_records = bounded.execution_evidence.records.len();
    report.total_bytes = message.len();
    Ok(BudgetedSemanticPayload { message, report })
}

/// 裁剪证据条数并清理悬空验证引用。
///
/// 选择顺序按信息价值分桶（失败证据 > 写入 > 验证 > Skill 调用 > 普通执行），
/// 桶内保持原始运行顺序，因此 `receipt:N` 身份不会被重新编号。
fn trim_evidence(
    records: &mut Vec<ExecutionEvidenceRecord>,
    max_records: usize,
    report: &mut EnvelopeBudgetReport,
) {
    if records.len() > max_records {
        let selected = select_records(records, max_records);
        *records = selected
            .into_iter()
            .map(|index| records[index].clone())
            .collect();
    }
    report.kept_records = records.len();
    let visible: HashSet<String> = records
        .iter()
        .map(|record| record.evidence_ref.clone())
        .collect();
    for record in records.iter_mut() {
        if record.verification_refs.is_empty() {
            continue;
        }
        let before = record.verification_refs.len();
        record
            .verification_refs
            .retain(|reference| visible.contains(reference));
        record
            .verification_refs
            .truncate(SEMANTIC_SALIENCE_MAX_VERIFICATION_REFS);
        report.dropped_verification_refs += before - record.verification_refs.len();
        if record.kind == ExecutionEvidenceKind::ArtifactWrite
            && record.status == ExecutionEvidenceStatus::Verified
            && record.verification_refs.is_empty()
        {
            record.status = ExecutionEvidenceStatus::Executed;
            report.downgraded_verified_records += 1;
        }
    }
}

/// 按优先级分桶挑出保留记录，桶内维持原始下标顺序。
fn select_records(records: &[ExecutionEvidenceRecord], max_records: usize) -> Vec<usize> {
    let mut selected = Vec::with_capacity(max_records);
    for priority in 0..=RECORD_PRIORITY_BUCKETS {
        for (index, record) in records.iter().enumerate() {
            if selected.len() >= max_records {
                break;
            }
            if record_priority(record) == priority {
                selected.push(index);
            }
        }
    }
    selected.sort_unstable();
    selected
}

/// 证据的信息价值分桶：失败证据最需要保留，普通执行最容易牺牲。
fn record_priority(record: &ExecutionEvidenceRecord) -> u8 {
    if matches!(
        record.status,
        ExecutionEvidenceStatus::Attempted | ExecutionEvidenceStatus::Contradicted
    ) {
        return 0;
    }
    match record.kind {
        ExecutionEvidenceKind::ArtifactWrite => 1,
        ExecutionEvidenceKind::Validation => 2,
        ExecutionEvidenceKind::SkillInvocation => 3,
        ExecutionEvidenceKind::ToolExecution => 4,
    }
}

/// 过滤 Skill 引用：只保留仍可见的回执，调用回执消失时退回未验证。
fn bound_selected_skill(envelope: &mut TurnOutcomeEnvelope, report: &mut EnvelopeBudgetReport) {
    let visible: HashSet<String> = envelope
        .execution_evidence
        .records
        .iter()
        .map(|record| record.evidence_ref.clone())
        .collect();
    let Some(skill) = envelope.selected_skill.as_mut() else {
        return;
    };
    let invocation_ref = skill.evidence_refs.first().cloned();
    let before = skill.evidence_refs.len();
    skill
        .evidence_refs
        .retain(|reference| visible.contains(reference));
    skill
        .evidence_refs
        .truncate(SEMANTIC_SALIENCE_MAX_VERIFICATION_REFS);
    report.dropped_skill_refs += before - skill.evidence_refs.len();
    let invocation_visible = invocation_ref.as_deref().is_some_and(|invocation| {
        skill
            .evidence_refs
            .iter()
            .any(|reference| reference == invocation)
    });
    if skill.execution_verified && !invocation_visible {
        skill.execution_verified = false;
        report.selected_skill_demoted = true;
    }
}

/// 保证「除两条摘要以外」的 JSON 本身放得进预算。
fn ensure_base_fits(
    envelope: &mut TurnOutcomeEnvelope,
    prefix_bytes: usize,
    report: &mut EnvelopeBudgetReport,
) -> Result<usize, String> {
    loop {
        let base = base_bytes(envelope)?;
        if prefix_bytes.saturating_add(base) <= SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES {
            return Ok(base);
        }
        if let Some(skill) = envelope.selected_skill.take() {
            report.selected_skill_demoted = true;
            report.dropped_skill_refs += skill.evidence_refs.len();
            continue;
        }
        let remaining = envelope.execution_evidence.records.len();
        if remaining > 0 {
            trim_evidence(
                &mut envelope.execution_evidence.records,
                remaining / 2,
                report,
            );
            continue;
        }
        if truncate_labels(envelope) {
            continue;
        }
        // 标识截断必须记进报告：归档侧保留原值，评估侧只剩裁剪副本，审计要能对上账。
        let shortened = truncate_identifiers(envelope, MAX_IDENTIFIER_BYTES);
        if shortened > 0 {
            report.identifiers_truncated += shortened;
            continue;
        }
        let cleared = truncate_identifiers(envelope, 0);
        if cleared > 0 {
            report.identifiers_truncated += cleared;
            continue;
        }
        return Err(format!(
            "语义显著性评估输入在清空可裁剪字段后仍超出 {SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES} 字节预算"
        ));
    }
}

/// 兜底降级：截短工具名与 Skill 名，绝不改动 `evidence_ref` 身份。
fn truncate_labels(envelope: &mut TurnOutcomeEnvelope) -> bool {
    let mut changed = false;
    for record in envelope.execution_evidence.records.iter_mut() {
        changed |= truncate_plain(&mut record.tool_name, MAX_LABEL_BYTES);
    }
    if let Some(skill) = envelope.selected_skill.as_mut() {
        changed |= truncate_plain(&mut skill.skill_name, MAX_LABEL_BYTES);
    }
    changed
}

/// 截短会话、回合、路径与用户消息引用，返回实际改动的字段数。
fn truncate_identifiers(envelope: &mut TurnOutcomeEnvelope, max_bytes: usize) -> usize {
    let mut changed = 0;
    for value in [
        &mut envelope.conversation_id,
        &mut envelope.turn_id,
        &mut envelope.agent_path,
        &mut envelope.user_message_ref,
    ] {
        if truncate_plain(value, max_bytes) {
            changed += 1;
        }
    }
    changed
}

/// 按转义字节上限截断字符串（对齐字符边界），返回是否发生改动。
fn truncate_plain(value: &mut String, max_bytes: usize) -> bool {
    if escaped_len(value) <= max_bytes {
        return false;
    }
    let mut used = 0;
    let mut end = 0;
    for (index, ch) in value.char_indices() {
        let cost = escaped_char_len(ch);
        if used + cost > max_bytes {
            break;
        }
        used += cost;
        end = index + ch.len_utf8();
    }
    value.truncate(end);
    true
}

/// 按转义字节预算拟合摘要文本；发生裁剪时追加可见标记。
fn fit_text(value: &str, allowance: usize) -> (String, usize) {
    let total_chars = value.chars().count();
    if escaped_len(value) <= allowance {
        return (value.to_owned(), 0);
    }
    let marker_cost = escaped_len(TRIM_MARKER);
    if allowance <= marker_cost {
        return (String::new(), total_chars);
    }
    let mut fitted = String::new();
    let mut used = 0;
    for ch in value.chars() {
        let cost = escaped_char_len(ch);
        if used + cost + marker_cost > allowance {
            break;
        }
        used += cost;
        fitted.push(ch);
    }
    let kept_chars = fitted.chars().count();
    fitted.push_str(TRIM_MARKER);
    (fitted, total_chars - kept_chars)
}

/// 在剩余预算内拟合两条摘要，并返回最终消息。
fn fit_summaries(
    envelope: &mut TurnOutcomeEnvelope,
    prefix_bytes: usize,
    base_bytes: usize,
    report: &mut EnvelopeBudgetReport,
) -> Result<String, String> {
    let original_user = envelope.user_intent_summary.clone();
    let original_assistant = envelope.assistant_outcome_summary.clone();
    let mut available =
        SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES.saturating_sub(prefix_bytes + base_bytes);
    let mut last = String::new();
    for attempt in 0..MAX_FIT_ATTEMPTS {
        let user_allow = escaped_len(&original_user).min(available);
        let assistant_allow =
            escaped_len(&original_assistant).min(available.saturating_sub(user_allow));
        let (user_text, user_dropped) = fit_text(&original_user, user_allow);
        let (assistant_text, assistant_dropped) = fit_text(&original_assistant, assistant_allow);
        let mut probe = envelope.clone();
        probe.user_intent_summary = user_text;
        probe.assistant_outcome_summary = assistant_text;
        last = render_message(&probe)?;
        if last.len() <= SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES {
            envelope.user_intent_summary = probe.user_intent_summary;
            envelope.assistant_outcome_summary = probe.assistant_outcome_summary;
            report.user_intent_chars_dropped = user_dropped;
            report.assistant_outcome_chars_dropped = assistant_dropped;
            return Ok(last);
        }
        if attempt + 1 == MAX_FIT_ATTEMPTS {
            break;
        }
        available = available.saturating_sub(last.len() - SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES);
    }
    Err(format!(
        "语义显著性评估输入未能在 {SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES} 字节内完成裁剪：当前 {} 字节",
        last.len()
    ))
}

/// 两条摘要清空后的 JSON 字节数。
fn base_bytes(envelope: &TurnOutcomeEnvelope) -> Result<usize, String> {
    let mut probe = envelope.clone();
    probe.user_intent_summary.clear();
    probe.assistant_outcome_summary.clear();
    serialized_len(&probe)
}

fn serialized_len(envelope: &TurnOutcomeEnvelope) -> Result<usize, String> {
    serde_json::to_string(envelope)
        .map(|json| json.len())
        .map_err(|error| format!("语义显著性评估事实包序列化失败：{error}"))
}

fn render_message(envelope: &TurnOutcomeEnvelope) -> Result<String, String> {
    let json = serde_json::to_string(envelope)
        .map_err(|error| format!("语义显著性评估事实包序列化失败：{error}"))?;
    Ok(format!("{SEMANTIC_SALIENCE_MESSAGE_PREFIX}{json}"))
}

/// 字符串在 JSON 中的转义字节长度（与 serde_json 的转义表一致）。
fn escaped_len(value: &str) -> usize {
    value.chars().map(escaped_char_len).sum()
}

fn escaped_char_len(ch: char) -> usize {
    match ch {
        '\u{08}' | '\u{09}' | '\u{0A}' | '\u{0C}' | '\u{0D}' | '"' | '\\' => 2,
        ch if (ch as u32) < 0x20 => 6,
        ch => ch.len_utf8(),
    }
}
