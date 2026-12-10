use axon_agent_runtime::{
    ExecutionEvidenceIndex, SemanticMemoryCandidateType, SemanticSalienceAssessment,
    SemanticSalienceSignals, TurnFinalStatus, TurnOutcomeEnvelope,
};

use crate::run_commands::run_semantic_salience::{
    completed_semantic_assessment, parse_semantic_assessment, semantic_salience_output_schema,
    should_skip_semantic_salience_locally, skip_semantic_assessment,
};

use axon_agent_runtime::{
    ExecutionEvidenceKind, ExecutionEvidenceRecord, ExecutionEvidenceStatus, SelectedSkillExecution,
};

use crate::run_commands::run_semantic_salience::semantic_salience_budget::{
    SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES, SEMANTIC_SALIENCE_MAX_EVIDENCE_RECORDS,
    SEMANTIC_SALIENCE_MAX_VERIFICATION_REFS, SEMANTIC_SALIENCE_MESSAGE_PREFIX,
    budget_semantic_payload,
};

/// Provider 兼容层不接受数组 schema 上的 `uniqueItems`，去重约束由运行时校验承担。
#[test]
fn output_schema_omits_provider_unsupported_unique_items() {
    let schema = semantic_salience_output_schema();
    let properties = &schema["properties"];

    assert!(properties["candidateTypes"].get("uniqueItems").is_none());
    assert!(properties["evidenceRefs"].get("uniqueItems").is_none());
}

/// 严格模式的硬约束：`required` 必须覆盖 `properties` 的每一个键。
///
/// `strict: true` 的网关（tokenplus 等）按 OpenAI 规则校验 schema，少一个键就整单拒收
/// （400 `invalid_json_schema`），评估子代理每轮空跑。可选语义只能写成 nullable，
/// 不能靠「不放进 required」表达。
#[test]
fn output_schema_is_strict_mode_compatible() {
    let schema = semantic_salience_output_schema();

    assert_strict_required_covers_properties(&schema);
    assert_eq!(schema["additionalProperties"], false);
    assert_strict_required_covers_properties(&schema["properties"]["signals"]);
    assert_eq!(
        schema["properties"]["signals"]["additionalProperties"],
        false
    );
}

fn assert_strict_required_covers_properties(schema: &serde_json::Value) {
    let properties = schema["properties"]
        .as_object()
        .expect("schema 必须声明 properties 对象");
    let required: Vec<&str> = schema["required"]
        .as_array()
        .expect("strict 模式必须给出 required 数组")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();

    for key in properties.keys() {
        assert!(
            required.contains(&key.as_str()),
            "strict 模式要求 required 覆盖属性：{key}"
        );
    }
    for key in &required {
        assert!(
            properties.contains_key(*key),
            "required 里的 {key} 不在 properties 中"
        );
    }
}

/// 可选项以 null 出现时必须仍然合法：nullable 是严格模式下「未给出」的唯一写法。
#[test]
fn nullable_optional_fields_parse_as_absent() {
    let raw = serde_json::json!({
        "schemaVersion": axon_agent_runtime::SEMANTIC_SALIENCE_SCHEMA_VERSION,
        "shouldReflect": false,
        "candidateTypes": [],
        "signals": serde_json::to_value(SemanticSalienceSignals::default()).unwrap(),
        "evidenceRefs": [],
        "reason": "纯查询，没有可复用结论",
        "userAffect": null,
        "userFatigue": null,
        "personaDrift": 0,
        "driftReason": null,
        "styleCandidate": null
    });

    let assessment = parse_semantic_assessment(&raw.to_string(), &envelope())
        .expect("null 可选字段必须照旧判为合法");

    assert_eq!(assessment.user_fatigue, None);
    assert_eq!(assessment.drift_reason, None);
    assert_eq!(assessment.style_candidate, None);
}

#[test]
fn invalid_json_is_conservatively_rejected() {
    let envelope = envelope();
    assert!(parse_semantic_assessment("not-json", &envelope).is_none());
    let outcome = completed_semantic_assessment("not-json", &envelope);
    assert!(outcome.completed);
    assert!(outcome.rejected);
}

#[test]
fn forged_evidence_ref_is_conservatively_rejected() {
    let raw = serde_json::to_string(&SemanticSalienceAssessment {
        schema_version: axon_agent_runtime::SEMANTIC_SALIENCE_SCHEMA_VERSION,
        should_reflect: true,
        candidate_types: vec![SemanticMemoryCandidateType::Preference],
        signals: SemanticSalienceSignals {
            stability: 9_000,
            future_utility: 9_000,
            scope_confidence: 9_000,
            ..SemanticSalienceSignals::default()
        },
        evidence_refs: vec!["receipt:forged".to_owned()],
        reason: "用户表达了长期偏好".to_owned(),
        user_affect: None,
        user_fatigue: None,
        persona_drift_bp: None,
        drift_reason: None,
        style_candidate: None,
    })
    .unwrap();

    assert!(parse_semantic_assessment(&raw, &envelope()).is_none());
    let outcome = completed_semantic_assessment(&raw, &envelope());
    assert!(outcome.completed);
    assert!(outcome.rejected);
}

#[test]
fn reflection_cards_carry_the_folded_v3_specificity() {
    let envelope = envelope();
    let trace = axon_agent_runtime::TurnTrace::from_outcome(
        &envelope,
        "trace:conversation-1:0",
        1_000,
        axon_agent_runtime::ExplicitSignals::default(),
    );
    let assessment = SemanticSalienceAssessment {
        schema_version: axon_agent_runtime::SEMANTIC_SALIENCE_ACCEPTED_MIN_VERSION,
        should_reflect: true,
        candidate_types: vec![SemanticMemoryCandidateType::Procedure],
        signals: SemanticSalienceSignals {
            verification_strength: 9_000,
            future_utility: 8_000,
            ..SemanticSalienceSignals::default()
        },
        evidence_refs: Vec::new(),
        reason: "已验证的执行流程".to_owned(),
        user_affect: None,
        user_fatigue: None,
        persona_drift_bp: None,
        drift_reason: None,
        style_candidate: None,
    };

    // 地点桶必须是自己造出来的临时仓库，不能借用跑测试这台机器的目录：
    // 开发机上 E:/zbg/axon-code 存在，断言就能过，CI 上同一个字面量指向空路径，
    // 于是同一份代码在三台 runner 上判成 other。
    let workspace = git_workspace_fixture();

    let cards = super::reflection_cards(&trace, Some(&assessment), &workspace);

    assert_eq!(cards.len(), 1, "无回执的轮次也要给一张索引卡");
    assert_eq!(cards[0].trace_id, "trace:conversation-1:0");
    assert_eq!(
        cards[0].signals.specificity,
        axon_agent_runtime::EXECUTION_SPECIFICITY_MIN_BP,
        "v3 输出没有 specificity 字段，必须折中到门槛，不能落 0"
    );
    assert_eq!(cards[0].location.workspace_kind, "project");
}

/// 反思地点分桶的三个类别：只依赖临时目录，不依赖宿主机上恰好存在什么。
#[test]
fn workspace_kind_buckets_home_project_and_other() {
    let root = tempfile::tempdir().expect("临时根目录");

    let home = root.path().join(".axon");
    std::fs::create_dir_all(&home).expect("创建 Home 桶");
    assert_eq!(cards_for(&home)[0].location.workspace_kind, "home");

    let project = root.path().join("project");
    std::fs::create_dir_all(project.join(".git")).expect("创建 .git 目录");
    assert_eq!(cards_for(&project)[0].location.workspace_kind, "project");

    // worktree / submodule 的 `.git` 不是目录，是指向 gitdir 的单行文件。
    let worktree = root.path().join("worktree");
    std::fs::create_dir_all(&worktree).expect("创建 worktree 目录");
    std::fs::write(
        worktree.join(".git"),
        "gitdir: ../elsewhere/.git/worktrees/x",
    )
    .expect("写入 .git 文件");
    assert_eq!(
        cards_for(&worktree)[0].location.workspace_kind,
        "project",
        ".git 是文件时同样必须算项目，否则 worktree 会被并进 other 桶"
    );

    let plain = root.path().join("plain");
    std::fs::create_dir_all(&plain).expect("创建普通目录");
    assert_eq!(cards_for(&plain)[0].location.workspace_kind, "other");
}

/// 造一个带 `.git` 的临时项目目录，路径由临时目录保证在任何 runner 上都存在。
fn git_workspace_fixture() -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("axon-salience-{}", std::process::id()));
    std::fs::create_dir_all(root.join(".git")).expect("创建临时项目 .git");
    root
}

fn cards_for(cwd: &std::path::Path) -> Vec<axon_agent_runtime::ReflectionCard> {
    super::reflection_cards(&trace(), Some(&assessment()), cwd)
}

fn trace() -> axon_agent_runtime::TurnTrace {
    axon_agent_runtime::TurnTrace::from_outcome(
        &envelope(),
        "trace:conversation-1:0",
        1_000,
        axon_agent_runtime::ExplicitSignals::default(),
    )
}

fn assessment() -> SemanticSalienceAssessment {
    SemanticSalienceAssessment {
        schema_version: axon_agent_runtime::SEMANTIC_SALIENCE_ACCEPTED_MIN_VERSION,
        should_reflect: true,
        candidate_types: vec![SemanticMemoryCandidateType::Procedure],
        signals: SemanticSalienceSignals {
            verification_strength: 9_000,
            future_utility: 8_000,
            ..SemanticSalienceSignals::default()
        },
        evidence_refs: Vec::new(),
        reason: "已验证的执行流程".to_owned(),
        user_affect: None,
        user_fatigue: None,
        persona_drift_bp: None,
        drift_reason: None,
        style_candidate: None,
    }
}
/// provider 失败必须留痕降级，而不是静默丢成空结果：主回合不受影响。
#[test]
fn skipped_assessment_is_observable_and_non_fatal() {
    let outcome = skip_semantic_assessment("provider 调用阶段超时：阶段=ttft；上限=8000ms");

    assert!(!outcome.completed, "跳过的评估不得计入已完成");
    assert!(!outcome.rejected, "跳过不是输出无效，两者要分开");
    assert!(outcome.assessment.is_none());
    assert!(
        outcome
            .skipped_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("阶段=ttft")),
        "跳过原因必须保留 provider 失败证据：{:?}",
        outcome.skipped_reason
    );
}

/// 反思地点分桶夹具共用的空信封。
fn envelope() -> TurnOutcomeEnvelope {
    TurnOutcomeEnvelope {
        conversation_id: "conversation-1".to_owned(),
        turn_id: "turn-1".to_owned(),
        agent_path: "/root".to_owned(),
        user_intent_summary: "使用中文".to_owned(),
        assistant_outcome_summary: "已处理".to_owned(),
        user_message_ref: "message:user:1".to_owned(),
        execution_evidence: ExecutionEvidenceIndex::default(),
        selected_skill: None,
        final_status: TurnFinalStatus::Completed,
    }
}

#[test]
fn local_pre_filter_skips_only_trivial_zero_tool_and_non_completed_turns() {
    use axon_agent_runtime::{
        ExecutionEvidenceKind, ExecutionEvidenceRecord, ExecutionEvidenceStatus,
    };

    let mut short_chat = envelope();
    short_chat.user_intent_summary = "今天天气如何？".to_owned();
    assert!(should_skip_semantic_salience_locally(&short_chat).is_some());

    let mut preference_chat = envelope();
    preference_chat.user_intent_summary = "以后回答简洁一点".to_owned();
    assert_eq!(
        should_skip_semantic_salience_locally(&preference_chat),
        None
    );

    let mut distinction_chat = envelope();
    distinction_chat.user_intent_summary = "这两者有什么区别？".to_owned();
    assert!(should_skip_semantic_salience_locally(&distinction_chat).is_some());

    let mut explicit_ban_chat = envelope();
    explicit_ban_chat.user_intent_summary = "以后别再用旧写法了".to_owned();
    assert_eq!(
        should_skip_semantic_salience_locally(&explicit_ban_chat),
        None
    );

    let mut fatigue_zh_chat = envelope();
    fatigue_zh_chat.user_intent_summary = "今天好累".to_owned();
    assert_eq!(
        should_skip_semantic_salience_locally(&fatigue_zh_chat),
        None
    );

    let mut fatigue_en_chat = envelope();
    fatigue_en_chat.user_intent_summary = "I'm exhausted".to_owned();
    assert_eq!(
        should_skip_semantic_salience_locally(&fatigue_en_chat),
        None
    );

    let mut long_chat = envelope();
    long_chat.user_intent_summary = "这是一段超过六十个字符的详细架构需求描述，".repeat(3);
    assert_eq!(should_skip_semantic_salience_locally(&long_chat), None);

    let mut with_verified_tool = envelope();
    with_verified_tool.user_intent_summary = "修一下".to_owned();
    with_verified_tool.execution_evidence = ExecutionEvidenceIndex {
        records: vec![ExecutionEvidenceRecord {
            evidence_ref: "receipt:1".to_owned(),
            tool_name: "builtin.read_file".to_owned(),
            status: ExecutionEvidenceStatus::Verified,
            kind: ExecutionEvidenceKind::Validation,
            runtime_verified: true,
            verification_refs: Vec::new(),
        }],
    };
    assert_eq!(
        should_skip_semantic_salience_locally(&with_verified_tool),
        None
    );

    let mut failed_turn = with_verified_tool;
    failed_turn.final_status = TurnFinalStatus::Failed;
    assert!(should_skip_semantic_salience_locally(&failed_turn).is_some());
}
/// 解析预算裁剪后的消息，校验前缀并反序列化事实包。
fn parse_budgeted(payload: &str) -> TurnOutcomeEnvelope {
    let json = payload
        .strip_prefix(SEMANTIC_SALIENCE_MESSAGE_PREFIX)
        .expect("评估消息必须保留固定前缀");
    serde_json::from_str(json).expect("裁剪后的事实包必须仍是合法 JSON")
}

fn evidence_record(
    index: usize,
    kind: ExecutionEvidenceKind,
    status: ExecutionEvidenceStatus,
) -> ExecutionEvidenceRecord {
    ExecutionEvidenceRecord {
        evidence_ref: format!("receipt:{}", index + 1),
        tool_name: "builtin.shell_command".to_owned(),
        status,
        kind,
        runtime_verified: status != ExecutionEvidenceStatus::Attempted,
        verification_refs: Vec::new(),
    }
}

/// 巨大 UTF-8 与超长标识必须被压进 24 KiB，且裁剪后的 JSON 仍可反序列化。
#[test]
fn budget_caps_huge_utf8_payload_at_24_kib() {
    let mut envelope = envelope();
    envelope.user_intent_summary = format!("{}{}", "汉".repeat(4_000), "😀".repeat(2_000));
    envelope.assistant_outcome_summary = "\\".repeat(8_000);
    envelope.conversation_id = "会话".repeat(2_000);

    let payload = budget_semantic_payload(&envelope).expect("预算裁剪必须成功");

    assert!(
        payload.message.len() <= SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES,
        "实际 {} 字节超过 24 KiB",
        payload.message.len()
    );
    assert!(payload.report.trimmed(), "超预算输入必须留下裁剪痕迹");
    assert!(payload.report.total_bytes <= SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES);
    let bounded = parse_budgeted(&payload.message);
    assert!(!bounded.user_intent_summary.is_empty());
    assert_eq!(
        envelope.conversation_id.chars().count(),
        4_000,
        "入参不得被就地改写"
    );
}

/// 证据条数与单条验证引用都必须收敛到契约上限，且不产生悬空引用。
#[test]
fn budget_caps_evidence_records_and_verification_refs_without_dangling_refs() {
    let mut records = Vec::new();
    for index in 0..20 {
        records.push(evidence_record(
            index,
            ExecutionEvidenceKind::ArtifactWrite,
            ExecutionEvidenceStatus::Verified,
        ));
    }
    for index in 20..40 {
        records.push(evidence_record(
            index,
            ExecutionEvidenceKind::Validation,
            ExecutionEvidenceStatus::Verified,
        ));
    }
    for record in records.iter_mut().take(20) {
        record.verification_refs = (20..40)
            .map(|index| format!("receipt:{}", index + 1))
            .collect();
    }
    for index in 40..240 {
        records.push(evidence_record(
            index,
            ExecutionEvidenceKind::ToolExecution,
            ExecutionEvidenceStatus::Executed,
        ));
    }
    let mut envelope = envelope();
    envelope.execution_evidence = ExecutionEvidenceIndex { records };

    let payload = budget_semantic_payload(&envelope).expect("预算裁剪必须成功");
    let bounded = parse_budgeted(&payload.message);
    let kept = &bounded.execution_evidence.records;

    assert_eq!(kept.len(), SEMANTIC_SALIENCE_MAX_EVIDENCE_RECORDS);
    assert!(
        payload.message.len() <= SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES,
        "证据上限本身也必须服从 24 KiB 总预算"
    );
    let allowed = bounded.evidence_refs();
    for record in kept {
        assert!(
            record.verification_refs.len() <= SEMANTIC_SALIENCE_MAX_VERIFICATION_REFS,
            "单条验证引用不得超过 8 条"
        );
        for reference in &record.verification_refs {
            assert!(
                allowed.contains(reference.as_str()),
                "不得出现悬空验证引用：{reference}"
            );
        }
    }
    assert!(
        kept.iter()
            .any(|record| record.evidence_ref == "receipt:21"),
        "保留记录的 receipt 身份必须是原始序号，不能重新编号"
    );
    assert_eq!(
        envelope.execution_evidence.records.len(),
        240,
        "原始归档必须保持完整"
    );
    assert_eq!(payload.report.dropped_verification_refs, 20 * 12);
}

/// 边界：引用正好 8 条时不裁剪，第 9 条才触发截断。
#[test]
fn budget_boundary_truncates_only_refs_above_eight() {
    let mut records = vec![evidence_record(
        0,
        ExecutionEvidenceKind::ArtifactWrite,
        ExecutionEvidenceStatus::Verified,
    )];
    for index in 1..=8 {
        records.push(evidence_record(
            index,
            ExecutionEvidenceKind::Validation,
            ExecutionEvidenceStatus::Verified,
        ));
    }
    for record in records.iter_mut().take(1) {
        record.verification_refs = (1..=8)
            .map(|index| format!("receipt:{}", index + 1))
            .collect();
    }
    let mut envelope = envelope();
    envelope.execution_evidence = ExecutionEvidenceIndex { records };

    let payload = budget_semantic_payload(&envelope).expect("预算裁剪必须成功");
    let bounded = parse_budgeted(&payload.message);
    assert_eq!(
        bounded.execution_evidence.records[0]
            .verification_refs
            .len(),
        8
    );
    assert_eq!(payload.report.dropped_verification_refs, 0);
    assert_eq!(bounded.execution_evidence.records.len(), 9);

    let mut nine = envelope.clone();
    nine.execution_evidence.records.push(evidence_record(
        9,
        ExecutionEvidenceKind::Validation,
        ExecutionEvidenceStatus::Verified,
    ));
    nine.execution_evidence.records[0]
        .verification_refs
        .push("receipt:10".to_owned());

    let payload = budget_semantic_payload(&nine).expect("预算裁剪必须成功");
    let bounded = parse_budgeted(&payload.message);
    assert_eq!(
        bounded.execution_evidence.records[0]
            .verification_refs
            .len(),
        8
    );
    assert_eq!(payload.report.dropped_verification_refs, 1);
}

/// 常规小事实包必须零改动通过，避免预算逻辑改变正常输入。
#[test]
fn budget_keeps_small_envelope_byte_identical() {
    let mut envelope = envelope();
    envelope.execution_evidence = ExecutionEvidenceIndex {
        records: vec![evidence_record(
            0,
            ExecutionEvidenceKind::Validation,
            ExecutionEvidenceStatus::Verified,
        )],
    };
    let expected = format!(
        "{SEMANTIC_SALIENCE_MESSAGE_PREFIX}{}",
        serde_json::to_string(&envelope).expect("原始事实包可序列化")
    );

    let payload = budget_semantic_payload(&envelope).expect("预算裁剪必须成功");

    assert!(!payload.report.trimmed());
    assert_eq!(payload.message, expected);
    assert_eq!(payload.report.kept_records, 1);
}

/// 转义膨胀最严重的引号、反斜杠与控制字符同样不得突破硬预算。
#[test]
fn budget_handles_escape_heavy_text_and_keeps_json_parseable() {
    let mut envelope = envelope();
    envelope.user_intent_summary = "\"\\\u{1}\n".repeat(4_000);
    envelope.assistant_outcome_summary = "\u{7f}".repeat(6_000);

    let payload = budget_semantic_payload(&envelope).expect("预算裁剪必须成功");

    assert!(payload.message.len() <= SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES);
    let bounded = parse_budgeted(&payload.message);
    assert!(
        bounded.user_intent_summary.contains("预算裁剪"),
        "转义膨胀的摘要必须留下可见裁剪标记"
    );
    assert!(bounded.assistant_outcome_summary.len() < 6_000);
}

/// 调用回执被裁掉时，Skill 结论必须退回未验证，不能留下无据可查的引用。
#[test]
fn budget_demotes_skill_when_invocation_receipt_is_dropped() {
    let mut records = Vec::new();
    for index in 0..70 {
        records.push(evidence_record(
            index,
            ExecutionEvidenceKind::ArtifactWrite,
            ExecutionEvidenceStatus::Executed,
        ));
    }
    records.push(evidence_record(
        70,
        ExecutionEvidenceKind::SkillInvocation,
        ExecutionEvidenceStatus::Executed,
    ));
    records.push(evidence_record(
        71,
        ExecutionEvidenceKind::Validation,
        ExecutionEvidenceStatus::Verified,
    ));
    let mut envelope = envelope();
    envelope.execution_evidence = ExecutionEvidenceIndex { records };
    envelope.selected_skill = Some(SelectedSkillExecution {
        skill_name: "release-notes".to_owned(),
        execution_verified: true,
        evidence_refs: vec!["receipt:71".to_owned(), "receipt:72".to_owned()],
    });

    let payload = budget_semantic_payload(&envelope).expect("预算裁剪必须成功");
    let bounded = parse_budgeted(&payload.message);
    let skill = bounded.selected_skill.expect("Skill 结论仍然保留");

    assert!(!skill.execution_verified, "调用回执不可见时必须退回未验证");
    assert!(skill.evidence_refs.is_empty());
    assert!(payload.report.selected_skill_demoted);
    assert_eq!(payload.report.dropped_skill_refs, 2);
}

/// 超长标识字段必须被截短而不是撑爆预算，且原始归档保持可核验的完整内容。
#[test]
fn budget_bounds_oversized_identifiers_and_preserves_archive() {
    let mut envelope = envelope();
    envelope.conversation_id = "c".repeat(50_000);
    envelope.user_message_ref = format!("message:user:{}", "x".repeat(20_000));
    let archived = serde_json::to_string(&envelope).expect("原始事实包可序列化");

    let payload = budget_semantic_payload(&envelope).expect("预算裁剪必须成功");

    assert!(payload.message.len() <= SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES);
    assert!(payload.report.identifiers_truncated >= 2);
    assert!(
        serde_json::to_string(&envelope).expect("原始事实包仍可序列化") == archived,
        "裁剪不得影响原始归档"
    );
    assert!(archived.len() > SEMANTIC_SALIENCE_INPUT_BUDGET_BYTES);
}
