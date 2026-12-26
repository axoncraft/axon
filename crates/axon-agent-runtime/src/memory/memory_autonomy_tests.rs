use axon_domain::{
    MemoryCandidateId, MemoryId, MemoryKind, MemoryRecord, MemorySourceOrigin, MemorySourceTrace,
    MemoryState,
};
use axon_memory::MemoryCardRecord;

use super::{
    MEMORY_AUTONOMY_REASON_FAILED_REPLAY, MemoryAutonomyFeedbackInput,
    MemoryAutonomyFeedbackRuntime, SAMPLE_CONFIDENCE_FLOOR_BP, SAMPLE_IMPORTANCE_FLOOR_BP,
    boost_record, downrank_record,
};

fn record(
    memory_id: u64,
    content_ref: &str,
    source_origin: Option<MemorySourceOrigin>,
) -> MemoryCardRecord {
    MemoryCardRecord {
        memory_kind: MemoryKind::Knowledge,
        record: MemoryRecord {
            id: MemoryId(memory_id),
            candidate_id: MemoryCandidateId(memory_id),
            state: MemoryState::Active,
            content_ref: Some(content_ref.to_owned()),
            source_trace: source_origin.map(|origin| MemorySourceTrace {
                origin,
                session_id: None,
                cell_id: None,
                summary: format!("summary-{memory_id}"),
                evidence_ref: Some(format!("evidence-{memory_id}")),
            }),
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
        archived_at_ms: None,
        prompt_text_persisted: false,
        raw_payload_persisted: false,
        remote_write_allowed: false,
        uri: content_ref.to_owned(),
        title: None,
        trigger_cue: None,
        anti_pattern: None,
        tags: Vec::new(),
        evidence: format!("evidence-{memory_id}"),
        body: String::new(),
        workspace_root: None,
        superseded_by_id: None,
        superseded_by_uri: None,
        superseded: false,
        half_life_days: 180,
        decayed_score_basis_points: 7_000,
        relative_path: format!("cards/knowledge/test-{memory_id}.md"),
        scope: "workspace",
        origin_code: "agent_knowledge",
        palace_anchor: false,
        palace_loci: Vec::new(),
        modality: "text".to_owned(),
        disputed: false,
        upstream_disputed: false,
        unreferenced_streak: 0,
        confidence_offset_bp: 0,
        graph_edge_count: 0,
    }
}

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
    assert_eq!(output.records[0].record.state, MemoryState::Archived);
}

#[test]
fn forgets_strong_negative_low_value_records_with_tombstone() {
    let mut low = record(
        1,
        "mem:stale",
        Some(MemorySourceOrigin::DebuggingExperience),
    );
    low.memory_kind = MemoryKind::Experience;
    low.confidence_basis_points = 1_200;
    low.importance_basis_points = 1_200;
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
    assert_eq!(first.records[0].fail_count, 1);

    let mut forgotten = first.report.forgotten_records;
    let mut archived = first.report.archived_records;
    let mut forgotten_ids = first.forgotten_memory_ids.clone();
    let mut pending = first.records;
    let mut last = None;
    for step in 0..6_u64 {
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
        forgotten_ids.extend(next.forgotten_memory_ids.iter().copied());
        pending = next.records.clone();
        last = Some(next);
    }
    let output = last.expect("至少执行一次反馈");
    assert!(
        forgotten + archived >= 1,
        "连续强负反馈必须让记忆退出召回（遗忘 {forgotten} / 归档 {archived}）"
    );
    if forgotten > 0 {
        assert_eq!(output.records[0].record.state, MemoryState::Archived);
        assert!(
            forgotten_ids.contains(&1),
            "遗忘路径必须把记录 ID 加入 forgotten_memory_ids"
        );
    } else {
        assert!(
            output.records[0].archived_at_ms.is_some(),
            "未走遗忘路径时必须以归档退出召回"
        );
    }
}

#[test]
fn protects_profile_preference_anchor_and_knowledge_from_auto_forget() {
    let mut profile = record(1, "mem:profile", Some(MemorySourceOrigin::AgentUserContext));
    profile.memory_kind = MemoryKind::Profile;
    let mut pref = record(2, "mem:pref", Some(MemorySourceOrigin::AgentUserContext));
    pref.memory_kind = MemoryKind::Preference;
    let mut anchor = record(
        3,
        "mem:anchor",
        Some(MemorySourceOrigin::DebuggingExperience),
    );
    anchor.memory_kind = MemoryKind::Experience;
    anchor.palace_anchor = true;
    let mut know = record(4, "mem:know", Some(MemorySourceOrigin::AgentKnowledge));
    know.memory_kind = MemoryKind::Knowledge;
    know.confidence_basis_points = 1_200;
    know.importance_basis_points = 1_200;

    let mut pending = vec![profile, pref, anchor, know];
    let mut forgotten_total = 0;
    for step in 0..8_u64 {
        let next = MemoryAutonomyFeedbackRuntime
            .apply(MemoryAutonomyFeedbackInput {
                records: pending,
                adopted_hit_refs: Vec::new(),
                downrank_hit_refs: vec![
                    "mem:profile".to_owned(),
                    "mem:pref".to_owned(),
                    "mem:anchor".to_owned(),
                    "mem:know".to_owned(),
                ],
                scope_mismatch_hit_refs: Vec::new(),
                failed_tool_count: 1,
                run_completed: false,
                now_ms: 2_000 + step,
            })
            .expect("自治反馈应成功");
        forgotten_total += next.report.forgotten_records;
        pending = next.records;
    }
    assert_eq!(forgotten_total, 0);
    assert!(pending[0].archived_at_ms.is_none());
    assert!(pending[1].archived_at_ms.is_none());
    assert!(pending[2].archived_at_ms.is_none());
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
