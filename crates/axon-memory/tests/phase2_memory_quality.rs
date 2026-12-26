//! 记忆质量增强 Phase 2 集成测试：反模式参与召回排序，动态半衰期进入视图。

use axon_domain::MemoryKind;
use axon_memory::{
    CardWriteDraft, LibraryRuntime, MemoryHybridQuery, MemoryHybridScope, personal_memory_scope,
};

fn draft(
    kind: MemoryKind,
    title: &str,
    summary: &str,
    evidence: &str,
    anti_pattern: Option<&str>,
    body: Option<&str>,
) -> CardWriteDraft {
    CardWriteDraft {
        kind,
        summary: summary.to_owned(),
        evidence: evidence.to_owned(),
        title: Some(title.to_owned()),
        trigger_cue: Some("处理检索排序问题时触发".to_owned()),
        anti_pattern: anti_pattern.map(str::to_owned),
        tags: vec!["quality-phase2".to_owned()],
        body: body.map(str::to_owned),
        supersedes_ids: Vec::new(),
        confidence_bp: 8_500,
        importance_bp: 8_000,
        source_session: Some("phase2-test".to_owned()),
        palace_anchor: false,
        palace_loci: Vec::new(),
        modality: None,
        depends_on: Vec::new(),
        derived_from: Vec::new(),
        caused_by: Vec::new(),
    }
}

#[test]
fn anti_pattern_tokens_are_indexed_and_outrank_lower_weight_sections() {
    let temp = axon_test_support::test_temp_dir();
    let root = temp.path().join("lib");
    let lib = LibraryRuntime::open(root.clone(), false).unwrap();
    let vectors = std::sync::Arc::new(axon_memory::embedding::MemoryVectorStore::default());
    lib.attach_vector_store(std::sync::Arc::clone(&vectors));
    let now = 1_800_000_000_000u64;
    let ns = "workspace:phase2";
    let query = "zorblax";

    let anti_card = lib
        .write_card(
            draft(
                MemoryKind::Knowledge,
                "排序规范甲",
                "统一提炼检索词元并保持文档长度稳定",
                "证据来自压测记录甲乙",
                Some("避免 zorblax 这种禁用写法进入生产配置"),
                None,
            ),
            now,
            None,
            ns,
            None,
            false,
        )
        .unwrap()
        .card;
    let body_card = lib
        .write_card(
            draft(
                MemoryKind::Knowledge,
                "排序规范乙",
                "统一提炼检索词元并保持文档长度稳定。",
                "证据来自压测记录甲乙丙",
                None,
                Some("避免 zorblax 这种禁用写法进入生产配置"),
            ),
            now,
            None,
            ns,
            None,
            false,
        )
        .unwrap()
        .card;

    let run_query = |runtime: &LibraryRuntime,
                     vectors: &axon_memory::embedding::MemoryVectorStore| {
        runtime.search(
            &MemoryHybridQuery {
                query_text: query.to_owned(),
                query_embedding: None,
                limit: 10,
                now_ms: now + 1_000,
                scope: Some(MemoryHybridScope {
                    user_ref: None,
                    namespace_ref: ns.to_owned(),
                }),
                kinds: None,
                time_range: None,
                max_tokens: None,
                modality: None,
            },
            None,
            vectors,
        )
    };

    let warm = run_query(&lib, &vectors);
    assert!(warm.len() >= 2, "两张卡都应命中查询词");
    assert_eq!(
        warm[0].record.record.id.0, anti_card.card_id,
        "anti_pattern 权重 1.5 应高于正文 1.0"
    );
    assert!(
        warm.iter()
            .find(|hit| hit.record.record.id.0 == anti_card.card_id)
            .unwrap()
            .score_basis_points
            > warm
                .iter()
                .find(|hit| hit.record.record.id.0 == body_card.card_id)
                .unwrap()
                .score_basis_points
    );

    assert!(lib.compact_now(true).unwrap());
    drop(lib);
    let reopened = LibraryRuntime::open(root, false).unwrap();
    let cold = run_query(&reopened, &vectors);
    assert_eq!(
        cold[0].record.record.id.0, anti_card.card_id,
        "侧车索引重建后 anti_pattern 权重仍应保留"
    );
}

#[test]
fn record_view_half_life_days_tracks_success_and_failure_stats() {
    let temp = axon_test_support::test_temp_dir();
    let lib = LibraryRuntime::open(temp.path().join("lib"), false).unwrap();
    let now = 1_800_000_000_000u64;
    let scope = personal_memory_scope("owner");
    let card = lib
        .write_card(
            draft(
                MemoryKind::Preference,
                "输出偏好",
                "回复先给结论再给依据",
                "用户多次确认",
                None,
                None,
            ),
            now,
            scope.user_ref.clone(),
            &scope.namespace_ref,
            None,
            false,
        )
        .unwrap()
        .card;
    let baseline = card
        .to_record(now, None, axon_memory::CardLiveStats::default())
        .half_life_days;
    let boosted = card
        .to_record(
            now,
            None,
            axon_memory::CardLiveStats {
                success_count: 2,
                ..Default::default()
            },
        )
        .half_life_days;
    let penalized = card
        .to_record(
            now,
            None,
            axon_memory::CardLiveStats {
                fail_count: 2,
                ..Default::default()
            },
        )
        .half_life_days;
    assert_eq!(baseline, 365);
    assert!(boosted >= baseline);
    assert!(penalized < baseline);
    assert!(penalized >= axon_memory::MEMORY_STRENGTH_MIN_DAYS);
}
