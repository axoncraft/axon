//! `MemoryToolDispatcher` 的卡片写入实现（准入、替代预检、原地修订、落盘与异步向量）。

use std::path::Path;

use axon_domain::{
    AxonError, AxonResult, CellId, MemoryAdmissionDecision, MemoryAdmissionGate,
    MemoryAdmissionPolicy, MemoryCandidate, MemoryCandidateId, MemoryCandidateKind, MemoryId,
    MemoryKind, MemoryRetentionPolicy, MemorySensitivity, MemorySourceOrigin, MemorySourceTrace,
    MemoryVerification, SessionId,
};
use axon_memory::{CardWriteDraft, MEMORY_SIMILAR_BLOCK_BASIS_POINTS, MemoryCardRecord};
use sha2::{Digest, Sha256};

use crate::memory_tool_dispatcher::{CanonicalMemoryWriteInput, MemoryToolScope};

const MEMORY_TOOL_CONFIDENCE_BASIS_POINTS: u16 = 8_500;
const MEMORY_TOOL_IMPORTANCE_BASIS_POINTS: u16 = 8_000;
const MAX_SAFE_CARD_ID: u64 = 9_223_372_036_854_775_806;

/// 结构化写入回执。
#[derive(Debug, Clone)]
pub struct CanonicalWriteReport {
    /// 落盘后的卡片视图记录（未通过准入时为 None）。
    pub record: Option<MemoryCardRecord>,
    /// 卡片 ID（若有）。
    pub memory_id: Option<MemoryId>,
    /// 卡片 URI（若有）。
    pub uri: Option<String>,
    /// 卡片 `.md` 相对库路径。
    pub card_path: Option<String>,
    /// 是否合并了相同内容的既有卡片。
    pub merged_existing: bool,
    /// 本次替代的旧卡片 ID。
    pub superseded_memory_ids: Vec<MemoryId>,
    /// 向量状态代码。
    pub embedding_status: &'static str,
    /// 准入原因代码。
    pub admission_reason: String,
    /// 准入是否接受。
    pub admission_accepted: bool,
    /// 近似重复卡片提示（若有，余弦 > 0.96，零阻塞读取已有缓存向量）。
    pub similar_existing: Option<axon_memory::SimilarExistingCard>,
}

/// 扩展写入字段（支持原地修订、Palace 锚点与 CSR 图谱边）。
#[derive(Debug, Clone, Default)]
pub struct CanonicalWriteExtras<'a> {
    /// 可选标题。
    pub title: Option<String>,
    /// 可选触发线索。
    pub trigger_cue: Option<String>,
    /// 可选反模式/禁用做法。
    pub anti_pattern: Option<String>,
    /// 标签列表。
    pub tags: &'a [String],
    /// 可选补充正文。
    pub body: Option<String>,
    /// 是否原地修订首条 `supersedes_memory_ids`。
    pub revise_in_place: bool,
    /// 可选初始置信度（子代理写入可传入更低值如 7_000）。
    pub confidence_bp: Option<u16>,
    /// 是否设为 Palace 强锚点。
    pub palace_anchor: bool,
    /// 记忆宫殿巡检路线锚点列表。
    pub palace_loci: &'a [String],
    /// 卡片主模态。
    pub modality: Option<String>,
    /// 依赖卡片 URI 列表。
    pub depends_on: &'a [String],
    /// 因果来源卡片 URI 列表。
    pub caused_by: &'a [String],
    /// 派生来源卡片 URI 列表。
    pub derived_from: &'a [String],
}

pub(crate) fn execute_write_in_cwd(
    input: &CanonicalMemoryWriteInput<'_>,
    cwd: Option<&Path>,
    extra: &CanonicalWriteExtras<'_>,
) -> AxonResult<CanonicalWriteReport> {
    let hub = axon_memory::MemoryHub::shared_for_config(input.config_path, input.config)
        .map_err(AxonError::runtime_protocol)?;
    execute_write_in_cwd_on_hub(&hub, input, cwd, extra)
}

pub(crate) fn execute_write_in_cwd_on_hub(
    hub: &std::sync::Arc<axon_memory::MemoryHub>,
    input: &CanonicalMemoryWriteInput<'_>,
    cwd: Option<&Path>,
    extra: &CanonicalWriteExtras<'_>,
) -> AxonResult<CanonicalWriteReport> {
    validate_kind_scope(input.scope, input.kind)?;
    let summary = input.summary.trim();
    let evidence = input.evidence.trim();
    if summary.is_empty() || evidence.is_empty() {
        return Err(AxonError::tool_invalid_arguments(
            "memory_write summary 与 evidence 必须非空",
        ));
    }
    let memory_kind = memory_kind(input.kind)?;
    let candidate = build_candidate(
        input.kind,
        summary,
        evidence,
        extra.body.as_deref().unwrap_or(""),
        input.conversation_id,
        input.turn_id,
    );
    let admission =
        MemoryAdmissionGate::evaluate_candidate(&candidate, MemoryAdmissionPolicy::default());
    let accepted = matches!(admission.decision, axon_domain::MemoryWriteDecision::Write);
    if !accepted {
        return Ok(CanonicalWriteReport {
            record: None,
            memory_id: None,
            uri: None,
            card_path: None,
            merged_existing: false,
            superseded_memory_ids: Vec::new(),
            embedding_status: "disabled",
            admission_reason: format!("{:?}", admission.reason),
            admission_accepted: false,
            similar_existing: None,
        });
    }
    let scope = input.scope.hybrid_scope()?;

    if extra.revise_in_place {
        let target_id = input
            .supersedes_memory_ids
            .first()
            .map(|id| id.0)
            .ok_or_else(|| {
                AxonError::tool_invalid_arguments("原地修订必须指定一个目标 memory_id")
            })?;
        let existing_target = hub
            .find_card_anywhere(target_id, input.now_ms)
            .ok_or_else(|| {
                AxonError::tool_invalid_arguments(format!("目标卡片不存在: {target_id}"))
            })?;
        if existing_target.1.memory_kind != memory_kind {
            return Err(AxonError::tool_invalid_arguments(
                "原地修订不允许改变记忆类型",
            ));
        }
        ensure_same_scope(&existing_target.1, &scope, memory_kind)?;
        let draft = make_draft(
            memory_kind,
            summary,
            evidence,
            (
                extra.title.clone(),
                extra.trigger_cue.clone(),
                extra.tags.to_vec(),
                extra.body.clone(),
            ),
            extra.anti_pattern.clone(),
            Vec::new(),
            input.conversation_id,
            extra.confidence_bp,
            extra,
        );
        let record = hub
            .revise_card(target_id, &draft, input.now_ms)
            .map_err(|error| AxonError::tool_execution_failed(error.to_string()))?;
        let emb_status = if hub.embedding_enabled {
            "queued"
        } else {
            "disabled"
        };
        let mut report =
            build_write_report(Some(record), admission, false, Vec::new(), emb_status, None);
        report.admission_accepted = true;
        return Ok(report);
    }

    for old_id in &input.supersedes_memory_ids {
        let Some((_, existing)) = hub.find_card_anywhere(old_id.0, input.now_ms) else {
            return Err(AxonError::tool_invalid_arguments(format!(
                "supersedes_memory_ids 指向不存在的记忆卡片: {}",
                old_id.0
            )));
        };
        if existing.memory_kind != memory_kind {
            return Err(AxonError::tool_invalid_arguments(format!(
                "不能跨类型替代记忆: 原类型 {} != 目标类型 {}",
                existing.memory_kind.as_str(),
                memory_kind.as_str()
            )));
        }
        ensure_same_scope(&existing, &scope, memory_kind)?;
    }

    let draft = make_draft(
        memory_kind,
        summary,
        evidence,
        (
            extra.title.clone(),
            extra.trigger_cue.clone(),
            extra.tags.to_vec(),
            extra.body.clone(),
        ),
        extra.anti_pattern.clone(),
        input.supersedes_memory_ids.iter().map(|id| id.0).collect(),
        input.conversation_id,
        extra.confidence_bp,
        extra,
    );
    let similar_hint = precheck_similar_existing(
        hub,
        &scope,
        &draft,
        input.supersedes_memory_ids.is_empty(),
        cwd,
    )?;
    precheck_anti_pattern_conflict(
        hub,
        &scope,
        &draft,
        input.supersedes_memory_ids.is_empty(),
        cwd,
    )?;
    let cwd_buf = cwd.map(Path::to_path_buf);
    let outcome = hub
        .write_card_for_scope(
            memory_kind,
            &scope,
            draft,
            input.now_ms,
            cwd_buf.as_deref(),
            cwd_buf.as_deref(),
        )
        .map_err(|error| AxonError::tool_execution_failed(error.to_string()))?;
    let superseded_ids = outcome
        .superseded_ids
        .iter()
        .map(|id| MemoryId(*id))
        .collect();
    let embedding_status = outcome.embedding_status.as_str();
    let record = outcome
        .card
        .to_record(input.now_ms, None, Default::default());
    let similar_existing = if outcome.merged_existing {
        None
    } else {
        similar_hint.or(outcome.similar_existing)
    };
    Ok(build_write_report(
        Some(record),
        admission,
        outcome.merged_existing,
        superseded_ids,
        embedding_status,
        similar_existing,
    ))
}

fn precheck_similar_existing(
    hub: &std::sync::Arc<axon_memory::MemoryHub>,
    scope: &axon_memory::MemoryHybridScope,
    draft: &CardWriteDraft,
    enabled: bool,
    cwd: Option<&Path>,
) -> AxonResult<Option<axon_memory::SimilarExistingCard>> {
    if !enabled {
        return Ok(None);
    }
    let Some(similar) = hub.find_similar_card_by_tokens(
        draft.kind,
        scope,
        draft.title.as_deref().unwrap_or(""),
        &draft.tags,
        &draft.summary,
        cwd,
        cwd,
    )?
    else {
        return Ok(None);
    };
    if similar.similarity_bp >= MEMORY_SIMILAR_BLOCK_BASIS_POINTS {
        if similar.summary.trim() == draft.summary.trim() {
            return Ok(None);
        }
        let surprise_bp = axon_memory::compute_surprise_basis_points(
            similar.similarity_bp,
            false,
            draft
                .anti_pattern
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            false,
        );
        let preview = similar.summary.trim().chars().take(60).collect::<String>();
        return Err(AxonError::tool_invalid_arguments(format!(
            "检测到近似重复记忆（相似度 {:.1}%，similarityBp={}，surpriseBp={}，memoryId={}，uri={}，摘要：{}）：请用 supersedes_memory_ids 替代旧卡或用 revise_in_place 原地修订，不要重复新写。",
            f64::from(similar.similarity_bp) / 100.0,
            similar.similarity_bp,
            surprise_bp,
            similar.card_id,
            similar.uri,
            preview
        )));
    }
    Ok(Some(similar))
}

fn precheck_anti_pattern_conflict(
    hub: &std::sync::Arc<axon_memory::MemoryHub>,
    scope: &axon_memory::MemoryHybridScope,
    draft: &CardWriteDraft,
    enabled: bool,
    cwd: Option<&Path>,
) -> AxonResult<()> {
    if !enabled {
        return Ok(());
    }
    let Some(conflict) = hub.find_anti_pattern_conflict(
        draft.kind,
        scope,
        draft.title.as_deref().unwrap_or(""),
        &draft.summary,
        cwd,
        cwd,
    )?
    else {
        return Ok(());
    };
    let preview = conflict
        .anti_pattern
        .trim()
        .chars()
        .take(80)
        .collect::<String>();
    Err(AxonError::tool_invalid_arguments(format!(
        "命中已有反模式约束（antiPatternBp={}，memoryId={}，uri={}，anti_pattern：{}）：本次写入与既有规则的反模式冲突，请勿重复记录该反模式；若确需改判，请用 supersedes_memory_ids 替代旧卡或 revise_in_place 原地修订。",
        conflict.similarity_bp, conflict.card_id, conflict.uri, preview
    )))
}

fn build_write_report(
    record: Option<MemoryCardRecord>,
    admission: MemoryAdmissionDecision,
    merged_existing: bool,
    superseded_memory_ids: Vec<MemoryId>,
    embedding_status: &'static str,
    similar_existing: Option<axon_memory::SimilarExistingCard>,
) -> CanonicalWriteReport {
    let memory_id = record.as_ref().map(|rec| rec.record.id);
    let uri = record.as_ref().map(|rec| rec.uri.clone());
    let card_path = record.as_ref().map(|rec| rec.relative_path.clone());
    CanonicalWriteReport {
        record,
        memory_id,
        uri,
        card_path,
        merged_existing,
        superseded_memory_ids,
        embedding_status,
        admission_reason: format!("{:?}", admission.reason),
        admission_accepted: true,
        similar_existing,
    }
}

#[allow(clippy::too_many_arguments)]
fn make_draft(
    kind: MemoryKind,
    summary: &str,
    evidence: &str,
    extra_fields: (Option<String>, Option<String>, Vec<String>, Option<String>),
    anti_pattern: Option<String>,
    supersedes_ids: Vec<u64>,
    conversation_id: &str,
    confidence_bp: Option<u16>,
    extras: &CanonicalWriteExtras<'_>,
) -> CardWriteDraft {
    let (title, trigger_cue, tags, body) = extra_fields;
    let title = backfill_title(title, summary);
    let trigger_cue = backfill_trigger_cue(trigger_cue, &title, &tags);
    let anti_pattern = anti_pattern
        .map(|value| axon_memory::normalize_anti_pattern(&value))
        .filter(|value| !value.is_empty());
    CardWriteDraft {
        kind,
        summary: summary.to_owned(),
        evidence: evidence.to_owned(),
        title: Some(title),
        trigger_cue: Some(trigger_cue),
        anti_pattern,
        tags,
        body,
        supersedes_ids,
        confidence_bp: confidence_bp
            .unwrap_or(MEMORY_TOOL_CONFIDENCE_BASIS_POINTS)
            .min(10_000),
        importance_bp: MEMORY_TOOL_IMPORTANCE_BASIS_POINTS,
        source_session: Some(conversation_id.to_owned()),
        palace_anchor: extras.palace_anchor,
        palace_loci: extras.palace_loci.to_vec(),
        modality: extras.modality.clone(),
        depends_on: extras.depends_on.to_vec(),
        derived_from: extras.derived_from.to_vec(),
        caused_by: extras.caused_by.to_vec(),
    }
}

fn backfill_title(title: Option<String>, summary: &str) -> String {
    if let Some(value) = title {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return trimmed.chars().take(24).collect();
        }
    }
    let first_sentence = summary
        .trim()
        .split(['。', '！', '？', '!', '?', '.', ';', '；', '\n'])
        .map(str::trim)
        .find(|part| !part.is_empty())
        .unwrap_or(summary.trim());
    let title = first_sentence.chars().take(20).collect::<String>();
    if title.is_empty() {
        "未命名记忆".to_owned()
    } else {
        title
    }
}

fn backfill_trigger_cue(trigger_cue: Option<String>, title: &str, tags: &[String]) -> String {
    if let Some(value) = trigger_cue {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return trimmed.chars().take(60).collect();
        }
    }
    let mut parts = vec![title.trim().to_owned()];
    parts.extend(
        tags.iter()
            .map(|tag| tag.trim().to_owned())
            .filter(|tag| !tag.is_empty()),
    );
    parts.join(" ").chars().take(60).collect()
}

fn ensure_same_scope(
    existing: &MemoryCardRecord,
    target_scope: &axon_memory::MemoryHybridScope,
    target_kind: MemoryKind,
) -> AxonResult<()> {
    let target_is_personal = axon_memory::is_personal_kind(target_kind);
    let existing_is_personal =
        existing.scope == "personal" || axon_memory::is_personal_kind(existing.memory_kind);
    if target_is_personal != existing_is_personal {
        return Err(AxonError::tool_invalid_arguments(
            "不能跨 Personal 与 Workspace 作用域修订或替代记忆",
        ));
    }
    if !target_is_personal {
        let target_ns = target_scope.namespace_ref.trim();
        let existing_ns = existing.namespace_ref.as_deref().unwrap_or("").trim();
        if !target_ns.is_empty() && !existing_ns.is_empty() && target_ns != existing_ns {
            return Err(AxonError::tool_invalid_arguments(
                "不能跨工作区修订或替代记忆",
            ));
        }
    }
    Ok(())
}

fn build_candidate(
    kind: &str,
    summary: &str,
    evidence: &str,
    body: &str,
    conversation_id: &str,
    turn_id: &str,
) -> MemoryCandidate {
    let identity = stable_id(&format!("{conversation_id}:{turn_id}:{kind}:{summary}"));
    MemoryCandidate {
        id: MemoryCandidateId(identity),
        source_trace: Some(MemorySourceTrace {
            origin: source_origin(kind),
            session_id: conversation_id.parse::<u64>().ok().map(SessionId),
            cell_id: Some(CellId(stable_id(turn_id))),
            summary: summary.to_owned(),
            evidence_ref: Some(format!("evidence:{}", &digest(evidence)[..24])),
        }),
        candidate_kind: candidate_kind(kind).unwrap_or(MemoryCandidateKind::Knowledge),
        content_ref: summary.to_owned(),
        confidence_basis_points: MEMORY_TOOL_CONFIDENCE_BASIS_POINTS,
        sensitivity: if crate::memory_secret_guard::contains_secret_material(summary)
            || crate::memory_secret_guard::contains_secret_material(evidence)
            || crate::memory_secret_guard::contains_secret_material(body)
        {
            MemorySensitivity::Secret
        } else if kind == "profile" || kind == "preference" {
            MemorySensitivity::Personal
        } else {
            MemorySensitivity::Internal
        },
        proposed_retention: if kind == "profile" || kind == "preference" {
            MemoryRetentionPolicy::LongTerm
        } else {
            MemoryRetentionPolicy::Project
        },
        verification: MemoryVerification::AgentVerified,
    }
}

fn validate_kind_scope(scope: &MemoryToolScope, kind: &str) -> AxonResult<()> {
    if !matches!(
        kind,
        "profile" | "preference" | "experience" | "knowledge" | "procedure"
    ) {
        return Err(AxonError::tool_invalid_arguments("memory_write kind 无效"));
    }
    if matches!(scope, MemoryToolScope::Personal { .. })
        && !matches!(kind, "profile" | "preference")
    {
        return Err(AxonError::tool_invalid_arguments(
            "Personal Memory 只允许 profile 或 preference",
        ));
    }
    if matches!(scope, MemoryToolScope::Workspace { .. })
        && matches!(kind, "profile" | "preference")
    {
        return Err(AxonError::tool_invalid_arguments(
            "profile 或 preference 必须写入 Personal Memory",
        ));
    }
    Ok(())
}

fn candidate_kind(kind: &str) -> AxonResult<MemoryCandidateKind> {
    match kind {
        "profile" => Ok(MemoryCandidateKind::Profile),
        "preference" => Ok(MemoryCandidateKind::UserPreference),
        "experience" => Ok(MemoryCandidateKind::Experience),
        "knowledge" => Ok(MemoryCandidateKind::Knowledge),
        "procedure" => Ok(MemoryCandidateKind::ProceduralMemory),
        _ => Err(AxonError::tool_invalid_arguments("memory_write kind 无效")),
    }
}

fn memory_kind(kind: &str) -> AxonResult<MemoryKind> {
    MemoryKind::from_code(kind)
        .ok_or_else(|| AxonError::tool_invalid_arguments("memory_write kind 无效"))
}

fn source_origin(kind: &str) -> MemorySourceOrigin {
    match kind {
        "profile" | "preference" => MemorySourceOrigin::AgentUserContext,
        "experience" => MemorySourceOrigin::AgentExperience,
        "procedure" => MemorySourceOrigin::AgentProcedure,
        _ => MemorySourceOrigin::AgentKnowledge,
    }
}

fn stable_id(value: &str) -> u64 {
    let bytes = Sha256::digest(value.as_bytes());
    (u64::from_be_bytes(bytes[..8].try_into().unwrap_or([0; 8])) % MAX_SAFE_CARD_ID) + 1
}

fn digest(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backfills_missing_title_and_trigger_cue() {
        let draft = make_draft(
            MemoryKind::Knowledge,
            "跨会话复用结论。第二句补充说明。",
            "验证证据",
            (None, None, vec!["记忆".to_owned(), "门禁".to_owned()], None),
            None,
            Vec::new(),
            "conv-1",
            None,
            &CanonicalWriteExtras::default(),
        );
        assert_eq!(draft.title.as_deref(), Some("跨会话复用结论"));
        assert_eq!(
            draft.trigger_cue.as_deref(),
            Some("跨会话复用结论 记忆 门禁")
        );
    }

    #[test]
    fn keeps_provided_title_and_trigger_cue_within_limits() {
        let long_title = "标".repeat(30);
        let long_cue = "场".repeat(80);
        let draft = make_draft(
            MemoryKind::Preference,
            "摘要",
            "证据",
            (Some(long_title), Some(long_cue), Vec::new(), None),
            None,
            Vec::new(),
            "conv-2",
            Some(7_000),
            &CanonicalWriteExtras::default(),
        );
        assert_eq!(
            draft.title.as_deref().map(|text| text.chars().count()),
            Some(24)
        );
        assert_eq!(
            draft
                .trigger_cue
                .as_deref()
                .map(|text| text.chars().count()),
            Some(60)
        );
    }

    #[test]
    fn rejects_plaintext_secret_in_body_and_preserves_graph_fields() {
        let body_secret = format!("token={}{}", "sk-", "1234567890abcdefghij");
        let candidate = build_candidate(
            "knowledge",
            "普通摘要",
            "普通证据",
            &body_secret,
            "conv-3",
            "turn-3",
        );
        assert_eq!(candidate.sensitivity, MemorySensitivity::Secret);
        let decision =
            MemoryAdmissionGate::evaluate_candidate(&candidate, MemoryAdmissionPolicy::default());
        assert!(matches!(
            decision.decision,
            axon_domain::MemoryWriteDecision::Reject
        ));

        let deps = vec!["mem://w/abc/1".to_owned()];
        let extras = CanonicalWriteExtras {
            palace_anchor: true,
            depends_on: &deps,
            ..Default::default()
        };
        let draft = make_draft(
            MemoryKind::Knowledge,
            "摘要",
            "证据",
            (None, None, Vec::new(), None),
            None,
            Vec::new(),
            "conv-4",
            None,
            &extras,
        );
        assert!(draft.palace_anchor);
        assert_eq!(draft.depends_on, deps);
    }
}
