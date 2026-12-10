use super::agent_run_tool_result_wire_test_fixtures::{receipt, tool_call};
use crate::{AgentModelMessage, AgentRunToolOutputPolicy, agent_run_tool_result_messages};
use axon_domain::{OutputArchiveReference, OutputRef, OutputRefId};

fn default_output_policy() -> AgentRunToolOutputPolicy {
    AgentRunToolOutputPolicy::default()
}

#[test]
fn tool_result_message_keeps_output_source_ref() {
    let output_ref = OutputRef {
        id: OutputRefId(7),
        byte_len: 12,
        sha256: "hash".to_owned(),
        source_trace: "tool://builtin/shell_command".to_owned(),
        preview: "preview".to_owned(),
        archive_ref: Some(OutputArchiveReference {
            relative_path: "archive/hash.log".to_owned(),
        }),
    };
    let mut tool_receipt = receipt("call-1");
    tool_receipt.output_ref = Some(output_ref.clone());
    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[tool_receipt],
        None,
        default_output_policy(),
    )
    .expect("工具回执应可投影");
    assert_eq!(
        messages[1].source_ref.as_deref(),
        Some(output_ref.source_trace.as_str())
    );
}

#[test]
fn tool_result_messages_reject_invalid_pairing() {
    let orphan = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[receipt("call-2")],
        None,
        default_output_policy(),
    )
    .expect_err("orphan receipt 必须被拒绝");
    let empty = agent_run_tool_result_messages(
        &[tool_call("")],
        &[receipt("")],
        None,
        default_output_policy(),
    )
    .expect_err("空 call_id 必须被拒绝");

    assert!(orphan.contains("不匹配"));
    assert!(empty.contains("call_id 为空"));
}

#[test]
fn tool_result_messages_use_structured_call_and_result_metadata() {
    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[receipt("call-1")],
        None,
        default_output_policy(),
    )
    .expect("tool result message 应可生成");
    let call = messages[0]
        .provider_metadata
        .as_ref()
        .and_then(|metadata| metadata.tool_calls.as_ref())
        .and_then(|calls| calls.first())
        .expect("assistant 应携带结构化 tool call");
    let result = tool_result(&messages[1]);
    let output: serde_json::Value =
        serde_json::from_str(&result.output).expect("tool output 必须是合法 JSON");

    assert_eq!(call.id, "call-1");
    assert_eq!(call.name, "builtin.search");
    assert_eq!(result.call_id, "call-1");
    assert!(result.success);
    assert_eq!(output["status"], "completed");
    assert_eq!(output["summary"], "ok");
    assert_eq!(output["error_type"], "none");
}

#[test]
fn oversized_tool_result_keeps_completion_envelope_and_valid_json() {
    const TOOL_OUTPUT_BUDGET_BYTES: usize = 4_000;
    let mut source = receipt("call-1");
    source.summary = "glob entries=300".to_owned();
    source.metadata = Some(serde_json::json!({
        "entries": (0..300)
            .map(|index| serde_json::json!({"name": format!("entry-{index:03}")}))
            .collect::<Vec<_>>(),
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[source],
        None,
        AgentRunToolOutputPolicy::with_max_output_bytes(TOOL_OUTPUT_BUDGET_BYTES),
    )
    .expect("超大工具结果应生成有界消息");
    let result = tool_result(&messages[1]);
    let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();

    assert!(result.success);
    assert_eq!(output["status"], "completed");
    assert_eq!(output["summary"], "glob entries=300");
    assert_eq!(output["metadata"]["truncated"], true);
}

#[test]
fn oversized_tool_summary_preserves_head_and_tail_within_output_budget() {
    const TOOL_OUTPUT_BUDGET_BYTES: usize = 4_000;
    const SUMMARY_HEAD: &str = "read_file path=notes.md lines=1-500\n1:开头内容";
    const SUMMARY_TAIL: &str = "500:结尾内容";
    let mut source = receipt("call-1");
    source.tool_name = "builtin.read_file".to_owned();
    source.summary = format!("{SUMMARY_HEAD}{}{SUMMARY_TAIL}", "中间内容".repeat(1_000));
    source.metadata = Some(serde_json::json!({
        "kind": "read_file",
        "path": "notes.md",
        "page": {"totalLines": 500},
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[source],
        None,
        AgentRunToolOutputPolicy::with_max_output_bytes(TOOL_OUTPUT_BUDGET_BYTES),
    )
    .expect("超长文件正文应生成有界消息");
    let result = tool_result(&messages[1]);
    let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    let summary = output["summary"].as_str().expect("应保留正文摘要");

    assert!(result.output.len() <= TOOL_OUTPUT_BUDGET_BYTES);
    assert!(summary.starts_with(SUMMARY_HEAD));
    assert!(summary.ends_with(SUMMARY_TAIL));
    assert!(summary.contains("tool output truncated"));
    assert_eq!(output["metadata"]["truncated"], true);
}

#[test]
fn local_images_follow_their_paired_tool_result() {
    let mut source = receipt("call-1");
    source.metadata = Some(serde_json::json!({
        "localImages": [{"path": "C:\\workspace\\screen.png", "mimeType": "image/png"}]
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[source],
        None,
        default_output_policy(),
    )
    .expect("图片工具回执应可生成下一轮消息");

    assert_eq!(messages.len(), 3);
    assert_eq!(tool_result(&messages[1]).call_id, "call-1");
    assert!(messages[2].cache_excluded);
    assert_eq!(
        messages[2].local_images[0].path,
        "C:\\workspace\\screen.png"
    );
}

#[test]
fn failure_feedback_stays_inside_the_same_tool_result() {
    let call = tool_call("call-1");
    let mut failed = receipt("call-1");
    failed.status = "failed".to_owned();
    failed.summary = "builtin.search arguments 缺少 query".to_owned();
    failed.error_type = Some("execution_failed".to_owned());

    let messages =
        agent_run_tool_result_messages(&[call], &[failed], None, default_output_policy()).unwrap();
    let result = tool_result(&messages[1]);
    let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();

    assert_eq!(messages.len(), 2);
    assert!(!result.success);
    assert!(output["feedback"].get("corrected_tool").is_none());
    assert_eq!(output["feedback"]["missing_fields"][0], "query");
    assert!(output["feedback"]["retry_hint"].is_string());
}

#[test]
fn internal_model_messages_are_injected_once_and_hidden_from_tool_output() {
    let mailbox = AgentModelMessage::cache_excluded("user", "child completed");
    let mut source = receipt("call-1");
    source.metadata = Some(serde_json::json!({
        "modelMessages": [mailbox],
        "visible": "ok"
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[source],
        None,
        default_output_policy(),
    )
    .unwrap();
    let result = tool_result(&messages[1]);
    let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();

    assert_eq!(messages.len(), 3);
    assert!(output["metadata"].get("modelMessages").is_none());
    assert_eq!(output["metadata"]["visible"], "ok");
    assert_eq!(messages[2].content, "child completed");
    assert!(messages[2].cache_excluded);
}

/// 并行批次内，靠前 receipt 携带的附注不得插在同批 `tool` 结果之间。
///
/// 反例来源：`take_mailbox_model_messages` 会把 mailbox 消息挂到**第一个**子代理工具回执上；
/// 逐 receipt 内联发射会让第二条 `tool` 与 `assistant(tool_calls)` 被注记隔开，
/// OpenAI 兼容网关实测整条拒绝（`400 / 400001 invalid_request_error`）。
#[test]
fn sibling_tool_results_stay_adjacent_when_an_earlier_receipt_carries_annotations() {
    let mailbox = AgentModelMessage::cache_excluded("user", "child completed");
    let mut first = receipt("call-1");
    first.metadata = Some(serde_json::json!({
        "modelMessages": [mailbox],
        "localImages": [{"path": "C:\\workspace\\screen.png", "mimeType": "image/png"}]
    }));
    let second = receipt("call-2");

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1"), tool_call("call-2")],
        &[first, second],
        None,
        default_output_policy(),
    )
    .expect("并行批次应可生成下一轮消息");

    assert_eq!(messages.len(), 5);
    assert_eq!(tool_result(&messages[1]).call_id, "call-1");
    assert_eq!(tool_result(&messages[2]).call_id, "call-2");
    // 附注只能排在整批 tool 结果之后，且保持 receipt 内既有顺序（注记 → 图片提示）。
    assert_eq!(messages[3].content, "child completed");
    assert!(messages[3].cache_excluded);
    assert_eq!(
        messages[4].local_images[0].path,
        "C:\\workspace\\screen.png"
    );
}

#[test]
fn archive_backed_tool_image_keeps_its_durable_reference() {
    let mut source = receipt("call-1");
    source.metadata = Some(serde_json::json!({
        "localImages": [{
            "path": "C:\\workspace\\shot.png",
            "mimeType": "image/png",
            "byteLen": 68,
            "sha256": "b".repeat(64),
            "archiveRef": "blobs/bbbb.blob",
            "sourceRef": "tool://builtin.read_image/shot.png"
        }]
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[source],
        None,
        default_output_policy(),
    )
    .expect("归档图片应可生成下一轮消息");

    let image = &messages[2].local_images[0];
    assert_eq!(image.mime_type, "image/png");
    assert_eq!(image.path, "C:\\workspace\\shot.png");
    assert_eq!(image.byte_len, Some(68));
    assert_eq!(image.sha256.as_deref(), Some("b".repeat(64).as_str()));
    assert_eq!(image.archive_ref.as_deref(), Some("blobs/bbbb.blob"));
    assert_eq!(
        image.source_ref.as_deref(),
        Some("tool://builtin.read_image/shot.png")
    );
}

#[test]
fn archive_only_tool_image_without_local_path_is_still_delivered() {
    let mut source = receipt("call-1");
    source.metadata = Some(serde_json::json!({
        "localImages": [{
            "mimeType": "image/jpeg",
            "archiveRef": "blobs/cccc.blob"
        }]
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[source],
        None,
        default_output_policy(),
    )
    .expect("仅带归档引用的图片应可投影");

    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2].local_images[0].mime_type, "image/jpeg");
    assert_eq!(
        messages[2].local_images[0].archive_ref.as_deref(),
        Some("blobs/cccc.blob")
    );
}

#[test]
fn tool_image_without_path_or_archive_is_dropped() {
    let mut source = receipt("call-1");
    source.metadata = Some(serde_json::json!({
        "localImages": [{ "mimeType": "image/png" }]
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[source],
        None,
        default_output_policy(),
    )
    .expect("无字节来源的图片不得中断批次");

    assert_eq!(messages.len(), 2);
}

#[test]
fn low_budget_tool_result_keeps_output_ref_in_minimal_fallback() {
    const TOOL_OUTPUT_BUDGET_BYTES: usize = 1_024;
    let mut source = receipt("call-1");
    source.summary = "x".repeat(2_000);
    source.output_ref = Some(OutputRef {
        id: OutputRefId(7),
        byte_len: 2_000,
        sha256: "a".repeat(64),
        source_trace: "tool://builtin/shell_command".to_owned(),
        preview: "x".repeat(16_384),
        archive_ref: Some(OutputArchiveReference {
            relative_path: "archive/full.log".to_owned(),
        }),
    });
    source.metadata = Some(serde_json::json!({
        "archivePath": "C:\\axon\\data\\archive\\full.log"
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[source],
        None,
        AgentRunToolOutputPolicy::with_max_output_bytes(TOOL_OUTPUT_BUDGET_BYTES),
    )
    .expect("低预算仍应生成合法回执");
    let result = tool_result(&messages[1]);
    let output: serde_json::Value =
        serde_json::from_str(&result.output).expect("fallback 应为合法 JSON");

    assert!(result.output.len() <= TOOL_OUTPUT_BUDGET_BYTES);
    assert_eq!(output["output_ref"]["id"], 7);
    assert_eq!(
        output["output_ref"]["sourceTrace"],
        "tool://builtin/shell_command"
    );
    assert_eq!(output["output_ref"]["preview"], "");
    assert_eq!(
        output["output_ref"]["archiveRef"]["relativePath"],
        "archive/full.log"
    );
    assert_eq!(
        output["output_ref"]["readPath"],
        "C:\\axon\\data\\archive\\full.log"
    );
    assert!(output["archive_read_hint"].as_str().is_some());
}

#[test]
fn oversized_shell_receipt_keeps_session_id_at_top_level() {
    let mut source = receipt("call-1");
    source.tool_name = "builtin.shell_command".to_owned();
    source.summary = "cargo check --workspace ".repeat(2_000);
    source.metadata = Some(serde_json::json!({
        "kind": "exec",
        "sessionId": "session-real-123",
        "output": {"stdout": {"preview": "large"}}
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[source],
        None,
        AgentRunToolOutputPolicy::with_max_output_bytes(1_024),
    )
    .expect("超长 shell 回执应生成有界消息");
    let result = tool_result(&messages[1]);
    let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();

    assert_eq!(output["session_id"], "session-real-123");
    assert_eq!(output["metadata"]["truncated"], true);
}

#[test]
fn provider_visible_exec_and_job_metadata_deduplicate_summary_and_previews() {
    let mut exec_source = receipt("call-1");
    exec_source.tool_name = "builtin.shell_command".to_owned();
    exec_source.summary = "shell command=cargo check exit_code=0 stdout=ok stderr=".to_owned();
    exec_source.metadata = Some(serde_json::json!({
        "kind": "exec",
        "toolName": "shell_command",
        "status": "completed",
        "summary": exec_source.summary.clone(),
        "outputPreview": "ok",
        "remoteTriggerAllowed": false,
        "sessionId": "exec-session-1",
        "exitCode": 0,
        "output": {
            "stdout": { "preview": "ok", "truncated": false, "originalChars": 2, "retainedChars": 2, "sha256": "abc" },
            "stderr": { "preview": "", "truncated": false, "originalChars": 0, "retainedChars": 0, "sha256": "def" }
        }
    }));

    let mut job_source = receipt("call-2");
    job_source.tool_name = "builtin.job_output".to_owned();
    job_source.summary = "job output job_id=7 status=completed exit_code=0 stdout=done".to_owned();
    job_source.metadata = Some(serde_json::json!({
        "kind": "job",
        "toolName": "job_output",
        "status": "completed",
        "summary": job_source.summary.clone(),
        "outputPreview": "done",
        "jobId": "7",
        "jobStatus": "completed",
        "exitCode": 0,
        "artifactPath": "jobs/7.log",
        "output": {
            "stdout": { "preview": "done", "truncated": true, "originalChars": 100, "retainedChars": 4, "sha256": "111" },
            "stderr": { "preview": "", "truncated": false, "originalChars": 0, "retainedChars": 0, "sha256": "222" },
            "fullOutputAvailable": true
        }
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1"), tool_call("call-2")],
        &[exec_source, job_source],
        None,
        default_output_policy(),
    )
    .expect("exec/job 回执应可投影");

    let exec_out: serde_json::Value =
        serde_json::from_str(&tool_result(&messages[1]).output).unwrap();
    assert_eq!(exec_out["session_id"], "exec-session-1");
    assert_eq!(exec_out["metadata"]["exitCode"], 0);
    assert!(exec_out["metadata"].get("summary").is_none());
    assert!(exec_out["metadata"].get("outputPreview").is_none());
    assert!(exec_out["metadata"].get("toolName").is_none());
    assert!(exec_out["metadata"].get("status").is_none());
    assert!(exec_out["metadata"].get("remoteTriggerAllowed").is_none());
    assert!(exec_out["metadata"].get("sessionId").is_none());
    assert!(
        exec_out["metadata"]["output"]["stdout"]
            .get("preview")
            .is_none()
    );
    assert!(
        exec_out["metadata"]["output"]["stdout"]
            .get("sha256")
            .is_none()
    );
    assert_eq!(exec_out["metadata"]["output"]["stdout"]["truncated"], false);
    assert!(
        exec_out["metadata"]["output"]["stderr"]
            .get("preview")
            .is_none()
    );
    assert!(
        exec_out["metadata"]["output"]["stderr"]
            .get("sha256")
            .is_none()
    );

    let job_out: serde_json::Value =
        serde_json::from_str(&tool_result(&messages[2]).output).unwrap();
    assert_eq!(job_out["metadata"]["jobId"], "7");
    assert_eq!(job_out["metadata"]["artifactPath"], "jobs/7.log");
    assert_eq!(job_out["metadata"]["output"]["stdout"]["truncated"], true);
    assert!(job_out["metadata"].get("summary").is_none());
    assert!(job_out["metadata"].get("outputPreview").is_none());
    assert!(job_out["metadata"].get("toolName").is_none());
    assert!(job_out["metadata"].get("status").is_none());
    assert!(
        job_out["metadata"]["output"]["stdout"]
            .get("preview")
            .is_none()
    );
    assert!(
        job_out["metadata"]["output"]["stdout"]
            .get("sha256")
            .is_none()
    );
}

#[test]
fn provider_visible_read_file_metadata_strips_internal_telemetry_and_keeps_locator() {
    let mut source = receipt("call-1");
    source.tool_name = "builtin.read_file".to_owned();
    source.summary = "read_file path=src/lib.rs hashline=[src/lib.rs#H1] lines=1-2".to_owned();
    source.metadata = Some(serde_json::json!({
        "kind": "read_file",
        "path": "src/lib.rs",
        "contentKind": "text",
        "truncated": false,
        "page": { "lineStart": 1, "lineEnd": 2, "totalLines": 10 },
        "hashline": { "path": "src/lib.rs", "tag": "H1", "header": "[src/lib.rs#H1]" },
        "seenLines": [1, 2],
        "lspBackground": { "status": "scheduled", "files": ["src/lib.rs"] },
        "contentSha256": "deadbeef",
        "originalChars": 120,
        "filteredChars": 100,
        "filter": { "level": "none", "symbolsExtracted": 3 }
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[source],
        None,
        default_output_policy(),
    )
    .unwrap();
    let out: serde_json::Value = serde_json::from_str(&tool_result(&messages[1]).output).unwrap();
    let meta = &out["metadata"];
    assert_eq!(meta["path"], "src/lib.rs");
    assert_eq!(meta["page"]["lineStart"], 1);
    assert_eq!(meta["hashline"]["header"], "[src/lib.rs#H1]");
    assert!(meta.get("seenLines").is_none());
    assert!(meta.get("lspBackground").is_none());
    assert!(meta.get("contentSha256").is_none());
    assert!(meta.get("originalChars").is_none());
    assert!(meta.get("filteredChars").is_none());
    assert!(meta.get("filter").is_none());
}

#[test]
fn provider_visible_search_and_glob_strip_duplicate_entries_but_keep_untyped_fixtures() {
    let mut search_source = receipt("call-1");
    search_source.tool_name = "builtin.search".to_owned();
    search_source.summary = "search query=foo\nsrc/lib.rs:1 foo".to_owned();
    search_source.metadata = Some(serde_json::json!({
        "kind": "search",
        "query": "foo",
        "root": ".",
        "incomplete": false,
        "page": { "fileOffset": 0, "nextFileOffset": null },
        "files": [{ "path": "src/lib.rs", "lines": [{ "lineNumber": 1, "text": "foo" }] }]
    }));

    let mut glob_source = receipt("call-2");
    glob_source.tool_name = "builtin.glob".to_owned();
    glob_source.summary = "glob entries=1\nsrc/lib.rs".to_owned();
    glob_source.metadata = Some(serde_json::json!({
        "kind": "glob",
        "root": ".",
        "truncated": false,
        "incomplete": false,
        "page": { "offset": 0, "nextOffset": null },
        "entries": [{ "path": "src/lib.rs", "isDir": false }]
    }));

    let mut untyped_source = receipt("call-3");
    untyped_source.summary = "custom".to_owned();
    untyped_source.metadata = Some(serde_json::json!({
        "entries": [{ "name": "kept" }]
    }));

    let messages = agent_run_tool_result_messages(
        &[
            tool_call("call-1"),
            tool_call("call-2"),
            tool_call("call-3"),
        ],
        &[search_source, glob_source, untyped_source],
        None,
        default_output_policy(),
    )
    .unwrap();

    let search_out: serde_json::Value =
        serde_json::from_str(&tool_result(&messages[1]).output).unwrap();
    assert_eq!(search_out["metadata"]["page"]["fileOffset"], 0);
    assert!(search_out["metadata"].get("files").is_none());

    let glob_out: serde_json::Value =
        serde_json::from_str(&tool_result(&messages[2]).output).unwrap();
    assert_eq!(glob_out["metadata"]["incomplete"], false);
    assert!(glob_out["metadata"].get("entries").is_none());

    let untyped_out: serde_json::Value =
        serde_json::from_str(&tool_result(&messages[3]).output).unwrap();
    assert_eq!(untyped_out["metadata"]["entries"][0]["name"], "kept");
}

#[test]
fn provider_visible_mcp_metadata_deduplicates_matching_single_text_block() {
    let mut single_text = receipt("call-1");
    single_text.tool_name = "mcp.docs.search".to_owned();
    single_text.summary = "matched docs".to_owned();
    single_text.metadata = Some(serde_json::json!({
        "kind": "mcp",
        "server": "docs",
        "outputPreview": "matched docs",
        "contentBlocks": [{ "kind": "text", "text": "matched docs" }]
    }));

    let mut multi_block = receipt("call-2");
    multi_block.tool_name = "mcp.docs.read".to_owned();
    multi_block.summary = "doc text\n附加结果：资源 1 个".to_owned();
    multi_block.metadata = Some(serde_json::json!({
        "kind": "mcp",
        "server": "docs",
        "outputPreview": multi_block.summary.clone(),
        "contentBlocks": [
            { "kind": "text", "text": "doc text" },
            { "kind": "resource", "uri": "docs://item" }
        ]
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1"), tool_call("call-2")],
        &[single_text, multi_block],
        None,
        default_output_policy(),
    )
    .unwrap();

    let out1: serde_json::Value = serde_json::from_str(&tool_result(&messages[1]).output).unwrap();
    assert!(out1["metadata"].get("outputPreview").is_none());
    assert!(out1["metadata"].get("contentBlocks").is_none());

    let out2: serde_json::Value = serde_json::from_str(&tool_result(&messages[2]).output).unwrap();
    assert!(out2["metadata"].get("outputPreview").is_none());
    assert_eq!(
        out2["metadata"]["contentBlocks"].as_array().unwrap().len(),
        2
    );
}

#[test]
fn provider_visible_edit_metadata_keeps_diff_hashline_and_clusters() {
    let mut source = receipt("call-1");
    source.tool_name = "builtin.edit".to_owned();
    source.summary = "edit files=1 operations_applied=1 warnings=0 summary=ok".to_owned();
    source.metadata = Some(serde_json::json!({
        "kind": "edit",
        "summary": "ok",
        "diagnosticsSummary": [{ "path": "src/lib.rs", "code": "E0425" }],
        "diagnosticsClusters": [{ "path": "src/lib.rs", "code": "E0425", "count": 1 }],
        "postApplyDiagnosticsErrors": [{ "path": "src/lib.rs", "code": "E0425" }],
        "lsp": {
            "status": "scheduled",
            "files": ["src/lib.rs"],
            "documents": [{ "workspacePath": "src/lib.rs", "diagnostics": [] }]
        },
        "files": [{
            "path": "src/lib.rs",
            "operation": "update",
            "diff": "@@\n-old\n+new",
            "hashline": { "path": "src/lib.rs", "tag": "H2", "header": "[src/lib.rs#H2]" },
            "blockResolutions": [{ "start": 1, "end": 2 }],
            "seenLines": [1, 2]
        }]
    }));

    let messages = agent_run_tool_result_messages(
        &[tool_call("call-1")],
        &[source],
        None,
        default_output_policy(),
    )
    .unwrap();
    let out: serde_json::Value = serde_json::from_str(&tool_result(&messages[1]).output).unwrap();
    let meta = &out["metadata"];
    assert!(meta.get("summary").is_none());
    assert!(meta.get("diagnosticsSummary").is_none());
    assert!(meta["lsp"].get("documents").is_none());
    assert_eq!(meta["lsp"]["status"], "scheduled");
    assert!(meta.get("diagnosticsClusters").is_none());
    assert_eq!(meta["postApplyDiagnosticsErrors"][0]["code"], "E0425");
    assert_eq!(meta["files"][0]["diff"], "@@\n-old\n+new");
    assert_eq!(meta["files"][0]["hashline"]["header"], "[src/lib.rs#H2]");
    assert!(meta["files"][0].get("blockResolutions").is_none());
    assert!(meta["files"][0].get("seenLines").is_none());
}

fn tool_result(message: &AgentModelMessage) -> &crate::AgentModelToolResultMetadata {
    message
        .provider_metadata
        .as_ref()
        .and_then(|metadata| metadata.tool_result.as_ref())
        .expect("应生成结构化 tool result")
}

#[test]
fn batch_budget_caps_total_inline_bytes_across_receipts() {
    const RECEIPT_COUNT: usize = 12;
    const PAYLOAD_CHARS: usize = 30_000;

    let calls: Vec<_> = (0..RECEIPT_COUNT)
        .map(|index| tool_call(&format!("call-{index}")))
        .collect();
    let receipts: Vec<_> = (0..RECEIPT_COUNT)
        .map(|index| {
            let mut source = receipt(&format!("call-{index}"));
            // 批预算只压「已有可回读完整输出」的回执，这里显式给出 output_ref。
            source.output_ref = Some(OutputRef {
                id: OutputRefId(index as u64 + 1),
                byte_len: PAYLOAD_CHARS,
                sha256: "hash".to_owned(),
                source_trace: "tool://builtin.read_file".to_owned(),
                preview: "preview".to_owned(),
                archive_ref: None,
            });
            source.metadata = Some(serde_json::json!({
                "blob": "x".repeat(PAYLOAD_CHARS),
            }));
            source
        })
        .collect();

    let messages =
        agent_run_tool_result_messages(&calls, &receipts, None, default_output_policy()).unwrap();
    let total_inline: usize = messages
        .iter()
        .skip(1)
        .filter_map(|message| {
            message
                .provider_metadata
                .as_ref()
                .and_then(|metadata| metadata.tool_result.as_ref())
                .map(|result| result.output.len())
        })
        .sum();

    // 每条各自接近单条上限时，整批必须被累计预算挡住；保底额度保证每条仍可读。
    let upper_bound =
        crate::TOOL_RESULT_BATCH_MAX_INLINE_BYTES + RECEIPT_COUNT * crate::TOOL_RESULT_MIN_INLINE_BYTES;
    assert!(
        total_inline <= upper_bound,
        "单批内联总字节 {total_inline} 必须不超过 {upper_bound}"
    );
    // 额度耗尽后仍要留下可读内容，不能整条清空。
    assert!(
        total_inline > crate::TOOL_RESULT_MIN_INLINE_BYTES,
        "累计预算不应把回执整批压空"
    );
}
