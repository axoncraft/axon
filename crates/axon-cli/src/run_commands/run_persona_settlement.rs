//! 轮后人格结算：把一轮的终态写回人格库。
//!
//! 结算键为 `settle:{session}:{part}:{status}`：同一轮同一终态重放不会重复生效。

use std::path::Path;

use axon_domain::DisclosurePolicy;
use axon_persona::{
    PersonaEvent, TurnFinalStatus, TurnSettledInput, UserAffect,
    domain::scene_frame::Audience,
    infrastructure::{PersonaStore, SettlementOutcome, persona_store_path},
};

/// 一轮的结算输入。
pub(super) struct PersonaSettlementInput<'a> {
    /// Axon 配置文件路径，用于解析运行根。
    pub(super) config_path: &'a Path,
    /// 会话标识。
    pub(super) session_id: &'a str,
    /// 助手消息片段标识。
    pub(super) assistant_part_id: &'a str,
    /// 本轮受众信任域。
    pub(super) disclosure: DisclosurePolicy,
    /// 本轮终态。
    pub(super) final_status: TurnFinalStatus,
    /// 评估器推断出的用户状态。
    pub(super) user_affect: Option<&'a str>,
    /// 评估器推断出的用户疲劳度。
    pub(super) user_fatigue: Option<&'a str>,
    /// 表达漂移程度。
    pub(super) persona_drift_bp: Option<u16>,
    /// 漂移原因。
    pub(super) drift_reason: Option<&'a str>,
    /// 轮前场景帧记录的受众记号；存在时以其为准。
    pub(super) scene_audience: Option<&'a str>,
    /// 本轮零模型客观信号；规则层开关关闭或未采集时为空。
    pub(super) signals: Option<&'a axon_agent_runtime::ExplicitSignals>,
}

/// 评估器缺席时的客观兜底：模型不给情绪判定时，用连续受挫与连续失败补齐。
///
/// 没有这一层，评估器一次不回就跑在 `Unknown` 上，语气永远不会因用户受挫而收敛。
fn fallback_affect(
    model: Option<UserAffect>,
    signals: Option<&axon_agent_runtime::ExplicitSignals>,
) -> UserAffect {
    if let Some(affect) = model
        && !matches!(affect, UserAffect::Unknown)
    {
        return affect;
    }
    let Some(signals) = signals else {
        return UserAffect::Unknown;
    };
    let tail_frustrated = signals
        .affect_sequence
        .iter()
        .rev()
        .take(2)
        // 统一走 `UserAffect::parse`：与评估器、轨迹序列共用同一套记号，
        // 记号一旦漂移，这条链路和上层判定会一起暴露，而不是只坏在这里。
        .filter(|label| matches!(UserAffect::parse(label.trim()), UserAffect::Frustrated))
        .count()
        >= 2;
    if tail_frustrated || signals.failure_streak >= 2 {
        return UserAffect::Frustrated;
    }
    UserAffect::Unknown
}

/// 结算一轮的人格状态；任何失败只记日志，不影响治理任务结论。
pub(super) fn settle_persona_turn(input: &PersonaSettlementInput<'_>) {
    let Ok(root) = super::run_session_store::resolved_axon_root(input.config_path) else {
        axon_logger::warning("persona_settlement: 无法解析 Axon 根目录");
        return;
    };
    // 群聊轮只读：既不写状态也不发布风格。轮前场景帧优先于披露策略。
    if !persona_write_allowed(input.disclosure, input.scene_audience) {
        axon_logger::debug("persona_settlement: 非私聊轮只读，跳过结算与发布");
        return;
    }
    let owner = crate::runtime_principal_context::load_run_principal(&root, "cli")
        .ok()
        .flatten()
        .map(|principal| principal.owner_id.as_str().to_owned());
    let Some(owner) = owner else {
        axon_logger::debug("persona_settlement: 无 owner 身份，跳过");
        return;
    };
    let path = persona_store_path(&root);
    let Ok(mut store) = PersonaStore::open(&path) else {
        axon_logger::warning("persona_settlement: 人格库不可用");
        return;
    };
    // 规则层只补评估器没给的那部分：有模型判定时一律以模型为准，
    // 单开关关闭后这里退化成 `None`，行为与改动前完全一致。
    let rule_advice = rule_advice_for(input.signals);
    if let Some(advice) = rule_advice.as_ref() {
        axon_logger::debug(&format!(
            "persona_settlement: 规则层建议 精力={:?} 原因={}",
            advice.fatigue, advice.cause
        ));
    }
    // 评估器判定优先：有模型给出的疲劳档时不再用规则层兜底。
    let model_fatigue = input
        .user_fatigue
        .and_then(axon_persona::FatigueLevel::parse);
    let resolved_fatigue = model_fatigue.or_else(|| rule_fatigue(rule_advice.as_ref()));
    let event = PersonaEvent::TurnSettled(TurnSettledInput {
        final_status: input.final_status,
        user_affect: fallback_affect(input.user_affect.map(UserAffect::parse), input.signals),
        fatigue_level: resolved_fatigue,
        persona_drift_bp: input.persona_drift_bp.unwrap_or(0),
        drift_reason: input.drift_reason.map(ToOwned::to_owned),
        now_ms: axon_time::unix_now_ms(),
        observed_failure_streak: rule_advice
            .as_ref()
            .and(input.signals)
            .and_then(|signals| u8::try_from(signals.failure_streak).ok()),
        rule_cause: rule_advice.as_ref().map(|advice| advice.cause.clone()),
    });
    let idempotency_key = settlement_idempotency_key(
        input.session_id,
        input.assistant_part_id,
        input.final_status,
    );
    // 先结算再登记遥测：样本里带上结算结果，失败轮与重放轮才能与正常轮区分。
    let settlement = match store.settle(&owner, &event, Audience::Private, &idempotency_key) {
        Ok(outcome) => {
            let label = match &outcome {
                SettlementOutcome::Applied { .. } => "applied",
                SettlementOutcome::AlreadyApplied => "alreadyApplied",
                SettlementOutcome::Unchanged => "unchanged",
            };
            axon_logger::debug(&format!("persona_settlement: {outcome:?}"));
            label
        }
        Err(error) => {
            axon_logger::warning(&format!("persona_settlement: {error}"));
            "failed"
        }
    };
    // 认知遥测：登记评估器标签、规则层建议与结算结果，全部取自已有字段，不额外推断。
    crate::runtime_affect_metrics::record(
        input.config_path,
        crate::runtime_affect_metrics::AffectSample {
            sampled_at_ms: crate::runtime_affect_metrics::current_ms(),
            pid: std::process::id(),
            final_status: final_status_label(input.final_status).to_owned(),
            settlement: settlement.to_owned(),
            affect_label: input.user_affect.unwrap_or_default().to_owned(),
            fatigue_label: input.user_fatigue.unwrap_or_default().to_owned(),
            affect_sequence_len: u32::try_from(
                input
                    .signals
                    .map_or(0, |signals| signals.affect_sequence.len()),
            )
            .unwrap_or(u32::MAX),
            affect_sequence_tail: crate::runtime_affect_metrics::sequence_tail(
                input
                    .signals
                    .map(|signals| signals.affect_sequence.as_slice()),
            ),
            rule_fatigue: rule_advice
                .as_ref()
                .map(|advice| fatigue_label(advice.fatigue).to_owned())
                .unwrap_or_default(),
            rule_cause: rule_advice
                .as_ref()
                .map(|advice| advice.cause.clone())
                .unwrap_or_default(),
            resolved_fatigue: resolved_fatigue
                .map(|level| level.as_token().to_owned())
                .unwrap_or_default(),
            resolved_from_model: model_fatigue.is_some(),
            persona_drift_bp: input.persona_drift_bp.unwrap_or(0),
        },
    );
    // 发布受 24 小时限频保护：窗口内直接返回 None，不会额外写库。
    match store.publish_style_if_due(&owner, axon_time::unix_now_ms()) {
        Ok(Some(revision)) => axon_logger::debug(&format!(
            "persona_settlement: 习得风格已发布，revision={revision}"
        )),
        Ok(None) => {}
        Err(error) => axon_logger::warning(&format!("persona_settlement: 发布失败：{error}")),
    }
}

/// 记录评估器给出的表达风格候选；只接受 `style` 候选且要求有证据引用。
///
/// 只接受 `style` 候选、只接受私聊轮、只接受 `styleCandidate` 字段（不是 `reason`），
/// 还要过敏感内容与不可违背项去重。条目不直接生效：先入 pending，等发布窗口到点才进稳定段。
pub(super) fn capture_style_candidate(
    config_path: &Path,
    disclosure: DisclosurePolicy,
    assessment: Option<&axon_agent_runtime::SemanticSalienceAssessment>,
    user_message_ref: Option<&str>,
) {
    let Some(assessment) = assessment else {
        return;
    };
    // 群聊轮不采集风格，避免私聊稳定段被群聊内容污染。
    if disclosure != DisclosurePolicy::PrivateOnly {
        return;
    }
    if !assessment
        .candidate_types
        .contains(&axon_agent_runtime::SemanticMemoryCandidateType::Style)
    {
        return;
    }
    let Some(candidate) = assessment.style_candidate.as_deref() else {
        axon_logger::debug("persona_settlement: style 候选缺少 styleCandidate，忽略");
        return;
    };
    // 证据必须引用本轮用户消息，不能用其他引用顶替。
    let Some(evidence_ref) = select_user_evidence(&assessment.evidence_refs, user_message_ref)
    else {
        axon_logger::debug("persona_settlement: style 候选未引用本轮用户消息，忽略");
        return;
    };
    let Ok(root) = super::run_session_store::resolved_axon_root(config_path) else {
        return;
    };
    let Ok(soul) = std::fs::read_to_string(root.join("SOUL.md")) else {
        axon_logger::debug("persona_settlement: 人设不可读，跳过风格采集");
        return;
    };
    let invariants = axon_persona::SoulDocument::parse(&soul)
        .map(|document| document.core.invariants)
        .unwrap_or_default();
    let Ok(text) = axon_persona::application::style_candidate::validate_style_candidate(
        candidate,
        &invariants,
    ) else {
        axon_logger::debug("persona_settlement: 风格候选未通过校验，丢弃");
        return;
    };
    let owner = crate::runtime_principal_context::load_run_principal(&root, "cli")
        .ok()
        .flatten()
        .map(|principal| principal.owner_id.as_str().to_owned());
    let Some(owner) = owner else {
        return;
    };
    let Ok(mut store) = PersonaStore::open(&persona_store_path(&root)) else {
        return;
    };
    match store.add_pending_style(&owner, &text, evidence_ref, axon_time::unix_now_ms()) {
        Ok(true) => axon_logger::debug("persona_settlement: 已记录待发布风格"),
        Ok(false) => {}
        Err(error) => axon_logger::warning(&format!("persona_settlement: 记录风格失败：{error}")),
    }
}

/// 结算幂等键：同一轮同一终态重放必须命中同一条记录。
pub(super) fn settlement_idempotency_key(
    session_id: &str,
    assistant_part_id: &str,
    final_status: TurnFinalStatus,
) -> String {
    format!("settle:{session_id}:{assistant_part_id}:{final_status:?}")
}

/// 本轮是否允许写人格状态与习得风格。
///
/// 群聊只读：轮前场景帧记为 group，或披露边界不是私聊，都不写。
pub(super) fn persona_write_allowed(
    disclosure: DisclosurePolicy,
    scene_audience: Option<&str>,
) -> bool {
    disclosure == DisclosurePolicy::PrivateOnly && scene_audience != Some("group")
}

/// 在评估证据里挑出引用本轮用户消息的那一条。
pub(super) fn select_user_evidence<'a>(
    evidence_refs: &'a [String],
    user_message_ref: Option<&str>,
) -> Option<&'a String> {
    let expected = user_message_ref?;
    evidence_refs
        .iter()
        .find(|reference| reference.as_str() == expected)
}

/// 规则层开关决定要不要取建议：关闭时一律返回 `None`，走旧评估器路径。
fn rule_advice_for(
    signals: Option<&axon_agent_runtime::ExplicitSignals>,
) -> Option<axon_agent_runtime::PersonaRuleAdvice> {
    if !axon_agent_runtime::PERSONA_RULES_ENABLED_DEFAULT {
        return None;
    }
    let signals = signals?;
    // 全零信号等于「没采集」：此时不介入，与关闭规则层保持完全等价。
    if *signals == axon_agent_runtime::ExplicitSignals::default() {
        return None;
    }
    Some(axon_agent_runtime::advise_persona(signals))
}

/// 规则层精力档映射到人格域记号；无建议时返回 `None`，交由衰减逻辑处理。
fn rule_fatigue(
    advice: Option<&axon_agent_runtime::PersonaRuleAdvice>,
) -> Option<axon_persona::FatigueLevel> {
    match advice?.fatigue {
        axon_agent_runtime::FatigueAdvice::Light => Some(axon_persona::FatigueLevel::Low),
        axon_agent_runtime::FatigueAdvice::Normal => Some(axon_persona::FatigueLevel::Normal),
        axon_agent_runtime::FatigueAdvice::Heavy => Some(axon_persona::FatigueLevel::High),
    }
}

/// 终态标签；遥测只落稳定小写记号，不落 Debug 输出。
fn final_status_label(status: TurnFinalStatus) -> &'static str {
    match status {
        TurnFinalStatus::Completed => "completed",
        TurnFinalStatus::Failed => "failed",
        TurnFinalStatus::Interrupted => "interrupted",
    }
}

/// 规则层精力档的稳定记号。
fn fatigue_label(advice: axon_agent_runtime::FatigueAdvice) -> &'static str {
    match advice {
        axon_agent_runtime::FatigueAdvice::Light => "light",
        axon_agent_runtime::FatigueAdvice::Normal => "normal",
        axon_agent_runtime::FatigueAdvice::Heavy => "heavy",
    }
}

#[cfg(test)]
#[path = "run_persona_settlement_tests.rs"]
mod tests;
