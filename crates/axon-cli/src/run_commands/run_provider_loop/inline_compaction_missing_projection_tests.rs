use super::super::tests::temp_workspace;
use super::tests::{
    fixture_record, initialize_session, request_with_rollover, restore, run_rollover,
};
use super::*;
use crate::run_commands::run_thread_store::mirror_session_to_thread;

#[test]
fn advanced_window_without_projection_restores_without_archived_history() {
    let root = temp_workspace("missing-window-projection");
    let request = request_with_rollover(root.clone());
    let session_dir = initialize_session(&request);
    SessionNotesRuntime::write_note_file(&session_dir, "progress.md", "已验证事实", 1).unwrap();
    let notes = SessionNotes::load_from_session(&session_dir)
        .unwrap()
        .unwrap();
    WindowRolloverEngine::archive_active_window(
        &session_dir,
        notes.window_number,
        notes.current_window_id,
        notes.revision,
        "missing-projection",
        &request.model_payload.messages,
        2,
    )
    .unwrap();
    let restored = restore(&request).expect("缺少活动窗口投影不得阻断会话继续");
    assert!(
        restored.is_empty(),
        "缺投影不得装载旧历史，按空历史开启当前窗口：{restored:?}"
    );
    assert!(
        axon_session::ThreadService::new(axon_session::JsonlThreadEventStore)
            .read_thread(&root, &request.run_session_id)
            .unwrap()
            .compacted_history
            .is_some(),
        "恢复时必须补写空窗口投影，后续恢复回到正常路径"
    );
    assert!(
        !WindowRolloverEngine::read_archive_shard(&session_dir, 1)
            .unwrap()
            .is_empty(),
        "降级恢复不得删除归档数据"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// 缺投影按空历史开启当前窗口并补写空投影；之后追加的轮次走正常投影路径可见。
#[test]
fn missing_projection_starts_empty_and_heals_for_following_turns() {
    let root = temp_workspace("missing-projection-heal");
    let mut request = request_with_rollover(root.clone());
    request.prompt = "换窗前旧问题".to_owned();
    let session_dir = initialize_session(&request);
    let notes = SessionNotes::load_from_session(&session_dir)
        .unwrap()
        .unwrap();
    let archive_ms = i64::try_from(axon_time::unix_now_ms()).unwrap() + 60_000;
    WindowRolloverEngine::archive_active_window(
        &session_dir,
        notes.window_number,
        notes.current_window_id,
        notes.revision,
        "missing-projection-heal",
        &request.model_payload.messages,
        archive_ms,
    )
    .unwrap();
    let first = restore(&request).expect("缺少活动窗口投影不得阻断会话继续");
    assert!(
        first.is_empty(),
        "缺投影首次恢复必须不装载任何旧历史：{first:?}"
    );
    assert!(
        axon_session::ThreadService::new(axon_session::JsonlThreadEventStore)
            .read_thread(&root, &request.run_session_id)
            .unwrap()
            .compacted_history
            .is_some(),
        "首次恢复必须补写空窗口投影"
    );
    let mut later = fixture_record(&request);
    later.prompt = "恢复后新问题".to_owned();
    later.assistant_part_id = "assistant-part-after-heal".to_owned();
    later.created_at_ms = later.created_at_ms.saturating_add(60_000);
    later.response = "恢复后新回复".to_owned();
    mirror_session_to_thread(&request.config_path, &later).unwrap();
    let second = restore(&request).expect("补写投影后的恢复必须走正常路径");
    assert!(
        !second
            .iter()
            .any(|message| message.content.contains("换窗前旧问题")),
        "旧轮次不得在补投影后回流：{second:?}"
    );
    assert!(
        second
            .iter()
            .any(|message| message.content.contains("恢复后新问题")),
        "恢复后追加的新轮次必须可见：{second:?}"
    );
    assert!(
        second
            .iter()
            .any(|message| message.content.contains("恢复后新回复")),
        "恢复后追加的新回复必须可见：{second:?}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// 投影完好时恢复不得读 SessionNotes：笔记损坏也不得成为正常恢复的新失败面。
#[test]
fn present_projection_restores_even_when_session_notes_unreadable() {
    let root = temp_workspace("present-projection-corrupt-notes");
    let request = request_with_rollover(root.clone());
    let session_dir = initialize_session(&request);
    SessionNotesRuntime::write_note_file(&session_dir, "progress.md", "已验证事实", 1).unwrap();
    run_rollover(&request).expect("正常换窗必须成功");
    assert!(
        axon_session::ThreadService::new(axon_session::JsonlThreadEventStore)
            .read_thread(&root, &request.run_session_id)
            .unwrap()
            .compacted_history
            .is_some(),
        "前置条件：活动窗口投影必须已写入"
    );
    std::fs::write(session_dir.join("session_notes.json"), b"{broken").unwrap();
    let restored = restore(&request).expect("有活动窗口投影时不得因笔记不可读而拒绝恢复");
    assert!(
        restored
            .iter()
            .any(|message| message.content.contains("换窗后最终回复")),
        "投影历史必须照常恢复：{restored:?}"
    );
    std::fs::remove_dir_all(root).unwrap();
}
