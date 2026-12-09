//! 工具结果内联预算回归测试。
//!
//! 覆盖三条硬契约：约 2 MB 的工具结果入账后 inline 体积不超过 DSH 阈值；裁剪后
//! 仍能经既有归档通道逐字节读回原文；同一输入重复裁剪得到逐字节一致的结果。

use std::path::PathBuf;

use axon_domain::{
    OutputRef, ToolCallInput, ToolConcurrencyPolicy, ToolDefinition, ToolId, ToolOutput,
    ToolOutputPolicy, ToolPermissionPolicy, ToolSchema, ToolSchemaField, ToolSchemaFieldKind,
};

use crate::{
    AgentModelMessage, AgentModelToolCallMetadata, ContentArchiveRuntime, ToolRegistry,
    agent_model_tool_history::normalize_provider_history,
};

use super::*;

/// 约 2 MB 的 ASCII 多行工具输出：字符阈值远超 DSH 的 8192。
fn two_megabyte_output() -> String {
    let mut text = String::with_capacity(2 * 1024 * 1024 + 128);
    let mut index = 0_usize;
    while text.len() < 2 * 1024 * 1024 {
        text.push_str(&format!(
            "line {index:05}: compile output chunk for inline budget regression.\n"
        ));
        index += 1;
    }
    text
}

fn test_root(tag: &str) -> PathBuf {
    axon_test_support::test_temp_root()
        .join(format!("axon-inline-budget-{tag}-{}", std::process::id()))
}

fn search_tool() -> ToolDefinition {
    ToolDefinition {
        id: ToolId(1),
        namespace: "builtin".to_owned(),
        name: "search".to_owned(),
        description: "验证工具结果内联预算的测试工具。".to_owned(),
        schema: ToolSchema::object(
            1,
            ["intent"],
            vec![ToolSchemaField::new(
                "intent",
                ToolSchemaFieldKind::NonBlankString,
                "测试意图。",
            )],
        ),
        enabled: true,
        concurrency_policy: ToolConcurrencyPolicy::Exclusive,
        output_policy: ToolOutputPolicy::BoundedSummary,
        permission_policy: ToolPermissionPolicy::ReadOnly,
    }
}

/// 构造历史里尚未裁剪的超大工具结果消息（旧会话或外部写入的形态）。
fn history_messages(text: &str, output_ref: &OutputRef) -> Vec<AgentModelMessage> {
    let payload = serde_json::json!({
        "tool": "builtin.search",
        "status": "completed",
        "error_type": "none",
        "remote_trigger_allowed": false,
        "filesystem_write_performed": false,
        "summary": text,
        "metadata": { "truncated": false },
        "session_id": "session-1",
        "output_ref": output_ref,
        "archive_read_hint": "输出已截断；如需查看完整输出，请读取归档。",
    })
    .to_string();
    let call = AgentModelMessage::text("assistant", "").with_tool_calls(vec![
        AgentModelToolCallMetadata {
            id: "call-1".to_owned(),
            name: "builtin.search".to_owned(),
            input: ToolCallInput::json(serde_json::json!({ "intent": "校验工具结果预算" })),
        },
    ]);
    vec![
        AgentModelMessage::text("user", "请继续"),
        call,
        AgentModelMessage::tool_result("call-1", payload, true),
    ]
}

fn tool_output(messages: &[AgentModelMessage]) -> &str {
    messages
        .iter()
        .find_map(|message| {
            message
                .provider_metadata
                .as_ref()
                .and_then(|metadata| metadata.tool_result.as_ref())
                .map(|result| result.output.as_str())
        })
        .expect("历史里必须存在工具结果消息")
}

/// 断言正文按 DSH 口径保留头、固定标记与尾。
fn assert_dsh_clipped(clipped: &str, original: &str) {
    assert!(
        clipped.starts_with(&take_chars(original, TOOL_RESULT_INLINE_HEAD_CHARS)),
        "头部必须逐字保留前 {TOOL_RESULT_INLINE_HEAD_CHARS} 个字符"
    );
    assert!(
        clipped.contains(TOOL_RESULT_INLINE_PRUNE_MARKER),
        "中段必须替换为固定标记"
    );
    assert!(
        clipped.contains(&take_chars_suffix(original, TOOL_RESULT_INLINE_TAIL_CHARS)),
        "尾部必须逐字保留末尾 {TOOL_RESULT_INLINE_TAIL_CHARS} 个字符"
    );
}

#[test]
fn ingest_clips_two_megabyte_output_and_keeps_archive_readable() {
    assert!(
        TOOL_RESULT_INLINE_HEAD_CHARS
            + TOOL_RESULT_INLINE_PRUNE_MARKER.len()
            + TOOL_RESULT_INLINE_TAIL_CHARS
            <= TOOL_RESULT_MAX_INLINE_CHARS,
        "DSH 裁剪参数必须满足 headChars + marker + tailChars <= thresholdChars"
    );

    let root = test_root("ingest");
    let text = two_megabyte_output();
    let mut registry = ToolRegistry::new();
    registry
        .register(search_tool())
        .expect("测试工具注册应成功");

    let result = registry
        .materialize_output_with_archive_root(
            "builtin",
            "search",
            &ToolOutput { text: text.clone() },
            None,
            Some(&root),
        )
        .expect("超预算工具结果必须能归档");

    assert!(result.metadata.truncated, "超阈值结果必须标记截断");
    assert!(
        result.summary.chars().count() <= TOOL_RESULT_MAX_INLINE_CHARS,
        "入账后的 inline 体积必须不超过阈值，实际 {} 字符",
        result.summary.chars().count()
    );
    assert!(
        result.inline_output.is_none(),
        "已归档结果不得再把全文塞回 inline_output"
    );
    assert_dsh_clipped(&result.summary, &text);
    assert!(
        result.summary.contains("归档定位") && result.summary.contains("axon sessions output"),
        "裁剪结果必须给出归档定位与读取提示：{}",
        result.summary
    );

    let output_ref = result.output_ref.expect("裁剪结果必须带归档引用");
    assert_eq!(
        output_ref.preview, result.summary,
        "归档预览与 inline 正文必须同一口径"
    );
    let read_back = ContentArchiveRuntime::default()
        .read_output(&root, &output_ref)
        .expect("归档原文必须可通过既有通道读回");
    assert_eq!(
        read_back,
        text.as_bytes(),
        "归档回读必须与原文字节一致，SHA 校验不通过会直接报错"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn ingest_without_archive_root_still_bounds_inline_without_fake_locator() {
    let text = two_megabyte_output();
    let mut registry = ToolRegistry::new();
    registry
        .register(search_tool())
        .expect("测试工具注册应成功");

    let result = registry
        .materialize_output("builtin", "search", &ToolOutput { text }, None)
        .expect("没有归档根时仍必须给出有界结果");

    assert!(result.metadata.truncated);
    assert!(result.output_ref.is_none(), "没有归档根时不得伪造归档引用");
    assert!(
        result.summary.chars().count() <= TOOL_RESULT_MAX_INLINE_CHARS,
        "没有归档根时 inline 上界同样成立"
    );
    assert!(result.summary.contains(TOOL_RESULT_INLINE_PRUNE_MARKER));
    assert!(
        !result.summary.contains("axon sessions output"),
        "没有归档时不得提示可读回全文：{}",
        result.summary
    );

    let small = registry
        .materialize_output(
            "builtin",
            "search",
            &ToolOutput {
                text: "search entries=3".to_owned(),
            },
            None,
        )
        .expect("预算内结果必须原样返回");
    assert!(!small.metadata.truncated);
    assert_eq!(small.summary, "search entries=3");
    assert_eq!(small.inline_output.as_deref(), Some("search entries=3"));
}

#[test]
fn history_projection_clips_two_megabyte_result_and_keeps_archive_reference() {
    let root = test_root("history");
    let text = two_megabyte_output();
    let output_ref = ContentArchiveRuntime::default()
        .archive_text(&root, "result", &text, "tool://builtin/search")
        .expect("原文归档应成功")
        .output_ref
        .expect("超限原文必须产生归档引用");

    let messages = history_messages(&text, &output_ref);
    let original_output = tool_output(&messages).to_owned();
    let normalized = normalize_provider_history(&messages, true);
    let output = tool_output(normalized.messages.as_ref());
    assert_eq!(
        tool_output(&messages),
        original_output,
        "裁剪只能作用于进入上下文的副本，历史里的归档原文不得改动"
    );

    assert!(
        output.chars().count() <= TOOL_RESULT_MAX_INLINE_CHARS,
        "历史投影后的 inline 体积必须不超过阈值，实际 {} 字符",
        output.chars().count()
    );
    let payload: serde_json::Value =
        serde_json::from_str(output).expect("裁剪后的工具结果仍必须是合法 JSON");
    let summary = payload["summary"]
        .as_str()
        .expect("裁剪后必须保留 summary 字段");
    assert_dsh_clipped(summary, &text);
    assert_eq!(
        payload["inline_clip"]["summary_pruned"].as_bool(),
        Some(true),
        "必须标记 summary 已被裁剪"
    );
    assert!(
        payload["inline_clip"]["omitted_chars"]
            .as_u64()
            .is_some_and(|omitted| omitted > 0),
        "裁剪必须落 inline_clip shadow 记录：{output}"
    );
    assert!(
        payload["inline_clip"]["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("axon sessions output")),
        "shadow 记录必须给出读取全文的提示"
    );
    assert!(
        normalized
            .reasons
            .iter()
            .any(|reason| reason == "provider_history:tool_result_inline_clipped"),
        "裁剪动作必须落可审计的原因码：{:?}",
        normalized.reasons
    );

    let kept: OutputRef =
        serde_json::from_value(payload["output_ref"].clone()).expect("裁剪后必须保留归档引用");
    let read_back = ContentArchiveRuntime::default()
        .read_output(&root, &kept)
        .expect("裁剪后仍必须能经既有归档通道读回原文");
    assert_eq!(read_back, text.as_bytes(), "回读内容必须与原文字节一致");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn history_clip_is_replayable_and_idempotent() {
    let root = test_root("replay");
    let text = two_megabyte_output();
    let output_ref = ContentArchiveRuntime::default()
        .archive_text(&root, "result", &text, "tool://builtin/search")
        .expect("原文归档应成功")
        .output_ref
        .expect("超限原文必须产生归档引用");
    let messages = history_messages(&text, &output_ref);

    let first = normalize_provider_history(&messages, true);
    let replay = normalize_provider_history(&messages, true);
    assert_eq!(
        first.messages.as_ref(),
        replay.messages.as_ref(),
        "同一输入的两次裁剪必须逐字节一致"
    );
    assert_eq!(first.reasons, replay.reasons, "重放原因码必须一致");

    let again = normalize_provider_history(first.messages.as_ref(), true);
    assert_eq!(
        again.messages.as_ref(),
        first.messages.as_ref(),
        "已裁剪历史再次归一化必须是不动点"
    );
    assert!(
        again.reasons.is_empty(),
        "不动点不应再产生新的裁剪事件：{:?}",
        again.reasons
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn medium_tool_output_over_512_chars_is_shadow_archived_without_truncating_inline_summary() {
    let root = test_root("shadow-archive-medium");
    let text = "line-item-data;".repeat(70);
    assert!(text.chars().count() > 512);
    let mut registry = ToolRegistry::new();
    registry
        .register(search_tool())
        .expect("测试工具注册应成功");

    let result = registry
        .materialize_output_with_archive_root(
            "builtin",
            "search",
            &ToolOutput { text: text.clone() },
            None,
            Some(&root),
        )
        .expect("中等长度结果应正常物化");

    assert!(!result.metadata.truncated);
    assert_eq!(result.summary, text);
    assert_eq!(result.inline_output.as_deref(), Some(text.as_str()));
    let output_ref = result.output_ref.expect("超过 512 字符应生成 OutputRef");
    let read_back = ContentArchiveRuntime::default()
        .read_output(&root, &output_ref)
        .expect("影子归档应可完整读回");
    assert_eq!(read_back, text.as_bytes());
    let _ = std::fs::remove_dir_all(root);
}
