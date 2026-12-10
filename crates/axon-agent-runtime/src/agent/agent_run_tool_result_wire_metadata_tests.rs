use super::agent_run_tool_result_wire_test_fixtures::{
    default_output_policy, receipt, tool_call, tool_result,
};
use crate::agent_run_tool_result_messages;
use axon_domain::{OutputRef, OutputRefId};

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
    let upper_bound = crate::TOOL_RESULT_BATCH_MAX_INLINE_BYTES
        + RECEIPT_COUNT * crate::TOOL_RESULT_MIN_INLINE_BYTES;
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
