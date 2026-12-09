use axon_agent_runtime::{
    ExecutionEvidenceIndex, SemanticMemoryCandidateType, SemanticSalienceAssessment,
    SemanticSalienceSignals, TurnFinalStatus, TurnOutcomeEnvelope,
};

use crate::run_commands::run_semantic_salience::{
    completed_semantic_assessment, parse_semantic_assessment, semantic_salience_output_schema,
    should_skip_semantic_salience_locally, skip_semantic_assessment,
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
