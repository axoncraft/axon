//! 主会话过程句的语音播报缓冲与限流。
//!
//! 主会话的 assistant 增量是流式片段：这里先按句号或换行聚合成可播报的句子，
//! 过滤空串、纯标点与纯 Markdown 结构行，再按「同轮 1.5 秒一条、最多 5 条」放行。
//! 超出限流的候选由调用方计入 `announce_dropped`，不允许静默吞掉。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::super::voice_tone::speech_text_from_reply;

/// 同一主会话轮次内两条过程播报的最小间隔。
const MIN_PROGRESS_INTERVAL: Duration = Duration::from_millis(1_500);
/// 同一主会话轮次最多播报的过程句数量。
const MAX_PROGRESS_PER_TURN: u32 = 5;
/// 单条过程播报的最大字符数。
const MAX_PROGRESS_CHARS: usize = 200;
/// 未遇到句界时最多缓冲的字符数，避免异常长文本无限增长。
const MAX_PROGRESS_BUFFER_CHARS: usize = 512;

/// 一条过程增量的处理结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ProgressOutcome {
    /// 允许播报的干净文本。
    Announce(String),
    /// 超过同轮限流，被丢弃（调用方必须计入指标）。
    Dropped,
}

#[derive(Debug, Default)]
struct ProgressStream {
    buffer: String,
}

#[derive(Debug, Default)]
struct ProgressGate {
    last_at: Option<Instant>,
    emitted: u32,
}

impl ProgressGate {
    fn allow(&mut self, now: Instant) -> bool {
        if self.emitted >= MAX_PROGRESS_PER_TURN {
            return false;
        }
        if self
            .last_at
            .is_some_and(|last| now.saturating_duration_since(last) < MIN_PROGRESS_INTERVAL)
        {
            return false;
        }
        self.emitted = self.emitted.saturating_add(1);
        self.last_at = Some(now);
        true
    }
}

/// 单会话内按主会话轮次维护的过程句缓冲与限流闸门。
#[derive(Debug, Default)]
pub(super) struct ProgressAnnouncements {
    streams: HashMap<String, ProgressStream>,
    gates: HashMap<String, ProgressGate>,
}

impl ProgressAnnouncements {
    /// 喂入一段主会话 assistant 增量，返回本次应处理的播报结论。
    pub(super) fn observe(
        &mut self,
        interaction_id: &str,
        delta: &str,
        now: Instant,
    ) -> Vec<ProgressOutcome> {
        if delta.is_empty() {
            return Vec::new();
        }
        let candidates = self
            .streams
            .entry(interaction_id.to_owned())
            .or_default()
            .push_delta(delta);
        let mut outcomes = Vec::new();
        for candidate in candidates {
            let Some(text) = prepare_progress_text(&candidate) else {
                continue;
            };
            let gate = self.gates.entry(interaction_id.to_owned()).or_default();
            if gate.allow(now) {
                outcomes.push(ProgressOutcome::Announce(text));
            } else {
                outcomes.push(ProgressOutcome::Dropped);
            }
        }
        outcomes
    }

    /// 主会话轮次结束后释放该轮的缓冲与计数状态。
    pub(super) fn forget(&mut self, interaction_id: &str) {
        self.streams.remove(interaction_id);
        self.gates.remove(interaction_id);
    }
}

impl ProgressStream {
    fn push_delta(&mut self, delta: &str) -> Vec<String> {
        self.buffer.push_str(delta);
        let mut candidates = Vec::new();
        loop {
            if let Some(end) = find_boundary(&self.buffer) {
                let tail = self.buffer.split_off(end);
                let candidate = std::mem::replace(&mut self.buffer, tail);
                candidates.push(candidate);
                continue;
            }
            if self.buffer.chars().count() >= MAX_PROGRESS_BUFFER_CHARS {
                let cut = self
                    .buffer
                    .char_indices()
                    .nth(MAX_PROGRESS_CHARS)
                    .map_or(self.buffer.len(), |(index, _)| index);
                let tail = self.buffer.split_off(cut);
                let candidate = std::mem::replace(&mut self.buffer, tail);
                candidates.push(candidate);
            }
            break;
        }
        candidates
    }
}

fn find_boundary(text: &str) -> Option<usize> {
    text.char_indices().find_map(|(index, ch)| {
        matches!(ch, '\n' | '。' | '！' | '？' | '!' | '?').then_some(index + ch.len_utf8())
    })
}

fn prepare_progress_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_markdown_structure(trimmed) {
        return None;
    }
    let speech = speech_text_from_reply(raw);
    if speech.is_empty() || !has_speakable_char(&speech) {
        return None;
    }
    Some(truncate_progress(&speech))
}

fn is_markdown_structure(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("```")
        || trimmed.starts_with("~~~")
        || trimmed.starts_with('|')
        || is_table_separator(trimmed)
        || is_standalone_list_marker(trimmed)
        || is_bold_only(trimmed)
        || !has_speakable_char(trimmed)
    {
        return true;
    }
    false
}

fn is_table_separator(line: &str) -> bool {
    line.contains('-')
        && line
            .chars()
            .all(|ch| matches!(ch, '-' | ':' | '|' | ' ' | '\t'))
}

fn is_standalone_list_marker(line: &str) -> bool {
    let trimmed = line.trim();
    if matches!(trimmed, "-" | "*" | "+" | ">" | "•") {
        return true;
    }
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 {
        let rest = &trimmed[digits..];
        if (rest.starts_with('.') || rest.starts_with(')')) && rest[1..].trim().is_empty() {
            return true;
        }
    }
    false
}

fn is_bold_only(line: &str) -> bool {
    ["**", "__"].iter().any(|marker| {
        line.strip_prefix(marker)
            .and_then(|rest| rest.strip_suffix(marker))
            .is_some_and(|inner| !inner.trim().is_empty() && !inner.contains(marker))
    })
}

fn has_speakable_char(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric)
}

fn truncate_progress(text: &str) -> String {
    if text.chars().count() <= MAX_PROGRESS_CHARS {
        return text.to_owned();
    }
    let mut out = String::new();
    for (index, ch) in text.chars().enumerate() {
        if index >= MAX_PROGRESS_CHARS {
            break;
        }
        out.push(ch);
        if matches!(ch, '。' | '！' | '？' | '!' | '?') {
            break;
        }
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::{MAX_PROGRESS_CHARS, ProgressAnnouncements, ProgressOutcome, truncate_progress};
    use std::time::{Duration, Instant};

    #[test]
    fn progress_candidates_filter_markdown_and_truncate_long_sentences() {
        let mut progress = ProgressAnnouncements::default();
        let now = Instant::now();
        let outcomes = progress.observe(
            "iid",
            "**进度**\n| a | b |\n```\n- \n我看看高德天气的接口怎么调。",
            now,
        );
        assert_eq!(
            outcomes,
            vec![ProgressOutcome::Announce(
                "我看看高德天气的接口怎么调。".to_owned()
            )]
        );

        let long = format!("{}。{}", "很长的过程句".repeat(10), "后面还有".repeat(60));
        let clipped = truncate_progress(&long);
        assert!(clipped.chars().count() <= MAX_PROGRESS_CHARS);
        assert!(clipped.ends_with('。'));
        assert!(clipped.starts_with("很长的过程句"));
    }

    #[test]
    fn progress_gate_allows_five_and_drops_excess() {
        let mut progress = ProgressAnnouncements::default();
        let start = Instant::now();
        let mut announced = 0;
        let mut dropped = 0;
        for index in 0..6 {
            let outcomes = progress.observe(
                "iid",
                &format!("进度句{index}。"),
                start + Duration::from_secs(index * 2),
            );
            for outcome in outcomes {
                match outcome {
                    ProgressOutcome::Announce(_) => announced += 1,
                    ProgressOutcome::Dropped => dropped += 1,
                }
            }
        }
        assert_eq!(announced, 5);
        assert_eq!(dropped, 1);
    }
}
