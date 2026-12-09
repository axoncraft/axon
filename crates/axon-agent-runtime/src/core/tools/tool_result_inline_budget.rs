//! 工具结果内联体积预算。
//!
//! 会话历史里的工具结果此前只清空空元数据，正文不设体积上限：一条 2 MB 的
//! 命令输出在之后每一轮都会原样重新进入请求。本模块把「单条工具结果能占多少
//! inline 字符」固定为与会话年龄无关的常量，超出部分写入内容归档，上下文只
//! 保留头部、固定省略标记与尾部。
//!
//! 裁剪口径逐字对齐 DSH 的 `compaction-tool-result-pruner`：阈值 8192 字符，
//! 头部 4096、尾部 1024，中段替换为固定标记；不变式
//! `headChars + marker + tailChars <= thresholdChars` 由编译期断言守住。
//!
//! 两个入口共用同一套常量与纯函数：
//! - 入账：`ToolRegistry::materialize_output*` 生成 `ToolResult` 时裁剪；
//! - 历史投影：`agent_model_tool_history` 在发送 Provider 前再兜一层。
//!
//! 裁剪是纯函数：同一输入、同一预算必然得到逐字节一致的输出，因此会话重放与
//! prompt 缓存前缀不会因裁剪本身漂移。

use std::{io, path::Path};

use axon_domain::OutputRef;
use serde_json::{Map, Value};

use super::ContentArchiveRuntime;
use crate::AgentModelMessage;

/// 单条工具结果允许进入上下文的字符阈值。
pub(crate) const TOOL_RESULT_MAX_INLINE_CHARS: usize = 8_192;
/// 头部保留字符数。
pub(crate) const TOOL_RESULT_INLINE_HEAD_CHARS: usize = 4_096;
/// 尾部保留字符数。
pub(crate) const TOOL_RESULT_INLINE_TAIL_CHARS: usize = 1_024;
/// 中段固定替换标记，逐字对齐 DSH。
pub(crate) const TOOL_RESULT_INLINE_PRUNE_MARKER: &str =
    "\n\n[... tool result middle pruned ...]\n\n";
/// 归档读取提示。
pub(crate) const TOOL_RESULT_ARCHIVE_READ_HINT: &str = "可用 axon sessions output 读取全文";
/// 归档定位的最大字符数；定位过长时截断，保证提示本身不撑破预算。
pub(crate) const TOOL_RESULT_ARCHIVE_LOCATOR_MAX_CHARS: usize = 512;
/// JSON 载荷收缩时优先保留的字段。
const INLINE_PAYLOAD_RETAINED_FIELDS: [&str; 9] = [
    "tool",
    "status",
    "error_type",
    "remote_trigger_allowed",
    "filesystem_write_performed",
    "session_id",
    "output_ref",
    "archive_read_hint",
    "inline_clip",
];

/// DSH 裁剪参数必须自洽：头 + 标记 + 尾不得超过阈值。
const _: () = assert!(
    TOOL_RESULT_INLINE_HEAD_CHARS
        + TOOL_RESULT_INLINE_PRUNE_MARKER.len()
        + TOOL_RESULT_INLINE_TAIL_CHARS
        <= TOOL_RESULT_MAX_INLINE_CHARS,
    "工具结果裁剪参数违反 headChars + marker + tailChars <= thresholdChars"
);

/// 内联预算参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ToolResultInlineBudget {
    /// inline 字符阈值。
    max_inline_chars: usize,
    /// 头部保留字符数。
    head_chars: usize,
    /// 尾部保留字符数。
    tail_chars: usize,
}

impl ToolResultInlineBudget {
    /// 固定裁剪口径：入账与历史投影共用。
    #[must_use]
    pub(crate) const fn standard() -> Self {
        Self {
            max_inline_chars: TOOL_RESULT_MAX_INLINE_CHARS,
            head_chars: TOOL_RESULT_INLINE_HEAD_CHARS,
            tail_chars: TOOL_RESULT_INLINE_TAIL_CHARS,
        }
    }

    /// inline 字符阈值。
    #[must_use]
    pub(crate) const fn max_inline_chars(self) -> usize {
        self.max_inline_chars
    }

    /// 判断正文是否超出阈值。
    ///
    /// 字节数不超过阈值时字符数必然也不超过，先做常数级短路。
    #[must_use]
    pub(crate) fn exceeds(self, text: &str) -> bool {
        text.len() > self.max_inline_chars && text.chars().count() > self.max_inline_chars
    }

    /// 按阈值裁剪正文；未超阈值时返回 `None`。
    #[must_use]
    pub(crate) fn clip(self, text: &str) -> Option<ToolResultInlineClip> {
        self.exceeds(text).then(|| self.clip_required(text))
    }

    /// 已知超阈值时的裁剪入口：头 + 固定标记 + 尾。
    fn clip_required(self, text: &str) -> ToolResultInlineClip {
        let original_chars = text.chars().count();
        let head = take_chars(text, self.head_chars);
        let tail = take_chars_suffix(text, self.tail_chars);
        let retained_chars = head.chars().count() + tail.chars().count();
        let mut clipped = String::new();
        clipped.push_str(&head);
        clipped.push_str(TOOL_RESULT_INLINE_PRUNE_MARKER);
        clipped.push_str(&tail);
        ToolResultInlineClip {
            text: clipped,
            original_chars,
            retained_chars,
            omitted_chars: original_chars.saturating_sub(retained_chars),
        }
    }
}

/// 一次裁剪的产物。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolResultInlineClip {
    /// 进入上下文的正文。
    pub(crate) text: String,
    /// 原始字符数。
    pub(crate) original_chars: usize,
    /// 保留字符数：只统计头尾正文，不含固定标记。
    pub(crate) retained_chars: usize,
    /// 省略字符数。
    pub(crate) omitted_chars: usize,
}

/// 超过此字符数的非超限结果顺手写入归档以生成 `OutputRef`，不裁剪当轮内联正文。
pub(crate) const TOOL_RESULT_ARCHIVE_THRESHOLD_CHARS: usize = 512;

/// 入账裁剪的产物。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolResultInlineIngest {
    /// 进入上下文的正文。
    pub(crate) summary: String,
    /// 全文归档引用；没有归档根时为 `None`。
    pub(crate) output_ref: Option<OutputRef>,
    /// 原始字符数。
    pub(crate) original_chars: usize,
}

/// 入账即裁剪：超出阈值时归档全文，只保留头尾与归档定位。
///
/// 没有归档根时仍执行裁剪（单条结果的 inline 上界与会话年龄无关），但提示里
/// 不会给出并不存在的归档定位。
pub(crate) fn clip_tool_output_for_ingest(
    archive_root: Option<&Path>,
    stream: &str,
    source_trace: &str,
    text: &str,
) -> io::Result<Option<ToolResultInlineIngest>> {
    let budget = ToolResultInlineBudget::standard();
    if !budget.exceeds(text) {
        return Ok(None);
    }
    let clip = budget.clip_required(text);
    let Some(archive_root) = archive_root else {
        return Ok(Some(ToolResultInlineIngest {
            summary: format!("{}{}", clip.text, missing_archive_notice()),
            output_ref: None,
            original_chars: clip.original_chars,
        }));
    };

    let archived = ContentArchiveRuntime::default().archive_text_with_preview(
        archive_root,
        stream,
        text,
        source_trace,
        "",
        true,
    )?;
    let mut output_ref = archived.output_ref.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "工具输出归档未生成 OutputRef")
    })?;
    let locator = archive_locator(archive_root, &output_ref);
    let summary = format!("{}{}", clip.text, archive_notice(&locator));
    // 归档预览与进入上下文的正文明细保持同一份，避免两套截断口径。
    output_ref.preview.clone_from(&summary);
    Ok(Some(ToolResultInlineIngest {
        summary,
        output_ref: Some(output_ref),
        original_chars: clip.original_chars,
    }))
}

/// 历史投影：判断工具结果是否超出 inline 阈值。
#[must_use]
pub(crate) fn history_tool_result_requires_clip(message: &AgentModelMessage) -> bool {
    message
        .provider_metadata
        .as_ref()
        .and_then(|metadata| metadata.tool_result.as_ref())
        .is_some_and(|result| ToolResultInlineBudget::standard().exceeds(&result.output))
}

/// 历史投影：把超阈值工具结果裁剪为头/中段标记/尾，只改进入上下文的副本。
///
/// 裁剪落 `inline_clip` 结构（可重放的 shadow 记录），并保留 `output_ref`，
/// 因此裁剪后的工具结果仍能经既有归档通道读回原文。返回是否发生裁剪。
pub(crate) fn clip_history_tool_result_inline(message: &mut AgentModelMessage) -> bool {
    let Some(result) = message
        .provider_metadata
        .as_mut()
        .and_then(|metadata| metadata.tool_result.as_mut())
    else {
        return false;
    };
    if !ToolResultInlineBudget::standard().exceeds(&result.output) {
        return false;
    }
    result.output = clip_history_output(&result.output);
    true
}

/// 裁剪历史工具结果正文：结构化载荷保结构，纯文本走通用头/中段标记/尾。
fn clip_history_output(output: &str) -> String {
    if let Some(clipped) = clip_json_tool_result(output) {
        return clipped;
    }
    let budget = ToolResultInlineBudget::standard();
    budget.clip(output).map_or_else(
        || output.to_owned(),
        |clip| format!("{}{}", clip.text, missing_archive_notice()),
    )
}

/// 结构化工具结果载荷：只裁剪 `summary`，保留 `output_ref` 与状态字段。
fn clip_json_tool_result(output: &str) -> Option<String> {
    let payload: Value = serde_json::from_str(output).ok()?;
    let object = payload.as_object()?;
    let summary = object.get("summary")?.as_str()?;
    let locator = payload_archive_locator(object);
    let budget = ToolResultInlineBudget::standard();
    let clipped = budget.clip(summary);

    // 先试完整载荷，再试精简载荷；两者都放不下时强制裁剪摘要重排。
    if let Some(rendered) = render_within(
        object,
        summary,
        clipped.as_ref(),
        locator.as_deref(),
        false,
        budget,
    ) {
        return Some(rendered);
    }
    if let Some(rendered) = render_within(
        object,
        summary,
        clipped.as_ref(),
        locator.as_deref(),
        true,
        budget,
    ) {
        return Some(rendered);
    }
    let forced = clipped.unwrap_or_else(|| budget.clip_required(summary));
    render_within(
        object,
        &forced.text,
        Some(&forced),
        locator.as_deref(),
        true,
        budget,
    )
}

/// 渲染一份载荷；落在阈值内时返回渲染结果。
fn render_within(
    object: &Map<String, Value>,
    summary: &str,
    clip: Option<&ToolResultInlineClip>,
    locator: Option<&str>,
    compact: bool,
    budget: ToolResultInlineBudget,
) -> Option<String> {
    let mut rendered = if compact {
        let mut map = Map::new();
        for key in INLINE_PAYLOAD_RETAINED_FIELDS {
            if let Some(value) = object.get(key) {
                map.insert(key.to_owned(), value.clone());
            }
        }
        map
    } else {
        object.clone()
    };
    if compact
        && let Some(ref_object) = rendered
            .get_mut("output_ref")
            .and_then(Value::as_object_mut)
    {
        // 预览与归档正文重复；紧口径下只保留可回读的远引，结构字段保持完整。
        ref_object.insert("preview".to_owned(), Value::String(String::new()));
    }
    rendered.insert("summary".to_owned(), Value::String(summary.to_owned()));
    rendered.insert(
        "inline_clip".to_owned(),
        inline_clip_value(summary, clip, locator),
    );
    let serialized = Value::Object(rendered).to_string();
    (serialized.chars().count() <= budget.max_inline_chars()).then_some(serialized)
}

/// 裁剪 shadow 记录：写入载荷，供会话重放与审计读取。
fn inline_clip_value(
    summary: &str,
    clip: Option<&ToolResultInlineClip>,
    locator: Option<&str>,
) -> Value {
    let original_chars = clip.map_or_else(|| summary.chars().count(), |clip| clip.original_chars);
    let retained_chars = clip.map_or_else(|| summary.chars().count(), |clip| clip.retained_chars);
    serde_json::json!({
        "summary_pruned": clip.is_some(),
        "omitted_chars": original_chars.saturating_sub(retained_chars),
        "original_chars": original_chars,
        "retained_chars": retained_chars,
        "locator": locator,
        "hint": TOOL_RESULT_ARCHIVE_READ_HINT,
    })
}

/// 从载荷里取归档定位：优先用绝对归档路径，其次用相对引用加内容哈希。
fn payload_archive_locator(object: &Map<String, Value>) -> Option<String> {
    let output_ref = object.get("output_ref");
    if let Some(path) = output_ref
        .and_then(|value| value.get("readPath"))
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
    {
        return Some(clamp_locator(path));
    }
    if let Some(path) = object
        .get("metadata")
        .and_then(|metadata| metadata.get("archivePath"))
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
    {
        return Some(clamp_locator(path));
    }
    let relative_path = output_ref?
        .get("archiveRef")
        .and_then(|archive_ref| archive_ref.get("relativePath"))
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())?;
    let sha256 = output_ref
        .and_then(|value| value.get("sha256"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    Some(clamp_locator(&format!(
        "{relative_path}（sha256 {sha256}）"
    )))
}

/// 归档定位：绝对路径 + 内容哈希，模型与界面读同一份定位。
fn archive_locator(archive_root: &Path, output_ref: &OutputRef) -> String {
    let locator = match output_ref.archive_ref.as_ref() {
        Some(archive_ref) => format!(
            "{}（sha256 {}）",
            archive_root.join(&archive_ref.relative_path).display(),
            output_ref.sha256
        ),
        None => format!("sha256 {}", output_ref.sha256),
    };
    clamp_locator(&locator)
}

/// 归档定位过长时截断：提示本身必须落在预算内。
fn clamp_locator(locator: &str) -> String {
    take_chars(locator, TOOL_RESULT_ARCHIVE_LOCATOR_MAX_CHARS)
}

/// 有归档时的提示：定位 + 读取全文的方式。
fn archive_notice(locator: &str) -> String {
    format!("\n\n（归档定位 {locator}；{TOOL_RESULT_ARCHIVE_READ_HINT}）")
}

/// 没有归档时的提示：只说明省略，不提示不存在的读回方式。
fn missing_archive_notice() -> &'static str {
    "\n\n（该结果没有归档定位）"
}

/// 取前 `limit` 个字符。
fn take_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// 取末尾 `limit` 个字符。
fn take_chars_suffix(text: &str, limit: usize) -> String {
    let total = text.chars().count();
    text.chars().skip(total.saturating_sub(limit)).collect()
}

#[cfg(test)]
#[path = "tool_result_inline_budget_tests.rs"]
mod tests;
