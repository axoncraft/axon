//! Provider turn 工具结果的完整输出归档。

use axon_agent_runtime::{
    AgentRunToolOutputPolicy, CONTENT_ARCHIVE_RESULT_STREAM, ContentArchiveRuntime,
    agent_run_tool_result_archive_text, agent_run_tool_result_receipt_from_facts,
    tool_output_source_trace_from_dispatch_name,
};

use super::{RunRequest, RunToolReceipt};

const TOOL_METADATA_ARCHIVE_REF_KEY: &str = "archiveRef";
const TOOL_RECEIPT_BLOCKED_STATUS: &str = "blocked";
const TOOL_RECEIPT_BLOCKED_ERROR_TYPE: &str = "blocked";
const TOOL_OUTPUT_ARCHIVE_FAILURE_SUMMARY: &str = "工具完整输出归档失败，已阻断回执";
const TOOL_OUTPUT_ARCHIVE_FAILED_METADATA_KEY: &str = "archiveFailed";
const TOOL_OUTPUT_ARCHIVE_MISSING_REF_ERROR: &str = "归档未生成 OutputRef";
const TOOL_OUTPUT_METADATA_OBJECT_ERROR: &str = "工具回执 metadata 必须是对象";
/// 超过该字符数的非超限工具摘要顺手写入归档，保留原文供模型当轮阅读并供后续折叠引用。
const TOOL_RESULT_SHADOW_ARCHIVE_MIN_CHARS: usize = 512;
const READ_FILE_TOOL_NAME: &str = "builtin.read_file";

pub(super) fn archive_oversized_tool_receipts(
    request: &RunRequest,
    receipts: &mut [RunToolReceipt],
) {
    let output_policy = AgentRunToolOutputPolicy::inline_budget();
    for receipt in receipts {
        if receipt.output_ref.is_some() {
            continue;
        }
        let runtime_receipt = agent_run_tool_result_receipt_from_facts(receipt);
        let archive_text = agent_run_tool_result_archive_text(&runtime_receipt);
        if archive_text.len() > output_policy.max_output_bytes() {
            if let Err(error) =
                archive_oversized_tool_receipt(request, receipt, &archive_text, output_policy)
            {
                block_tool_receipt_for_archive_failure(receipt, &error);
            }
            continue;
        }
        if receipt.tool_name != READ_FILE_TOOL_NAME
            && receipt.summary.chars().count() > TOOL_RESULT_SHADOW_ARCHIVE_MIN_CHARS
            && let Err(error) = shadow_archive_medium_tool_receipt(request, receipt, &archive_text)
        {
            axon_logger::warning(&format!(
                "中等工具输出影子归档跳过（不影响主流程）: call_id={} error={error}",
                receipt.provider_call_id
            ));
        }
    }
}

fn shadow_archive_medium_tool_receipt(
    request: &RunRequest,
    receipt: &mut RunToolReceipt,
    archive_text: &str,
) -> Result<(), String> {
    if receipt
        .metadata
        .as_ref()
        .is_some_and(|metadata| !metadata.is_object())
    {
        return Err(TOOL_OUTPUT_METADATA_OBJECT_ERROR.to_owned());
    }
    let archive_root = crate::runtime_paths::runtime_axon_data_path_static(&request.config_path)
        .map_err(ToOwned::to_owned)?;
    let source_trace = tool_output_source_trace_from_dispatch_name(&receipt.tool_name);
    let archived = ContentArchiveRuntime::default()
        .archive_text_shadow(
            &archive_root,
            CONTENT_ARCHIVE_RESULT_STREAM,
            archive_text,
            &source_trace,
        )
        .map_err(|error| error.to_string())?;
    let output_ref = archived
        .output_ref
        .ok_or_else(|| TOOL_OUTPUT_ARCHIVE_MISSING_REF_ERROR.to_owned())?;
    attach_archived_tool_output(receipt, output_ref, &archive_root)
}

fn archive_oversized_tool_receipt(
    request: &RunRequest,
    receipt: &mut RunToolReceipt,
    archive_text: &str,
    output_policy: AgentRunToolOutputPolicy,
) -> Result<(), String> {
    let archive_root = crate::runtime_paths::runtime_axon_data_path_static(&request.config_path)
        .map_err(ToOwned::to_owned)?;
    let preview = bounded_bytes_preview(&receipt.summary, output_policy.max_output_bytes());
    let source_trace = tool_output_source_trace_from_dispatch_name(&receipt.tool_name);
    let archived = ContentArchiveRuntime::default()
        .archive_text_with_preview(
            &archive_root,
            CONTENT_ARCHIVE_RESULT_STREAM,
            archive_text,
            &source_trace,
            &preview,
            true,
        )
        .map_err(|error| error.to_string())?;
    let output_ref = archived
        .output_ref
        .ok_or_else(|| TOOL_OUTPUT_ARCHIVE_MISSING_REF_ERROR.to_owned())?;
    receipt.summary.clone_from(&output_ref.preview);
    attach_archived_tool_output(receipt, output_ref, &archive_root)
}

fn bounded_bytes_preview(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.trim().to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut preview = value[..end].trim().to_owned();
    preview.push_str("...");
    preview
}

fn attach_archived_tool_output(
    receipt: &mut RunToolReceipt,
    output_ref: axon_domain::OutputRef,
    archive_root: &std::path::Path,
) -> Result<(), String> {
    let output_ref_value = serde_json::to_value(&output_ref).map_err(|error| error.to_string())?;
    let metadata = receipt
        .metadata
        .get_or_insert_with(|| serde_json::json!({}));
    let metadata = metadata
        .as_object_mut()
        .ok_or_else(|| TOOL_OUTPUT_METADATA_OBJECT_ERROR.to_owned())?;
    metadata.insert(TOOL_METADATA_ARCHIVE_REF_KEY.to_owned(), output_ref_value);
    if let Some(archive_ref) = output_ref.archive_ref.as_ref() {
        metadata.insert(
            "archivePath".to_owned(),
            serde_json::json!(
                archive_root
                    .join(&archive_ref.relative_path)
                    .display()
                    .to_string()
            ),
        );
    }
    receipt.output_ref = Some(output_ref);
    Ok(())
}

fn block_tool_receipt_for_archive_failure(receipt: &mut RunToolReceipt, error: &str) {
    let mut metadata = serde_json::Map::new();
    metadata.insert(
        TOOL_OUTPUT_ARCHIVE_FAILED_METADATA_KEY.to_owned(),
        serde_json::Value::Bool(true),
    );
    receipt.status = TOOL_RECEIPT_BLOCKED_STATUS.to_owned();
    receipt.summary = format!("{TOOL_OUTPUT_ARCHIVE_FAILURE_SUMMARY}：{error}");
    receipt.metadata = Some(serde_json::Value::Object(metadata));
    receipt.error_type = Some(TOOL_RECEIPT_BLOCKED_ERROR_TYPE.to_owned());
    receipt.remote_trigger_allowed = false;
    receipt.output_ref = None;
}
