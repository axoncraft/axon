use super::*;

#[test]
fn voice_handoff_registry_deduplicates_within_fifteen_seconds() {
    let mut registry = VoiceHandoffRegistry::new();
    let now = Instant::now();
    let stop = Arc::new(AtomicBool::new(false));
    let first_id = registry.register(
        "int-1".to_owned(),
        "Run   cargo test".to_owned(),
        Arc::clone(&stop),
        now,
    );
    assert_eq!(first_id, "handoff-1");
    assert_eq!(
        registry.check_duplicate("  run cargo   test ", now + Duration::from_secs(5)),
        Some("handoff-1".to_owned())
    );
    assert_eq!(
        registry.check_duplicate("run cargo test", now + Duration::from_secs(16)),
        None
    );

    drop(registry);
    assert!(stop.load(Ordering::Relaxed));
}

#[test]
fn safe_announcer_defers_when_speaking_or_busy_and_drains_when_quiet() {
    let mut announcer = SafeAnnouncer::new();
    announcer.push(SafeAnnouncement::Completed {
        handoff_id: "handoff-1".to_owned(),
        instruction: "构建项目".to_owned(),
        summary: "全部通过".to_owned(),
    });
    assert!(
        announcer
            .pop_if_ready(TurnPhase::Thinking, false, false)
            .is_none()
    );
    assert!(
        announcer
            .pop_if_ready(TurnPhase::Listening, true, false)
            .is_none()
    );
    assert!(
        announcer
            .pop_if_ready(TurnPhase::Listening, false, true)
            .is_none()
    );
    let item = announcer.pop_if_ready(TurnPhase::Listening, false, false);
    assert!(matches!(item, Some(SafeAnnouncement::Completed { .. })));
    assert!(
        announcer
            .pop_if_ready(TurnPhase::Listening, false, false)
            .is_none()
    );
}

#[test]
fn cancel_target_distinguishes_queued_and_running() {
    let mut registry = VoiceHandoffRegistry::new();
    let now = Instant::now();
    let h1 = registry.register(
        "int-1".to_owned(),
        "任务一".to_owned(),
        Arc::new(AtomicBool::new(false)),
        now,
    );
    let h2 = registry.register(
        "int-2".to_owned(),
        "任务二".to_owned(),
        Arc::new(AtomicBool::new(false)),
        now + Duration::from_secs(20),
    );
    assert_eq!(
        registry.cancel_target(Some(&h1)),
        CancelTarget::Running(h1.clone())
    );
    assert_eq!(
        registry.cancel_target(Some(&h2)),
        CancelTarget::Queued(h2.clone())
    );
    assert!(
        registry
            .mark_completed("int-1", "done".to_owned())
            .is_some()
    );
    assert_eq!(
        registry.cancel_target(Some(&h1)),
        CancelTarget::AlreadyFinished(h1)
    );
    assert_eq!(registry.cancel_target(Some(&h2)), CancelTarget::Running(h2));
}

#[test]
fn registry_evicts_finished_over_limit_and_clips_long_summary() {
    let mut registry = VoiceHandoffRegistry::new();
    let base = Instant::now();
    for idx in 0..=MAX_HANDOFF_ENTRIES + 4 {
        let iid = format!("int-{idx}");
        registry.register(
            iid.clone(),
            format!("唯一指令-{idx}"),
            Arc::new(AtomicBool::new(false)),
            base + Duration::from_secs(idx as u64 * 20),
        );
        assert!(
            registry
                .mark_completed(&iid, "字".repeat(MAX_SUMMARY_CHARS + 50))
                .is_some()
        );
    }
    assert_eq!(registry.entries.len(), MAX_HANDOFF_ENTRIES);
    let snap = registry.snapshot();
    let outcome = snap.last().unwrap().outcome.as_deref().unwrap();
    assert!(outcome.starts_with(&"字".repeat(MAX_SUMMARY_CHARS)));
    assert!(outcome.ends_with("（其余细节已省略）"));
}

#[test]
fn safe_announcer_evicts_progress_before_terminal_results() {
    let mut announcer = SafeAnnouncer::new();
    let terminal = SafeAnnouncement::Completed {
        handoff_id: "handoff-9".to_owned(),
        instruction: "发版".to_owned(),
        summary: "已经完成".to_owned(),
    };
    announcer.push(terminal.clone());
    for idx in 0..MAX_SAFE_ANNOUNCEMENTS + 4 {
        announcer.push(SafeAnnouncement::Progress {
            text: format!("进度{idx}"),
        });
    }
    assert_eq!(announcer.queue.len(), MAX_SAFE_ANNOUNCEMENTS);
    assert!(announcer.queue.iter().any(|item| *item == terminal));
}

#[test]
fn clip_summary_prefers_sentence_boundary_and_reports_omission() {
    let first = format!("第一句结论。{}", "续".repeat(MAX_SUMMARY_CHARS));
    let clipped = clip_summary(&first);
    assert!(clipped.starts_with("第一句结论。"));
    assert!(clipped.ends_with("（其余细节已省略）"));
    assert!(clipped.chars().count() <= MAX_SUMMARY_CHARS + "（其余细节已省略）".chars().count());
}

#[test]
fn snapshot_and_status_summary_report_elapsed_wait_for_active_handoffs() {
    let mut registry = VoiceHandoffRegistry::new();
    let started = Instant::now() - Duration::from_secs(95);
    registry.register(
        "int-elapsed".to_owned(),
        "检查日志".to_owned(),
        Arc::new(AtomicBool::new(false)),
        started,
    );
    assert!(registry.snapshot()[0].elapsed_secs.unwrap_or_default() >= 95);
    assert!(format_entry_summary(&registry.entries[0]).contains("已等待约 1 分 35 秒"));
    assert!(
        registry
            .format_status_summary(None)
            .contains("已等待约 1 分")
    );
}
