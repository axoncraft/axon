use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::tool_result_compactor::{
    TOOL_RESULT_FOLD_MIN_SAVINGS_CHARS, collect_recent_tool_locators,
    effective_fold_min_savings_chars, fold_stale_tool_results_batch,
    fold_stale_tool_results_snapshot, fold_tool_results_by_call_ids, fold_tool_results_in_prefix,
};
use crate::{AgentModelHistorySnapshot, AgentModelMessage};

fn tool_msg(call_id: &str, output: String, success: bool) -> AgentModelMessage {
    AgentModelMessage::tool_result(call_id, output, success)
}

fn large_read_output(path: &str, line_start: usize, line_end: usize, pad_len: usize) -> String {
    json!({
        "tool": "builtin.read_file",
        "status": "completed",
        "error_type": "none",
        "summary": "x".repeat(pad_len),
        "metadata": {
            "path": path,
            "page": {
                "lineStart": line_start,
                "lineEnd": line_end
            }
        },
        "output_ref": null
    })
    .to_string()
}

fn large_shell_output(pad_len: usize, success: bool, archive_path: Option<&str>) -> String {
    json!({
        "tool": "builtin.shell_command",
        "status": if success { "completed" } else { "failed" },
        "error_type": if success { "none" } else { "command_failed" },
        "summary": format!("ERR_HEAD: {} {}", "failure_detail ".repeat(10), "z".repeat(pad_len)),
        "metadata": {
            "exitCode": if success { 0 } else { 1 },
            "artifactPath": archive_path,
        },
        "session_id": "sess-1",
        "output_ref": {
            "readPath": archive_path.unwrap_or("archive/out.txt")
        }
    })
    .to_string()
}

fn large_edit_output(path: &str, pad_len: usize) -> String {
    json!({
        "tool": "builtin.edit",
        "status": "completed",
        "error_type": "none",
        "summary": "e".repeat(pad_len),
        "metadata": {
            "paths": [path]
        }
    })
    .to_string()
}

fn tool_output(message: &AgentModelMessage) -> &str {
    &message
        .provider_metadata
        .as_ref()
        .unwrap()
        .tool_result
        .as_ref()
        .unwrap()
        .output
}

#[test]
fn skips_folding_when_savings_below_threshold() {
    let small = large_read_output("src/a.rs", 1, 50, 900);
    let mut messages = vec![
        tool_msg("c1", small.clone(), true),
        tool_msg("c2", small.clone(), true),
        tool_msg("c3", small, true),
        tool_msg("c4", "short".to_owned(), true),
        tool_msg("c5", "short".to_owned(), true),
        tool_msg("c6", "short".to_owned(), true),
        tool_msg("c7", "short".to_owned(), true),
        tool_msg("c8", "short".to_owned(), true),
        tool_msg("c9", "short".to_owned(), true),
    ];
    let before = messages.clone();

    let report = fold_stale_tool_results_batch(&mut messages, TOOL_RESULT_FOLD_MIN_SAVINGS_CHARS);

    assert_eq!(report.folded_count, 0);
    assert_eq!(report.saved_chars, 0);
    assert_eq!(messages, before);
}

#[test]
fn folds_old_results_keeps_recent_six_and_preserves_locators() {
    let mut messages = vec![
        tool_msg("c1", large_read_output("src/old.rs", 10, 90, 6_000), true),
        tool_msg(
            "c2",
            large_shell_output(6_000, false, Some("data/out/err.log")),
            false,
        ),
        tool_msg(
            "c3",
            large_shell_output(6_000, true, Some("data/out/ok.log")),
            true,
        ),
    ];
    for idx in 4..=9 {
        messages.push(tool_msg(
            &format!("c{idx}"),
            large_read_output(&format!("src/recent_{idx}.rs"), 1, 20, 1_200),
            true,
        ));
    }

    let report = fold_stale_tool_results_batch(&mut messages, TOOL_RESULT_FOLD_MIN_SAVINGS_CHARS);

    assert_eq!(report.folded_count, 3);
    assert!(report.saved_chars >= TOOL_RESULT_FOLD_MIN_SAVINGS_CHARS);

    let folded_read: Value = serde_json::from_str(tool_output(&messages[0])).unwrap();
    assert_eq!(folded_read["folded"], true);
    assert_eq!(folded_read["tool"], "builtin.read_file");
    assert_eq!(folded_read["path"], "src/old.rs");
    assert_eq!(folded_read["lineStart"], 10);
    assert_eq!(folded_read["lineEnd"], 90);
    assert!(folded_read.get("error_preview").is_none());

    let folded_err: Value = serde_json::from_str(tool_output(&messages[1])).unwrap();
    assert_eq!(folded_err["folded"], true);
    assert_eq!(folded_err["exitCode"], 1);
    assert_eq!(folded_err["artifactPath"], "data/out/err.log");
    assert_eq!(folded_err["output_ref"]["readPath"], "data/out/err.log");
    let preview = folded_err["error_preview"].as_str().unwrap();
    assert!(preview.starts_with("ERR_HEAD:"));
    assert!(preview.chars().count() <= 259);

    for message in messages.iter().take(9).skip(3) {
        assert!(
            !tool_output(message).contains("\"folded\":true"),
            "最近 6 条工具回执不得被折叠"
        );
    }

    // 幂等性：再次执行不重复折叠。
    let second = fold_stale_tool_results_batch(&mut messages, 1);
    assert_eq!(second.folded_count, 0);
}

#[test]
fn superseded_read_file_inside_recent_window_is_folded_except_last_two() {
    let mut messages = vec![
        // 位于倒数第 5 位，但后面第 7 位 edit 了同一文件 -> 应提前折叠
        tool_msg("c1", large_read_output("src/target.rs", 1, 80, 9_000), true),
        tool_msg("c2", large_read_output("src/other.rs", 1, 80, 9_000), true),
        tool_msg("c3", large_edit_output("src/target.rs", 800), true),
        // 位于倒数第 2 位，即便后续又被 read_file 覆盖也受最近 2 条保护
        tool_msg("c4", large_read_output("src/target.rs", 1, 80, 9_000), true),
        tool_msg("c5", large_read_output("src/target.rs", 1, 80, 9_000), true),
    ];

    let report = fold_stale_tool_results_batch(&mut messages, 1_000);

    assert_eq!(report.folded_count, 1);
    assert!(tool_output(&messages[0]).contains("\"folded\":true"));
    assert!(!tool_output(&messages[1]).contains("\"folded\":true"));
    assert!(!tool_output(&messages[3]).contains("\"folded\":true"));
    assert!(!tool_output(&messages[4]).contains("\"folded\":true"));
}

#[test]
fn fold_tool_results_in_prefix_folds_entire_epoch_slice() {
    let mut messages = vec![
        AgentModelMessage::text("user", "问题"),
        tool_msg("c1", large_read_output("src/a.rs", 1, 30, 1_000), true),
        tool_msg("c2", "plain text ".repeat(100), false),
        AgentModelMessage::text("assistant", "结论"),
    ];

    let report = fold_tool_results_in_prefix(&mut messages);

    assert_eq!(report.folded_count, 2);
    assert!(tool_output(&messages[1]).contains("\"folded\":true"));
    let plain_folded: Value = serde_json::from_str(tool_output(&messages[2])).unwrap();
    assert_eq!(plain_folded["folded"], true);
    assert_eq!(plain_folded["status"], "error");
    assert!(plain_folded["error_preview"].as_str().is_some());
    assert_eq!(messages[0].content, "问题");
    assert_eq!(messages[3].content, "结论");
}

#[test]
fn snapshot_fold_preserves_arc_sharing_when_below_threshold() {
    let mut snapshot = AgentModelHistorySnapshot::from(vec![
        tool_msg("c1", large_read_output("src/a.rs", 1, 50, 900), true),
        tool_msg("c2", "short".to_owned(), true),
        tool_msg("c3", "short".to_owned(), true),
        tool_msg("c4", "short".to_owned(), true),
        tool_msg("c5", "short".to_owned(), true),
        tool_msg("c6", "short".to_owned(), true),
        tool_msg("c7", "short".to_owned(), true),
    ]);
    let shared_clone = snapshot.clone();

    let report =
        fold_stale_tool_results_snapshot(&mut snapshot, TOOL_RESULT_FOLD_MIN_SAVINGS_CHARS);

    assert_eq!(report.folded_count, 0);
    assert!(snapshot.shares_storage_with(&shared_clone));
}

#[test]
fn batch_read_file_fold_keeps_file_locators_and_detects_superseded_edit() {
    let batch_read = json!({
        "tool": "builtin.read_file",
        "status": "completed",
        "error_type": "none",
        "summary": "x".repeat(9_000),
        "metadata": {
            "kind": "read_file_batch",
            "files": [
                {
                    "path": "src/a.rs",
                    "page": {"lineStart": 1, "lineEnd": 40}
                },
                {
                    "path": "src/missing.rs",
                    "error": "not found"
                }
            ]
        }
    })
    .to_string();
    let mut messages = vec![
        tool_msg("c1", batch_read, true),
        tool_msg("c2", large_edit_output("src/a.rs", 200), true),
        tool_msg("c3", "short".to_owned(), true),
        tool_msg("c4", "short".to_owned(), true),
    ];

    let report = fold_stale_tool_results_batch(&mut messages, 1_000);

    assert_eq!(report.folded_count, 1);
    let folded: Value = serde_json::from_str(tool_output(&messages[0])).unwrap();
    assert_eq!(folded["folded"], true);
    assert_eq!(folded["files"][0]["path"], "src/a.rs");
    assert_eq!(folded["files"][0]["lineStart"], 1);
    assert_eq!(folded["files"][0]["lineEnd"], 40);
    assert_eq!(folded["files"][1]["path"], "src/missing.rs");
    assert_eq!(folded["files"][1]["error"], "not found");
    assert!(
        folded["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("files 中的 path"))
    );
}

#[test]
fn shadow_archive_path_is_surfaced_on_fold_and_scaled_threshold_clamps() {
    assert_eq!(effective_fold_min_savings_chars(20_000), 16_000);
    assert_eq!(effective_fold_min_savings_chars(104_000), 52_000);
    assert_eq!(effective_fold_min_savings_chars(800_000), 64_000);

    let raw_search = json!({
        "tool": "builtin.search",
        "status": "completed",
        "error_type": "none",
        "summary": "hit\n".repeat(400),
        "metadata": {"kind": "search"},
        "output_ref": null
    })
    .to_string();
    let mut messages = vec![
        tool_msg("c1", raw_search, true)
            .with_shadow_archive_path(Some("data/archive/s1.json".to_owned())),
    ];

    let report = fold_tool_results_in_prefix(&mut messages);

    assert_eq!(report.folded_count, 1);
    let folded: Value = serde_json::from_str(tool_output(&messages[0])).unwrap();
    assert_eq!(folded["archivePath"], "data/archive/s1.json");
    assert!(
        folded["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("归档路径"))
    );
}

#[test]
fn batch_read_file_not_folded_when_only_one_of_multiple_ok_files_is_edited() {
    let batch_read = json!({
        "tool": "builtin.read_file",
        "status": "completed",
        "error_type": "none",
        "summary": "x".repeat(9_000),
        "metadata": {
            "kind": "read_file_batch",
            "files": [
                { "path": "src/a.rs", "page": {"lineStart": 1, "lineEnd": 40} },
                { "path": "src/b.rs", "page": {"lineStart": 1, "lineEnd": 40} }
            ]
        }
    })
    .to_string();
    let mut messages = vec![
        tool_msg("c1", batch_read, true),
        tool_msg("c2", large_edit_output("src/a.rs", 200), true),
        tool_msg("c3", "short".to_owned(), true),
        tool_msg("c4", "short".to_owned(), true),
    ];

    let report = fold_stale_tool_results_batch(&mut messages, 1_000);

    assert_eq!(report.folded_count, 0);
    assert!(!tool_output(&messages[0]).contains("\"folded\":true"));
}

#[test]
fn batch_read_file_folded_when_all_ok_files_superseded() {
    let batch_read = json!({
        "tool": "builtin.read_file",
        "status": "completed",
        "error_type": "none",
        "summary": "x".repeat(9_000),
        "metadata": {
            "kind": "read_file_batch",
            "files": [
                { "path": "src/a.rs", "page": {"lineStart": 1, "lineEnd": 40} },
                { "path": "src/b.rs", "page": {"lineStart": 1, "lineEnd": 40} }
            ]
        }
    })
    .to_string();
    let mut messages = vec![
        tool_msg("c1", batch_read, true),
        tool_msg("c2", large_edit_output("src/a.rs", 200), true),
        tool_msg("c3", large_edit_output("src/b.rs", 200), true),
        tool_msg("c4", "short".to_owned(), true),
        tool_msg("c5", "short".to_owned(), true),
    ];

    let report = fold_stale_tool_results_batch(&mut messages, 1_000);

    assert_eq!(report.folded_count, 1);
    assert_eq!(report.folded_call_ids, vec!["c1".to_owned()]);
    assert!(tool_output(&messages[0]).contains("\"folded\":true"));
}

#[test]
fn collect_recent_tool_locators_extracts_folded_batch_read_file() {
    let batch_read = json!({
        "tool": "builtin.read_file",
        "status": "completed",
        "error_type": "none",
        "summary": "x".repeat(9_000),
        "metadata": {
            "kind": "read_file_batch",
            "files": [
                { "path": "src/a.rs", "page": {"lineStart": 1, "lineEnd": 40} },
                { "path": "src/b.rs", "page": {"lineStart": 10, "lineEnd": 60} }
            ]
        }
    })
    .to_string();
    let mut messages = vec![tool_msg("c1", batch_read, true)];
    let fold_report = fold_tool_results_in_prefix(&mut messages);
    assert_eq!(fold_report.folded_count, 1);

    let locators = collect_recent_tool_locators(&messages, 4);

    assert_eq!(locators.len(), 1);
    assert!(locators[0].contains("src/a.rs:1-40"));
    assert!(locators[0].contains("src/b.rs:10-60"));
}

#[test]
fn fold_tool_results_by_call_ids_matches_batch_fold_bytes() {
    let original = vec![
        tool_msg("c1", large_read_output("src/a.rs", 1, 80, 9_000), true),
        tool_msg("c2", large_read_output("src/b.rs", 1, 80, 9_000), true),
        tool_msg("c3", "short".to_owned(), true),
        tool_msg("c4", "short".to_owned(), true),
        tool_msg("c5", "short".to_owned(), true),
        tool_msg("c6", "short".to_owned(), true),
        tool_msg("c7", "short".to_owned(), true),
        tool_msg("c8", "short".to_owned(), true),
    ];

    let mut batch_folded = original.clone();
    let batch_report = fold_stale_tool_results_batch(&mut batch_folded, 1_000);
    assert_eq!(batch_report.folded_call_ids, vec!["c1", "c2"]);

    let call_ids: BTreeSet<String> = batch_report.folded_call_ids.into_iter().collect();
    let mut replayed = original;
    let replay_report = fold_tool_results_by_call_ids(&mut replayed, &call_ids);

    assert_eq!(replay_report.folded_count, 2);
    assert_eq!(replayed, batch_folded);
}
