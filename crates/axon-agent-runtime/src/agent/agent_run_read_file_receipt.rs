//! read_file 工具回执投影。

use std::borrow::Cow;

use crate::{
    AGENT_RUN_TOOL_ERROR_TYPE_EXECUTION_FAILED, AgentRunToolReceiptProjection, ProviderToolCall,
    ReadFileToolExecutionReceipt, agent_run_completed_tool_receipt,
};

/// 批量 `builtin.read_file` 共享内联返回预算上限（字节）。
pub const READ_FILE_BATCH_SHARED_SUMMARY_BYTES: usize = 40_000;

/// 批量 `builtin.read_file` 中单个文件条目的执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadFileBatchItemOutcome {
    /// 读取成功。
    Ok(ReadFileToolExecutionReceipt),
    /// 读取失败。
    Err {
        /// 失败条目的目标文件路径。
        path: String,
        /// 本条目的错误说明。
        error: String,
    },
}

/// Project a batch `read_file` execution into the provider-visible tool receipt contract.
#[must_use]
pub fn agent_run_read_file_batch_tool_receipt(
    tool_call: &ProviderToolCall,
    items: &[ReadFileBatchItemOutcome],
) -> AgentRunToolReceiptProjection {
    let mut ok_count = 0usize;
    let mut failed_count = 0usize;
    let mut ok_entries: Vec<(usize, String)> = Vec::new();
    let mut err_bytes = 0usize;
    for (idx, item) in items.iter().enumerate() {
        match item {
            ReadFileBatchItemOutcome::Ok(receipt) => {
                ok_count += 1;
                ok_entries.push((idx, agent_run_read_file_tool_receipt_summary(receipt)));
            }
            ReadFileBatchItemOutcome::Err { path, error } => {
                failed_count += 1;
                err_bytes += format!("read_file path={path} error={error}").len();
            }
        }
    }

    let header = format!(
        "read_file batch files={} ok={} failed={}",
        items.len(),
        ok_count,
        failed_count
    );
    let sep_bytes = items.len().saturating_sub(1) * "\n---\n".len();
    let fixed_bytes = header.len() + usize::from(!items.is_empty()) + sep_bytes + err_bytes;
    let ok_raw_bytes: usize = ok_entries.iter().map(|(_, s)| s.len()).sum();

    let mut per_item_trimmed: Vec<Option<Cow<'_, ReadFileToolExecutionReceipt>>> =
        vec![None; items.len()];
    if !ok_entries.is_empty() && fixed_bytes + ok_raw_bytes > READ_FILE_BATCH_SHARED_SUMMARY_BYTES {
        let available = READ_FILE_BATCH_SHARED_SUMMARY_BYTES.saturating_sub(fixed_bytes);
        let raw_lens: Vec<usize> = ok_entries.iter().map(|(_, s)| s.len()).collect();
        let budgets = allocate_batch_ok_budgets(&raw_lens, available);
        for ((item_idx, raw_summary), budget) in ok_entries.into_iter().zip(budgets) {
            if let ReadFileBatchItemOutcome::Ok(receipt) = &items[item_idx] {
                per_item_trimmed[item_idx] =
                    Some(trim_batch_receipt_to_budget(receipt, &raw_summary, budget));
            }
        }
    }

    let mut sections = Vec::with_capacity(items.len());
    let mut files = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        match item {
            ReadFileBatchItemOutcome::Ok(orig) => {
                let receipt = per_item_trimmed[idx].as_deref().unwrap_or(orig);
                sections.push(agent_run_read_file_tool_receipt_summary(receipt));
                files.push(serde_json::json!({
                    "path": receipt.path,
                    "contentKind": receipt.content_kind.as_str(),
                    "truncated": receipt.truncated,
                    "page": {
                        "lineStart": receipt.line_start,
                        "lineEnd": receipt.line_end,
                        "totalLines": receipt.total_lines,
                        "nextOffset": receipt.next_offset,
                    },
                    "hashline": read_file_hashline_metadata(receipt),
                }));
            }
            ReadFileBatchItemOutcome::Err { path, error } => {
                sections.push(format!("read_file path={path} error={error}"));
                files.push(serde_json::json!({
                    "path": path,
                    "error": error,
                }));
            }
        }
    }

    let summary = if sections.is_empty() {
        header
    } else {
        format!("{header}\n{}", sections.join("\n---\n"))
    };
    let metadata = serde_json::json!({
        "kind": "read_file_batch",
        "fileCount": items.len(),
        "okCount": ok_count,
        "failedCount": failed_count,
        "files": files,
    });
    if ok_count == 0 {
        return AgentRunToolReceiptProjection {
            provider_call_id: tool_call.id.clone(),
            tool_name: tool_call.name.clone(),
            status: "failed".to_owned(),
            summary,
            metadata: Some(metadata),
            output_ref: None,
            error_type: Some(AGENT_RUN_TOOL_ERROR_TYPE_EXECUTION_FAILED.to_owned()),
            remote_trigger_allowed: false,
            filesystem_write_performed: false,
        };
    }
    agent_run_completed_tool_receipt(tool_call, summary, Some(metadata), false)
}

/// Project a read_file execution receipt into the provider-visible tool receipt contract.
#[must_use]
pub fn agent_run_read_file_tool_receipt(
    tool_call: &ProviderToolCall,
    receipt: &ReadFileToolExecutionReceipt,
) -> AgentRunToolReceiptProjection {
    let hashline = read_file_hashline_metadata(receipt);
    let metadata = serde_json::json!({
        "kind": "read_file",
        "path": receipt.path,
        "contentKind": receipt.content_kind.as_str(),
        "truncated": receipt.truncated,
        "page": {
            "lineStart": receipt.line_start,
            "lineEnd": receipt.line_end,
            "totalLines": receipt.total_lines,
            "nextOffset": receipt.next_offset,
            "returnedBytes": receipt.returned_bytes,
            "truncationReason": receipt.truncation_reason,
        },
        "originalChars": receipt.original_chars,
        "filteredChars": receipt.filtered_chars,
        "contentSha256": receipt.content_sha256,
        "hashline": hashline,
        "seenLines": receipt.seen_lines,
        "filter": {
            "level": receipt.filter_level_applied.map(axon_output_filter::lsp_symbol_filter::LspFilterLevel::as_str),
            "symbolsExtracted": receipt.symbols_extracted,
            "lspUsed": receipt.lsp_used,
            "tokenSavings": {
                "originalTokens": receipt.token_savings.original_tokens,
                "filteredTokens": receipt.token_savings.filtered_tokens,
                "savingsPct": receipt.token_savings.savings_pct,
            }
        },
    });
    agent_run_completed_tool_receipt(
        tool_call,
        agent_run_read_file_tool_receipt_summary(receipt),
        Some(metadata),
        receipt.filesystem_write_performed,
    )
}

/// Project a read_file execution receipt into a bounded provider-visible summary.
#[must_use]
pub fn agent_run_read_file_tool_receipt_summary(receipt: &ReadFileToolExecutionReceipt) -> String {
    let header = format!(
        "read_file path={} content_kind={} hashline={} lines={}-{} total_lines={} next_offset={} bytes={} truncated={} filter_level={}",
        receipt.path,
        receipt.content_kind.as_str(),
        read_file_hashline_header(receipt),
        receipt.line_start,
        receipt.line_end,
        receipt.total_lines,
        receipt
            .next_offset
            .map_or_else(|| "end".to_owned(), |value| value.to_string()),
        receipt.returned_bytes,
        receipt.truncated,
        receipt
            .filter_level_applied
            .map(axon_output_filter::lsp_symbol_filter::LspFilterLevel::as_str)
            .unwrap_or("none")
    );
    if receipt.preview.is_empty() {
        header
    } else {
        format!("{header}\n{}", receipt.preview)
    }
}

fn read_file_hashline_metadata(receipt: &ReadFileToolExecutionReceipt) -> serde_json::Value {
    receipt
        .snapshot_tag
        .as_ref()
        .map_or(serde_json::Value::Null, |tag| {
            serde_json::json!({
                "path": receipt.path,
                "tag": tag,
                "header": format!("[{}#{}]", receipt.path, tag),
            })
        })
}

fn read_file_hashline_header(receipt: &ReadFileToolExecutionReceipt) -> String {
    receipt.snapshot_tag.as_ref().map_or_else(
        || "unavailable".to_owned(),
        |tag| format!("[{}#{}]", receipt.path, tag),
    )
}

fn allocate_batch_ok_budgets(raw_lens: &[usize], available_bytes: usize) -> Vec<usize> {
    let mut budgets = vec![0usize; raw_lens.len()];
    let mut active: Vec<usize> = (0..raw_lens.len()).collect();
    let mut remaining = available_bytes;
    while !active.is_empty() {
        let fair = remaining / active.len();
        let small: Vec<usize> = active
            .iter()
            .copied()
            .filter(|&idx| raw_lens[idx] <= fair)
            .collect();
        if small.is_empty() {
            let extra = remaining % active.len();
            for (pos, &idx) in active.iter().enumerate() {
                budgets[idx] = fair + usize::from(pos < extra);
            }
            break;
        }
        for &idx in &small {
            budgets[idx] = raw_lens[idx];
            remaining = remaining.saturating_sub(raw_lens[idx]);
        }
        active.retain(|idx| !small.contains(idx));
    }
    budgets
}

fn trim_batch_receipt_to_budget<'a>(
    receipt: &'a ReadFileToolExecutionReceipt,
    raw_summary: &str,
    budget_bytes: usize,
) -> Cow<'a, ReadFileToolExecutionReceipt> {
    if raw_summary.len() <= budget_bytes || receipt.preview.is_empty() {
        return Cow::Borrowed(receipt);
    }
    let header_len = raw_summary
        .split_once('\n')
        .map_or(raw_summary.len(), |(header, _)| header.len() + 1);
    let lines: Vec<&str> = receipt.preview.lines().collect();
    let mut trimmed = receipt.clone();
    let max_preview_with_hint = budget_bytes.saturating_sub(header_len);
    let mut kept_lines = 0usize;
    let mut used_bytes = 0usize;
    // 预留尾部续读提示行字节数，确保在最坏页码位数下也收敛在预算内。
    let reserved_hint = format!(
        "\n[batch read_file 共享预算截断：请用 read_file(path={:?}, offset={}) 继续读取]",
        receipt.path,
        receipt.line_end.saturating_add(1)
    )
    .len()
        + 8;
    let preview_budget = max_preview_with_hint.saturating_sub(reserved_hint);
    for line in &lines {
        let added = line.len() + usize::from(kept_lines > 0);
        if used_bytes + added > preview_budget {
            break;
        }
        used_bytes += added;
        kept_lines += 1;
    }
    if kept_lines == lines.len() {
        return Cow::Borrowed(receipt);
    }
    let new_line_end = if kept_lines == 0 {
        receipt.line_start.saturating_sub(1)
    } else if kept_lines <= receipt.seen_lines.len() {
        receipt.seen_lines[kept_lines - 1]
    } else {
        receipt.line_start.saturating_add(kept_lines - 1)
    }
    .min(receipt.line_end);
    let next_offset = if kept_lines == 0 {
        receipt.line_start.max(1)
    } else {
        new_line_end.saturating_add(1)
    };
    let hint = format!(
        "[batch read_file 共享预算截断：请用 read_file(path={:?}, offset={}) 继续读取]",
        receipt.path, next_offset
    );
    trimmed.preview = if kept_lines == 0 {
        hint
    } else {
        format!("{}\n{hint}", lines[..kept_lines].join("\n"))
    };
    trimmed.truncated = true;
    trimmed.line_end = new_line_end;
    trimmed.next_offset = Some(next_offset);
    trimmed.returned_bytes = lines[..kept_lines]
        .iter()
        .map(|line| line.len() + 1)
        .sum::<usize>()
        .min(receipt.returned_bytes);
    trimmed.truncation_reason = Some("batch_shared_budget".to_owned());
    trimmed.seen_lines.truncate(kept_lines);
    Cow::Owned(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FsToolExecutionStatus, ReadFileContentKind};
    use axon_output_filter::lsp_symbol_filter::{LspFilterLevel, TokenSavings};

    fn dummy_receipt(
        path: &str,
        lines_count: usize,
        bytes_per_line: usize,
    ) -> ReadFileToolExecutionReceipt {
        let preview = (1..=lines_count)
            .map(|n| format!("{n}:{}", "x".repeat(bytes_per_line)))
            .collect::<Vec<_>>()
            .join("\n");
        let returned_bytes = preview.len();
        ReadFileToolExecutionReceipt {
            status: FsToolExecutionStatus::Completed,
            path: path.to_owned(),
            content_kind: ReadFileContentKind::Text,
            preview,
            truncated: false,
            line_start: 1,
            line_end: lines_count,
            total_lines: lines_count,
            next_offset: None,
            returned_bytes,
            truncation_reason: None,
            original_chars: returned_bytes,
            filtered_chars: returned_bytes,
            filter_level_applied: Some(LspFilterLevel::None),
            symbols_extracted: Vec::new(),
            lsp_used: false,
            token_savings: TokenSavings {
                original_tokens: 0,
                filtered_tokens: 0,
                savings_pct: 0,
            },
            content_sha256: "deadbeef".to_owned(),
            snapshot_tag: Some("1A2B3C".to_owned()),
            seen_lines: (1..=lines_count).collect(),
            remote_trigger_allowed: false,
            filesystem_write_performed: false,
            reasons: Vec::new(),
        }
    }

    #[test]
    fn batch_shared_budget_preserves_small_files_and_truncates_large_on_line_boundary() {
        let call = ProviderToolCall::new("call-batch", "builtin.read_file", "{}");
        let small = dummy_receipt("small.rs", 3, 20);
        let large_a = dummy_receipt("large_a.rs", 400, 80);
        let large_b = dummy_receipt("large_b.rs", 400, 80);
        let small_full_preview = small.preview.clone();

        let receipt = agent_run_read_file_batch_tool_receipt(
            &call,
            &[
                ReadFileBatchItemOutcome::Ok(small),
                ReadFileBatchItemOutcome::Ok(large_a),
                ReadFileBatchItemOutcome::Ok(large_b),
            ],
        );

        assert!(
            receipt.summary.len() <= READ_FILE_BATCH_SHARED_SUMMARY_BYTES,
            "汇总字节 {} 超过共享上限 {}",
            receipt.summary.len(),
            READ_FILE_BATCH_SHARED_SUMMARY_BYTES
        );
        assert!(receipt.summary.contains(&small_full_preview));
        let meta = receipt.metadata.expect("batch metadata");
        assert_eq!(meta["files"][0]["truncated"], false);
        assert_eq!(meta["files"][0]["page"]["lineEnd"], 3);
        assert!(meta["files"][0]["page"]["nextOffset"].is_null());

        for idx in [1usize, 2usize] {
            assert_eq!(meta["files"][idx]["truncated"], true);
            let line_end = meta["files"][idx]["page"]["lineEnd"].as_u64().unwrap();
            let next_offset = meta["files"][idx]["page"]["nextOffset"].as_u64().unwrap();
            assert!((1..400).contains(&line_end));
            assert_eq!(next_offset, line_end + 1);
        }
    }
}
