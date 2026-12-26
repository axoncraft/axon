//! `builtin.memory_write` 写入遥测辅助：只记长度、状态与计数，不落正文。

use std::path::Path;
use std::time::Instant;

use crate::runtime_memory_metrics::{MemoryWriteSample, current_ms, record_write};

/// 写入入口已解析出的只读观测字段（仅长度与计数）。
pub(super) struct MemoryWriteObservation<'a> {
    config_path: &'a Path,
    started: Instant,
    kind: &'a str,
    pub(super) summary_tokens: u32,
    title_chars: u32,
    trigger_cue_chars: u32,
    anti_pattern_chars: u32,
    tag_count: u32,
}

impl<'a> MemoryWriteObservation<'a> {
    pub(super) fn new(
        config_path: &'a Path,
        started: Instant,
        kind: &'a str,
        summary: &str,
        title: Option<&str>,
        trigger_cue: Option<&str>,
        anti_pattern: Option<&str>,
        tags: &[String],
    ) -> Self {
        Self {
            config_path,
            started,
            kind,
            summary_tokens: axon_memory::estimate_l1_tokens(summary),
            title_chars: char_count(title),
            trigger_cue_chars: char_count(trigger_cue),
            anti_pattern_chars: char_count(anti_pattern),
            tag_count: u32::try_from(tags.len()).unwrap_or(u32::MAX),
        }
    }
}

fn char_count(value: Option<&str>) -> u32 {
    u32::try_from(value.unwrap_or("").chars().count()).unwrap_or(u32::MAX)
}

/// 登记一次写入结果。
pub(super) fn record_write_observation(
    observation: &MemoryWriteObservation<'_>,
    status: &str,
    merged_existing: bool,
    superseded_count: u32,
    similarity_bp: u16,
    namespace: &str,
) {
    record_write(
        observation.config_path,
        MemoryWriteSample {
            sampled_at_ms: current_ms(),
            pid: std::process::id(),
            status: status.to_owned(),
            memory_kind: observation.kind.to_owned(),
            summary_tokens: observation.summary_tokens,
            title_chars: observation.title_chars,
            trigger_cue_chars: observation.trigger_cue_chars,
            anti_pattern_chars: observation.anti_pattern_chars,
            tag_count: observation.tag_count,
            merged_existing,
            superseded_count,
            similarity_bp,
            namespace: namespace.to_owned(),
            elapsed_ms: u64::try_from(observation.started.elapsed().as_millis())
                .unwrap_or(u64::MAX),
        },
    );
}

/// 把写入运行时错误归类为遥测状态。
pub(super) fn classify_write_error(message: &str) -> &'static str {
    if message.contains("命中已有反模式约束") || message.contains("antiPatternBp=") {
        "anti_pattern_blocked"
    } else if message.contains("近似重复记忆") || message.contains("similarityBp=") {
        "similar_blocked"
    } else if message.contains("ToolInvalidArguments")
        || message.contains("InvalidInput")
        || message.contains("必须")
        || message.contains("不能")
        || message.contains("超过")
        || message.contains("无效")
        || message.contains("不存在")
        || message.contains("非法")
    {
        "rejected_validation"
    } else {
        "error"
    }
}

/// 从拒绝回执里提取 `similarityBp=NNNN` 的数值。
pub(super) fn parse_similarity_bp(message: &str) -> Option<u16> {
    let rest = message.split("similarityBp=").nth(1)?;
    let digits = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();
    digits.parse::<u16>().ok()
}
