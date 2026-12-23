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
        !restored
            .iter()
            .any(|message| message.content.contains("不应复活的旧工具输出")),
        "已归档旧历史不得装回模型：{restored:?}"
    );
    assert!(
        restored
            .iter()
            .any(|message| message.content == "修复构建失败"),
        "换窗后新建/重置线程的当前轮次必须照常恢复：{restored:?}"
    );
    assert!(
        !WindowRolloverEngine::read_archive_shard(&session_dir, 1)
            .unwrap()
            .is_empty(),
        "降级恢复不得删除归档数据"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// 投影缺失且 thread 仍带着跨窗旧轮次时：旧轮次不加载，归档时间之后的当前窗口轮次保留。
#[test]
fn missing_projection_skips_archived_turns_and_keeps_current_window_turns() {
    let root = temp_workspace("missing-projection-filter");
    let mut request = request_with_rollover(root.clone());
    request.prompt = "旧窗口旧问题".to_owned();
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
        "missing-projection-filter",
        &request.model_payload.messages,
        archive_ms,
    )
    .unwrap();
    let mut record = fixture_record(&request);
    record.prompt = "新窗口问题".to_owned();
    record.assistant_part_id = "assistant-part-new-window".to_owned();
    record.created_at_ms = u64::try_from(archive_ms + 5_000).unwrap();
    record.response = "新窗口回复".to_owned();
    mirror_session_to_thread(&request.config_path, &record).unwrap();
    let restored = restore(&request).expect("缺少活动窗口投影不得阻断会话继续");
    assert!(
        !restored
            .iter()
            .any(|message| message.content.contains("旧窗口旧问题")),
        "归档时间之前的旧轮次不得装载：{restored:?}"
    );
    assert!(
        restored
            .iter()
            .any(|message| message.content.contains("新窗口问题")),
        "当前窗口的用户输入必须保留：{restored:?}"
    );
    assert!(
        restored
            .iter()
            .any(|message| message.content.contains("新窗口回复")),
        "当前窗口的回复必须保留：{restored:?}"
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
