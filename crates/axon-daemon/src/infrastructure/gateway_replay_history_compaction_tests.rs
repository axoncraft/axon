//! 历史页压缩与字节预算的契约：只折叠被后帧覆盖的运行中工具快照，其它帧原样保留。

use super::history_compaction::{
    compact_superseded_tool_progress, estimated_history_event_bytes, would_exceed_page_budget,
};
use super::payload_with_interaction;
use axon_domain::DaemonSessionId;
use axon_session::SessionEventRecord;

fn wire_record(sequence: u64, payload: serde_json::Value) -> SessionEventRecord {
    SessionEventRecord {
        session_id: DaemonSessionId::new("session-history-compaction").expect("会话 ID"),
        sequence,
        generation: "gen-1".to_owned(),
        event_type: "wire_event".to_owned(),
        payload_json: payload.to_string(),
        emitted_at_ms: sequence,
    }
}

fn tool_result(part_id: &str, status: &str, preview: &str) -> serde_json::Value {
    serde_json::json!({
        "interactionId": "interaction-history-compaction",
        "kind": {
            "type": "toolResult",
            "payload": {
                "partId": part_id,
                "status": status,
                "stream": "stdout",
                "summary": preview,
                "outputPreview": preview,
            }
        }
    })
}

fn kept_sequences(records: &[SessionEventRecord]) -> Vec<u64> {
    let refs: Vec<&SessionEventRecord> = records.iter().collect();
    compact_superseded_tool_progress(&refs)
        .into_iter()
        .map(|record| record.sequence)
        .collect()
}

#[test]
fn running_tool_snapshots_collapse_when_a_later_frame_supersedes_them() {
    let big = "x".repeat(8 * 1024);
    let records = vec![
        wire_record(
            1,
            serde_json::json!({
                "interactionId": "interaction-history-compaction",
                "kind": {
                    "type": "toolCall",
                    "payload": {"partId": "tool-part:1", "toolName": "builtin.shell_command"}
                }
            }),
        ),
        wire_record(2, tool_result("tool-part:1", "running", &big)),
        wire_record(3, tool_result("tool-part:1", "running", &big)),
        wire_record(4, tool_result("tool-part:2", "running", &big)),
        wire_record(5, tool_result("tool-part:1", "completed", "done-1")),
        wire_record(6, tool_result("tool-part:2", "running", &big)),
        wire_record(7, tool_result("tool-part:2", "failed", "failed-2")),
    ];
    let raw_bytes: usize = records.iter().map(|record| record.payload_json.len()).sum();

    assert_eq!(
        kept_sequences(&records),
        vec![1, 5, 7],
        "同一 partId 的运行中快照被后续帧（运行中或终态）覆盖，终态回执与其它事件必须保留"
    );

    let refs: Vec<&SessionEventRecord> = records.iter().collect();
    let kept = compact_superseded_tool_progress(&refs);
    let kept_bytes: usize = kept.iter().map(|record| record.payload_json.len()).sum();
    assert!(
        kept_bytes.saturating_mul(20) < raw_bytes,
        "运行中快照压缩必须带来数量级收敛：压缩前 {raw_bytes} 字节，压缩后 {kept_bytes} 字节"
    );
}

#[test]
fn unfinished_tool_keeps_only_its_latest_running_snapshot() {
    let records = vec![
        wire_record(10, tool_result("tool-part:9", "running", "chunk-1")),
        wire_record(11, tool_result("tool-part:9", "running", "chunk-2")),
        wire_record(12, tool_result("tool-part:9", "running", "chunk-3")),
    ];
    assert_eq!(
        kept_sequences(&records),
        vec![12],
        "进行中的工具没有终态回执时保留最后一条快照，界面仍能看到当前状态"
    );
}

#[test]
fn unrelated_or_unparseable_frames_are_never_dropped() {
    let records = vec![
        wire_record(
            20,
            serde_json::json!({
                "interactionId": "interaction-history-compaction",
                "kind": {"type": "assistantMessage", "payload": {"content": "toolResult 出现在正文里"}}
            }),
        ),
        wire_record(21, serde_json::json!({"kind": "understood"})),
        wire_record(22, tool_result("tool-part:running-only", "running", "a")),
        SessionEventRecord {
            session_id: DaemonSessionId::new("session-history-compaction").expect("会话 ID"),
            sequence: 23,
            generation: "gen-1".to_owned(),
            event_type: "wire_event".to_owned(),
            payload_json: "not-json".to_owned(),
            emitted_at_ms: 23,
        },
        wire_record(24, tool_result("tool-part:other", "completed", "done")),
    ];
    assert_eq!(
        kept_sequences(&records),
        vec![20, 21, 22, 23, 24],
        "非工具帧、无法解析的帧与「正文里提到 toolResult」的帧都不参与压缩；"
    );
}

#[test]
fn byte_budget_accounts_for_json_escaping_and_reserve() {
    let cost = estimated_history_event_bytes("wire_event".len(), 8 * 1024);
    assert!(
        cost > 8 * 1024 + 8 * 1024 / 4,
        "转义后体积必须高于原始载荷：{cost}"
    );
    assert!(!would_exceed_page_budget(0, 1024), "小帧不触发封页");
    assert!(
        would_exceed_page_budget(super::history_compaction::MAX_HISTORY_PAGE_BYTES, 1024),
        "越过预算必须封页"
    );
}

#[test]
fn payload_with_interaction_takes_the_literal_fast_path_and_still_patches_legacy() {
    let declared = r#"{"interactionId":"i-1","kind":{"type":"toolResult"}}"#;
    assert_eq!(
        payload_with_interaction(declared.to_owned(), "i-1"),
        declared,
        "已声明同名 interactionId 的载荷必须原样返回"
    );
    let legacy = r#"{"kind":{"type":"toolResult"}}"#;
    let patched = payload_with_interaction(legacy.to_owned(), "i-1");
    assert!(
        patched.contains("\"interactionId\":\"i-1\""),
        "缺失 interactionId 的老帧仍需补齐：{patched}"
    );
}
