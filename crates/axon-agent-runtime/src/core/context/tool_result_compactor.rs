//! 历史工具回执的缓存安全批量折叠器。
//!
//! 只在半程水位或跨轮分桶边界一次性折叠旧工具回执，不逐轮滑窗修改中间历史，
//! 在把单条数千字符的旧回执压缩成单行定位符的同时，保持 Prefix Cache 高命中率。

use std::collections::{BTreeSet, HashMap};

use serde_json::{Map, Value};

use crate::{AgentModelMessage, AgentModelToolResultMetadata};

#[path = "tool_result_compactor_locators.rs"]
mod locators;
pub(crate) use locators::collect_recent_tool_locators;

/// 轮内批量折叠时，始终完整保留的最近工具回执条数。
pub const TOOL_RESULT_FOLD_KEEP_RECENT: usize = 6;
/// 轮内半程触发一次折叠后的最小冷却步数，避免跨越 50% 水位后高频改写中间历史击穿缓存。
pub const TOOL_RESULT_FOLD_COOLDOWN_STEPS: u32 = 6;
/// 已被后续读/改覆盖的 `builtin.read_file` 回执，至少跳过末尾的最近条数。
const TOOL_RESULT_FOLD_SUPERSEDED_KEEP_RECENT: usize = 2;
/// 低于或等于该字符数的工具回执已经够短，折叠收益极低，直接跳过。
pub const TOOL_RESULT_FOLD_MIN_CHARS: usize = 512;
/// 轮内半程折叠的最小净节省字符数门槛，未达门槛时保持原历史零改动以保护缓存。
pub const TOOL_RESULT_FOLD_MIN_SAVINGS_CHARS: usize = 16_000;
/// 轮内半程折叠净节省字符门槛的上限。
const TOOL_RESULT_FOLD_MAX_SAVINGS_CHARS: usize = 64_000;
/// 失败回执在折叠时保留的错误信息前缀长度（字符）。
const TOOL_RESULT_FOLD_ERROR_HEAD_CHARS: usize = 256;

const READ_FILE_TOOL: &str = "builtin.read_file";
const EDIT_TOOL: &str = "builtin.edit";
const FOLDED_PREFIX_PREFIX: &str = "{\"folded\":true";

/// 一次批量折叠的执行摘要。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ToolResultFoldReport {
    /// 本次实际折叠的工具回执条数。
    pub folded_count: usize,
    /// 本次净减少的字符数。
    pub saved_chars: usize,
    /// 本次实际折叠的工具回执 `call_id` 列表（供跨轮持久化重放）。
    pub folded_call_ids: Vec<String>,
}

/// 按当前窗口触发阈值计算轮内半程折叠的最小净节省字符门槛。
#[must_use]
pub fn effective_fold_min_savings_chars(trigger_tokens: u64) -> usize {
    let scaled = usize::try_from((trigger_tokens / 8).saturating_mul(4)).unwrap_or(usize::MAX);
    scaled.clamp(
        TOOL_RESULT_FOLD_MIN_SAVINGS_CHARS,
        TOOL_RESULT_FOLD_MAX_SAVINGS_CHARS,
    )
}

/// 零拷贝快路径：先只读扫描历史快照，确有可折叠收益时才触发 `make_mut()` 写回。
#[cfg(test)]
pub(crate) fn fold_stale_tool_results_snapshot(
    messages: &mut crate::AgentModelHistorySnapshot,
    min_savings_chars: usize,
) -> ToolResultFoldReport {
    fold_stale_tool_results_snapshot_with_candidate_chars(messages, min_savings_chars).0
}

/// 同上，并额外返回未达门槛时的候选净节省字符数，供轮内守卫做 O(1) 增量短路。
pub(crate) fn fold_stale_tool_results_snapshot_with_candidate_chars(
    messages: &mut crate::AgentModelHistorySnapshot,
    min_savings_chars: usize,
) -> (ToolResultFoldReport, usize) {
    let (replacements, saved_chars, candidate_saved_chars) =
        plan_stale_tool_results_fold(messages.as_slice(), min_savings_chars);
    if replacements.is_empty() {
        return (ToolResultFoldReport::default(), candidate_saved_chars);
    }
    let folded_count = replacements.len();
    let folded_call_ids = apply_fold_replacements(messages.make_mut(), replacements);
    (
        ToolResultFoldReport {
            folded_count,
            saved_chars,
            folded_call_ids,
        },
        0,
    )
}

/// 轮内半程批量折叠旧工具回执：未达到 `min_savings_chars` 时一字节都不改。
pub fn fold_stale_tool_results_batch(
    messages: &mut [AgentModelMessage],
    min_savings_chars: usize,
) -> ToolResultFoldReport {
    let (replacements, saved_chars, _) = plan_stale_tool_results_fold(messages, min_savings_chars);
    if replacements.is_empty() {
        return ToolResultFoldReport::default();
    }
    let folded_count = replacements.len();
    let folded_call_ids = apply_fold_replacements(messages, replacements);
    ToolResultFoldReport {
        folded_count,
        saved_chars,
        folded_call_ids,
    }
}

struct ToolResultScanEntry<'a> {
    msg_index: usize,
    result: &'a AgentModelToolResultMetadata,
    parsed: Option<Map<String, Value>>,
    is_read_file: bool,
    paths: Vec<String>,
}

fn plan_stale_tool_results_fold(
    messages: &[AgentModelMessage],
    min_savings_chars: usize,
) -> (Vec<(usize, String)>, usize, usize) {
    // 第一遍零解析收集所有工具回执指针，先拿到位置边界。
    let mut raw_entries = Vec::new();
    for (msg_index, message) in messages.iter().enumerate() {
        if let Some(result) = message
            .provider_metadata
            .as_ref()
            .and_then(|meta| meta.tool_result.as_ref())
        {
            raw_entries.push((msg_index, result));
        }
    }
    if raw_entries.is_empty() {
        return (Vec::new(), 0, 0);
    }

    let total = raw_entries.len();
    let keep_recent_start = total.saturating_sub(TOOL_RESULT_FOLD_KEEP_RECENT);
    let superseded_guard_start = total.saturating_sub(TOOL_RESULT_FOLD_SUPERSEDED_KEEP_RECENT);

    // 仅对可能参与「覆盖淘汰」的 read_file/edit 回执做 JSON DOM 解析；其余历史不提前建 DOM。
    let mut entries = Vec::with_capacity(total);
    let mut latest_path_pos = HashMap::new();
    for (pos, (msg_index, result)) in raw_entries.into_iter().enumerate() {
        let may_touch_file = (result.output.contains(READ_FILE_TOOL)
            || result.output.contains(EDIT_TOOL))
            && !is_already_folded_raw(&result.output);
        let parsed = if may_touch_file {
            parse_json_object(&result.output)
        } else {
            None
        };
        let tool_name = parsed
            .as_ref()
            .and_then(|obj| obj.get("tool"))
            .and_then(Value::as_str);
        let is_read_file = tool_name == Some(READ_FILE_TOOL);
        let paths = if matches!(tool_name, Some(READ_FILE_TOOL | EDIT_TOOL)) {
            parsed.as_ref().map(extract_tool_paths).unwrap_or_default()
        } else {
            Vec::new()
        };
        for path in &paths {
            latest_path_pos.insert(path.clone(), pos);
        }
        entries.push(ToolResultScanEntry {
            msg_index,
            result,
            parsed,
            is_read_file,
            paths,
        });
    }

    let mut replacements = Vec::new();
    let mut saved_chars = 0_usize;

    for (pos, entry) in entries.iter().enumerate() {
        // 批量 read_file 只有在全部成功读取路径都被后续覆盖时才提前淘汰，避免改 1 个误伤其余文件。
        let is_superseded_read = pos < superseded_guard_start
            && entry.is_read_file
            && !entry.paths.is_empty()
            && entry.paths.iter().all(|path| {
                latest_path_pos
                    .get(path)
                    .is_some_and(|&latest| latest > pos)
            });
        if pos >= keep_recent_start && !is_superseded_read {
            continue;
        }
        // O(1) 快速预筛：UTF-8 字节数必 >= 字符数，低于阈值或已折叠直接跳过。
        if entry.result.output.len() <= TOOL_RESULT_FOLD_MIN_CHARS
            || is_already_folded_raw(&entry.result.output)
        {
            continue;
        }
        if let Some((folded, saved)) = try_fold_scan_entry(entry) {
            saved_chars = saved_chars.saturating_add(saved);
            replacements.push((entry.msg_index, folded));
        }
    }

    if replacements.is_empty() || saved_chars < min_savings_chars {
        return (Vec::new(), 0, saved_chars);
    }
    (replacements, saved_chars, saved_chars)
}

fn apply_fold_replacements(
    messages: &mut [AgentModelMessage],
    replacements: Vec<(usize, String)>,
) -> Vec<String> {
    let mut folded_call_ids = Vec::with_capacity(replacements.len());
    for (msg_index, folded) in replacements {
        if let Some(result) = messages[msg_index]
            .provider_metadata
            .as_mut()
            .and_then(|meta| meta.tool_result.as_mut())
        {
            result.output = folded;
            if !result.call_id.trim().is_empty() {
                folded_call_ids.push(result.call_id.clone());
            }
        }
    }
    folded_call_ids
}

/// 跨轮分桶折叠：将传入旧轮次切片内所有大于最小字符阈值的工具回执折叠为单行定位符。
pub fn fold_tool_results_in_prefix(messages: &mut [AgentModelMessage]) -> ToolResultFoldReport {
    let mut folded_count = 0_usize;
    let mut folded_call_ids = Vec::new();
    let mut saved_chars = 0_usize;
    for message in messages {
        let Some(result) = message
            .provider_metadata
            .as_mut()
            .and_then(|meta| meta.tool_result.as_mut())
        else {
            continue;
        };
        if let Some((folded, saved)) = try_fold_output(
            &result.output,
            result.success,
            result.shadow_archive_path.as_deref(),
        ) {
            result.output = folded;
            folded_count = folded_count.saturating_add(1);
            saved_chars = saved_chars.saturating_add(saved);
            if !result.call_id.trim().is_empty() {
                folded_call_ids.push(result.call_id.clone());
            }
        }
    }
    ToolResultFoldReport {
        folded_count,
        saved_chars,
        folded_call_ids,
    }
}

/// 按已持久化的 `call_id` 集合重放折叠，保证轮内半程折叠后跨轮重建与本轮末尾逐字节一致。
pub fn fold_tool_results_by_call_ids(
    messages: &mut [AgentModelMessage],
    call_ids: &BTreeSet<String>,
) -> ToolResultFoldReport {
    if call_ids.is_empty() {
        return ToolResultFoldReport::default();
    }
    let mut folded_call_ids = Vec::new();
    let mut saved_chars = 0_usize;
    for message in messages {
        let Some(result) = message
            .provider_metadata
            .as_mut()
            .and_then(|meta| meta.tool_result.as_mut())
        else {
            continue;
        };
        if !call_ids.contains(&result.call_id) {
            continue;
        }
        if let Some((folded, saved)) = try_fold_output(
            &result.output,
            result.success,
            result.shadow_archive_path.as_deref(),
        ) {
            result.output = folded;
            saved_chars = saved_chars.saturating_add(saved);
            folded_call_ids.push(result.call_id.clone());
        }
    }
    ToolResultFoldReport {
        folded_count: folded_call_ids.len(),
        saved_chars,
        folded_call_ids,
    }
}

fn is_already_folded_raw(output: &str) -> bool {
    output.trim_start().starts_with(FOLDED_PREFIX_PREFIX)
}

fn parse_json_object(output: &str) -> Option<Map<String, Value>> {
    if !output.trim_start().starts_with('{') {
        return None;
    }
    match serde_json::from_str::<Value>(output) {
        Ok(Value::Object(obj)) => Some(obj),
        _ => None,
    }
}

fn extract_tool_paths(obj: &Map<String, Value>) -> Vec<String> {
    let mut paths = Vec::new();
    let Some(metadata) = obj.get("metadata").and_then(Value::as_object) else {
        return paths;
    };
    if let Some(path) = metadata.get("path").and_then(Value::as_str)
        && !path.trim().is_empty()
    {
        paths.push(path.trim().to_owned());
    }
    if let Some(items) = metadata.get("paths").and_then(Value::as_array) {
        for item in items {
            if let Some(path) = item.as_str()
                && !path.trim().is_empty()
            {
                paths.push(path.trim().to_owned());
            }
        }
    }
    if let Some(files) = metadata.get("files").and_then(Value::as_array) {
        for file in files {
            // 批量读文件里的失败项不包含正文，不参与覆盖淘汰依赖判定。
            let has_error = file
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|err| !err.trim().is_empty());
            if has_error {
                continue;
            }
            if let Some(path) = file.get("path").and_then(Value::as_str)
                && !path.trim().is_empty()
            {
                paths.push(path.trim().to_owned());
            }
        }
    }
    paths
}

fn try_fold_scan_entry(entry: &ToolResultScanEntry<'_>) -> Option<(String, usize)> {
    let original_chars = entry.result.output.chars().count();
    if original_chars <= TOOL_RESULT_FOLD_MIN_CHARS {
        return None;
    }
    let parsed_now;
    let parsed_obj = match entry.parsed.as_ref() {
        Some(obj) => Some(obj),
        None => {
            parsed_now = parse_json_object(&entry.result.output);
            parsed_now.as_ref()
        }
    };
    let folded = match parsed_obj {
        Some(obj) => {
            if obj.get("folded").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            build_folded_json(
                obj,
                original_chars,
                entry.result.success,
                entry.result.shadow_archive_path.as_deref(),
            )
        }
        None => build_folded_plain(
            &entry.result.output,
            original_chars,
            entry.result.success,
            entry.result.shadow_archive_path.as_deref(),
        ),
    };
    let folded_chars = folded.chars().count();
    (folded_chars < original_chars).then_some((folded, original_chars - folded_chars))
}

fn try_fold_output(
    output: &str,
    success: bool,
    shadow_archive_path: Option<&str>,
) -> Option<(String, usize)> {
    if output.len() <= TOOL_RESULT_FOLD_MIN_CHARS || is_already_folded_raw(output) {
        return None;
    }
    let original_chars = output.chars().count();
    if original_chars <= TOOL_RESULT_FOLD_MIN_CHARS {
        return None;
    }
    let folded = match parse_json_object(output) {
        Some(obj) => {
            if obj.get("folded").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            build_folded_json(&obj, original_chars, success, shadow_archive_path)
        }
        None => build_folded_plain(output, original_chars, success, shadow_archive_path),
    };
    let folded_chars = folded.chars().count();
    (folded_chars < original_chars).then_some((folded, original_chars - folded_chars))
}

fn build_folded_json(
    obj: &Map<String, Value>,
    original_chars: usize,
    success: bool,
    shadow_archive_path: Option<&str>,
) -> String {
    let mut out = Map::new();
    out.insert("folded".to_owned(), Value::Bool(true));
    out.insert("original_chars".to_owned(), Value::from(original_chars));
    let tool = obj.get("tool").and_then(Value::as_str).unwrap_or("");
    if !tool.is_empty() {
        out.insert("tool".to_owned(), Value::String(tool.to_owned()));
    }
    if let Some(status) = obj.get("status").filter(|value| !value.is_null()) {
        out.insert("status".to_owned(), status.clone());
    }
    if let Some(error_type) = obj
        .get("error_type")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && *value != "none")
    {
        out.insert(
            "error_type".to_owned(),
            Value::String(error_type.to_owned()),
        );
    }
    if let Some(session_id) = obj.get("session_id").filter(|value| !value.is_null()) {
        out.insert("session_id".to_owned(), session_id.clone());
    }
    let has_output_ref = obj.get("output_ref").is_some_and(|value| !value.is_null());
    if let Some(output_ref) = obj.get("output_ref").filter(|value| !value.is_null()) {
        out.insert("output_ref".to_owned(), output_ref.clone());
    }

    let mut has_archive_path = false;
    if let Some(meta) = obj.get("metadata").and_then(Value::as_object) {
        copy_if_present(&mut out, meta, "path");
        copy_line_field(&mut out, meta, "lineStart");
        copy_line_field(&mut out, meta, "lineEnd");
        if tool == READ_FILE_TOOL
            && let Some(files) = compact_batch_read_files(meta)
        {
            out.insert("files".to_owned(), Value::Array(files));
        }
        if copy_if_present(&mut out, meta, "artifactPath")
            || copy_if_present(&mut out, meta, "archivePath")
        {
            has_archive_path = true;
        }
        copy_if_present(&mut out, meta, "exitCode");
    }
    if !has_output_ref
        && !has_archive_path
        && let Some(shadow_path) = shadow_archive_path
            .map(str::trim)
            .filter(|path| !path.is_empty())
    {
        out.insert(
            "archivePath".to_owned(),
            Value::String(shadow_path.to_owned()),
        );
        has_archive_path = true;
    }

    let status_failed = obj
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|status| status != "completed");
    if (!success || status_failed)
        && let Some(summary) = obj.get("summary").and_then(Value::as_str)
        && !summary.trim().is_empty()
    {
        out.insert(
            "error_preview".to_owned(),
            Value::String(truncate_chars(summary, TOOL_RESULT_FOLD_ERROR_HEAD_CHARS)),
        );
    }

    let is_batch_read = tool == READ_FILE_TOOL && out.contains_key("files");
    let hint = if is_batch_read {
        "历史批量读文件回执已折叠；如需原文请按 files 中的 path 与 lineStart-lineEnd 调用 builtin.read_file"
    } else if tool == READ_FILE_TOOL {
        "历史读文件回执已折叠；如需原文请按 path 与 lineStart-lineEnd 调用 builtin.read_file"
    } else if has_output_ref || has_archive_path {
        "历史工具回执已折叠；如需全文请按 output_ref 或归档路径分页读取"
    } else {
        "历史工具回执已折叠；如需原文请重新查询或调用 builtin.history_read_item"
    };
    out.insert("hint".to_owned(), Value::String(hint.to_owned()));
    serde_json::to_string(&Value::Object(out)).unwrap_or_else(|_| "{}".to_owned())
}

fn compact_batch_read_files(meta: &Map<String, Value>) -> Option<Vec<Value>> {
    let items = meta.get("files")?.as_array()?;
    let mut compacted = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let mut entry = Map::new();
        copy_if_present(&mut entry, obj, "path");
        copy_line_field(&mut entry, obj, "lineStart");
        copy_line_field(&mut entry, obj, "lineEnd");
        copy_if_present(&mut entry, obj, "error");
        if !entry.is_empty() {
            compacted.push(Value::Object(entry));
        }
    }
    (!compacted.is_empty()).then_some(compacted)
}

fn build_folded_plain(
    output: &str,
    original_chars: usize,
    success: bool,
    shadow_archive_path: Option<&str>,
) -> String {
    let mut out = Map::new();
    out.insert("folded".to_owned(), Value::Bool(true));
    out.insert("original_chars".to_owned(), Value::from(original_chars));
    out.insert(
        "status".to_owned(),
        Value::String(if success { "ok" } else { "error" }.to_owned()),
    );
    let mut has_archive_path = false;
    if let Some(shadow_path) = shadow_archive_path
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        out.insert(
            "archivePath".to_owned(),
            Value::String(shadow_path.to_owned()),
        );
        has_archive_path = true;
    }
    if !success && !output.trim().is_empty() {
        out.insert(
            "error_preview".to_owned(),
            Value::String(truncate_chars(output, TOOL_RESULT_FOLD_ERROR_HEAD_CHARS)),
        );
    }
    let hint = if has_archive_path {
        "历史回执已折叠；如需全文请按归档路径分页读取"
    } else {
        "历史回执已折叠；如需原文请重新查询或用 builtin.history_read_item 回读"
    };
    out.insert("hint".to_owned(), Value::String(hint.to_owned()));
    serde_json::to_string(&Value::Object(out)).unwrap_or_else(|_| "{}".to_owned())
}

fn copy_if_present(dst: &mut Map<String, Value>, src: &Map<String, Value>, key: &str) -> bool {
    if let Some(value) = src.get(key).filter(|value| !value.is_null()) {
        dst.insert(key.to_owned(), value.clone());
        return true;
    }
    false
}

fn copy_line_field(dst: &mut Map<String, Value>, src: &Map<String, Value>, key: &str) {
    let value = src
        .get(key)
        .or_else(|| src.get("page").and_then(|page| page.get(key)))
        .filter(|value| !value.is_null());
    if let Some(value) = value {
        dst.insert(key.to_owned(), value.clone());
    }
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(limit).collect();
    truncated.push_str("...");
    truncated
}
