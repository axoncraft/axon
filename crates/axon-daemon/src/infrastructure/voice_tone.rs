//! 语音前脑情绪/语气头流式解析与 TTS 风格指令映射。
//!
//! 前脑可在回复最开头输出可选的 `[tone:标签]` 或 `[tone:标签|简短语气说明]`。
//! 本模块在流式增量阶段尽早识别并剥离该头部（绝不透出到聊天气泡、转录或 TTS 朗读正文），
//! 并将其映射为云端流式 TTS（火山 `context_texts` / 百炼 `instruction`）可理解的自然语言风格指令。

use axon_config::voice::{parse_tone_tag_entry, tone_tag_lookup_key};
use axon_voice::{Verbosity, render::render_for_speech};

/// 语气控制头缓冲长度上限（字节）：超过则按普通正文立即放行，避免阻塞首包。
const MAX_HEADER_BYTES: usize = 160;
/// 映射后发给云端 TTS 的单条风格指令最大字符数。
const MAX_INSTRUCTION_CHARS: usize = 120;

/// 解析后的单轮语音合成风格指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct VoiceToneDirective {
    /// 归一化后的情绪标签（如 `warm`、`cheerful`）。
    pub(super) tone: String,
    /// 传给流式 TTS 的自然语言风格描述。
    pub(super) instruction: String,
}

/// 前脑回复头部的流式语气解析器（每轮语音回合创建一个实例）。
pub(super) struct StreamingToneParser {
    buffer: String,
    resolved: bool,
    directive: Option<VoiceToneDirective>,
    skip_leading_ws: bool,
    configured_meanings: Vec<(String, String)>,
}

impl StreamingToneParser {
    #[cfg_attr(not(test), expect(dead_code))]
    pub(super) fn new() -> Self {
        Self::with_tone_tags(&[])
    }

    pub(super) fn with_tone_tags(tags: &[String]) -> Self {
        let configured_meanings = tags
            .iter()
            .filter_map(|raw| {
                let (tag, meaning) = parse_tone_tag_entry(raw)?;
                let meaning = meaning?;
                Some((tone_tag_lookup_key(&tag), meaning))
            })
            .collect();
        Self {
            buffer: String::new(),
            resolved: false,
            directive: None,
            skip_leading_ws: false,
            configured_meanings,
        }
    }

    /// 喂入一段增量文本，返回 `(首次确定的风格决策, 剥离头部后的纯净正文)`。
    ///
    /// 返回的风格决策仅在解析器从「待定」切换为「已定」那一刻为 `Some(...)`，后续恒为 `None`。
    pub(super) fn push(&mut self, delta: &str) -> (Option<Option<VoiceToneDirective>>, String) {
        if delta.is_empty() {
            return (None, String::new());
        }
        if self.resolved {
            if self.skip_leading_ws {
                let trimmed = trim_leading_ws(delta);
                if trimmed.is_empty() {
                    return (None, String::new());
                }
                self.skip_leading_ws = false;
                return (None, trimmed.to_owned());
            }
            return (None, delta.to_owned());
        }

        self.buffer.push_str(delta);
        self.try_resolve()
    }

    /// 结束当前流并刷新未决缓冲，确保不丢失任何前缀文本。
    pub(super) fn finish(&mut self) -> String {
        self.skip_leading_ws = false;
        if self.resolved {
            return String::new();
        }
        self.resolved = true;
        std::mem::take(&mut self.buffer)
    }

    /// 若本轮已解析出非中性风格指令，返回其 TTS 指令文本。
    pub(super) fn resolved_instruction(&self) -> Option<&str> {
        self.directive
            .as_ref()
            .map(|item| item.instruction.as_str())
    }

    fn try_resolve(&mut self) -> (Option<Option<VoiceToneDirective>>, String) {
        let trimmed = trim_leading_ws(&self.buffer);
        if trimmed.is_empty() {
            if self.buffer.len() >= 16 {
                return self.resolve_plain();
            }
            return (None, String::new());
        }

        let (prefix, open_char, close_char) = if trimmed.starts_with('[') {
            ("[tone:", '[', ']')
        } else if trimmed.starts_with('【') {
            ("【tone:", '【', '】')
        } else {
            return self.resolve_plain();
        };

        let prefix_chars = prefix.chars().count();
        let lower_head: String = trimmed.chars().take(prefix_chars).collect();
        let lower_head = lower_head.to_ascii_lowercase();
        if trimmed.chars().count() < prefix_chars {
            if !prefix.starts_with(&lower_head) || trimmed.len() > MAX_HEADER_BYTES {
                return self.resolve_plain();
            }
            return (None, String::new());
        }
        if lower_head != prefix {
            return self.resolve_plain();
        }

        let body_and_rest = &trimmed[prefix.len()..];
        let Some(close_rel) = find_matching_close(body_and_rest, open_char, close_char) else {
            if body_and_rest.contains(['\n', '\r']) || trimmed.len() > MAX_HEADER_BYTES {
                return self.resolve_plain();
            }
            return (None, String::new());
        };

        let inner = &body_and_rest[..close_rel];
        let header_bytes = prefix.len() + close_rel + close_char.len_utf8();
        if inner.contains(['\n', '\r']) || header_bytes > MAX_HEADER_BYTES {
            return self.resolve_plain();
        }

        let rest = trim_leading_ws(&body_and_rest[close_rel + close_char.len_utf8()..]).to_owned();
        let directive = parse_directive_inner(inner, &self.configured_meanings);
        self.resolved = true;
        self.directive = directive.clone();
        self.skip_leading_ws = rest.is_empty();
        self.buffer.clear();
        (Some(directive), rest)
    }

    fn resolve_plain(&mut self) -> (Option<Option<VoiceToneDirective>>, String) {
        self.resolved = true;
        self.directive = None;
        self.skip_leading_ws = false;
        let out = std::mem::take(&mut self.buffer);
        (Some(None), out)
    }
}

/// 一次性解析并剥离整段文本开头的 `[tone:...]`（用于终态文本兜底与测试）。
pub(super) fn strip_tone_header(text: &str) -> (Option<VoiceToneDirective>, String) {
    strip_tone_header_with_tone_tags(text, &[])
}

/// 携带当前 TTS 语气标签映射一次性解析并剥离 `[tone:...]` 头部。
pub(super) fn strip_tone_header_with_tone_tags(
    text: &str,
    tone_tags: &[String],
) -> (Option<VoiceToneDirective>, String) {
    let mut parser = StreamingToneParser::with_tone_tags(tone_tags);
    let (resolved, mut clean) = parser.push(text);
    clean.push_str(&parser.finish());
    (resolved.flatten(), clean)
}

/// 剥离行首协议方括号标签：`[text]`、`[voice]`、`[tone:warm]` 等。
///
/// 只处理行首标签，正文中的普通方括号内容保持原样；标签大小写不敏感，
/// 前面允许 UTF-8 BOM、半角空白与全角空白。
#[must_use]
pub(super) fn strip_protocol_markers(text: &str) -> String {
    let (_, clean) = strip_tone_header(text);
    strip_line_tags(&clean)
}

/// 从最终答复中挑选真正应该送给 TTS 的文本。
///
/// 有 `[text]` 行时只朗读这些行；没有时把答复本体去掉 Markdown 后作为播报文本。
/// 原始答复的落库不由本函数负责，调用方仍可保留完整正文。
#[must_use]
pub(super) fn speech_text_from_reply(reply: &str) -> String {
    let (_, clean) = strip_tone_header(reply);
    let mut spoken_lines = Vec::new();
    for line in clean.lines() {
        let Some(rest) = text_tag_rest(line) else {
            continue;
        };
        let rest = strip_line_tags(rest);
        let rest = rest.trim();
        if !rest.is_empty() {
            spoken_lines.push(rest.to_owned());
        }
    }
    let source = if spoken_lines.is_empty() {
        strip_protocol_markers(reply)
    } else {
        spoken_lines.join("\n")
    };
    render_for_speech(&source, Verbosity::Detailed)
        .trim()
        .to_owned()
}

/// 流式 TTS 输入过滤器：在增量到达时剥离行首协议标签，并保持跨增量状态。
///
/// 模型可能把 `[text]` 拆成多段增量送达，因此不能在单个 delta 上做无状态替换。
#[derive(Debug)]
pub(super) struct SpeechMarkerFilter {
    at_line_start: bool,
    pending: String,
    pending_tag: bool,
    pending_depth: usize,
}

impl Default for SpeechMarkerFilter {
    fn default() -> Self {
        Self {
            at_line_start: true,
            pending: String::new(),
            pending_tag: false,
            pending_depth: 0,
        }
    }
}

impl SpeechMarkerFilter {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// 喂入一段增量，返回可继续送进朗读渲染器的干净文本。
    pub(super) fn push(&mut self, delta: &str) -> String {
        let mut out = String::with_capacity(delta.len());
        for ch in delta.chars() {
            self.push_char(ch, &mut out);
        }
        out
    }

    /// 收尾：把尚未决出的行首缓冲原样交还，避免静默丢字。
    pub(super) fn flush(&mut self) -> String {
        self.pending_tag = false;
        self.pending_depth = 0;
        self.at_line_start = false;
        std::mem::take(&mut self.pending)
    }

    fn push_char(&mut self, ch: char, out: &mut String) {
        if self.pending_tag {
            self.pending.push(ch);
            if ch == '[' {
                self.pending_depth += 1;
            } else if ch == ']' {
                self.pending_depth = self.pending_depth.saturating_sub(1);
                if self.pending_depth == 0 {
                    if bracket_tag_after_leading_ws(&self.pending).is_some() {
                        self.pending.clear();
                        self.pending_tag = false;
                    } else {
                        out.push_str(&self.pending);
                        self.pending.clear();
                        self.pending_tag = false;
                        self.at_line_start = false;
                    }
                    return;
                }
            }
            if ch == '\n' || self.pending.len() > 64 {
                out.push_str(&self.pending);
                self.pending.clear();
                self.pending_tag = false;
                self.pending_depth = 0;
                self.at_line_start = ch == '\n';
            }
            return;
        }
        if self.at_line_start {
            if ch.is_whitespace() || ch == '\u{feff}' {
                self.pending.push(ch);
                if ch == '\n' {
                    out.push_str(&self.pending);
                    self.pending.clear();
                }
                return;
            }
            if ch == '[' {
                self.pending.push(ch);
                self.pending_tag = true;
                self.pending_depth = 1;
                return;
            }
            self.pending.clear();
            out.push(ch);
            self.at_line_start = false;
            return;
        }
        out.push(ch);
        if ch == '\n' {
            self.at_line_start = true;
        }
    }
}

fn strip_line_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let mut rest = line;
        let mut stripped = false;
        while let Some(after) = bracket_tag_after_leading_ws(rest) {
            rest = after.trim_start_matches(is_horizontal_ws_or_bom);
            stripped = true;
        }
        if stripped {
            out.push_str(rest);
        } else {
            out.push_str(line);
        }
    }
    out
}

fn text_tag_rest(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
    let rest = trimmed.strip_prefix('[')?;
    let close = rest.find(']')?;
    if !rest[..close].trim().eq_ignore_ascii_case("text") {
        return None;
    }
    Some(&rest[close + 1..])
}

fn find_matching_close(s: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 1usize;
    for (idx, ch) in s.char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn bracket_tag_after_leading_ws(input: &str) -> Option<&str> {
    let trimmed = input.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
    let rest = trimmed.strip_prefix('[')?;
    let close = find_matching_close(rest, '[', ']')?;
    if !is_protocol_tag_inner(&rest[..close]) {
        return None;
    }
    Some(&rest[close + 1..])
}

fn is_protocol_tag_inner(inner: &str) -> bool {
    let (name, detail) = match inner.split_once(':') {
        Some((name, detail)) => (name.trim(), Some(detail)),
        None => (inner.trim(), None),
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic()
        || name.chars().count() > 32
        || !chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
    {
        return false;
    }
    detail.is_none_or(|value| !value.contains(['\n', '\r']) && !value.chars().any(char::is_control))
}

fn is_horizontal_ws_or_bom(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\u{3000}' | '\u{feff}')
}

fn trim_leading_ws(s: &str) -> &str {
    s.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
}

fn format_style_from_meaning(text: &str) -> Option<String> {
    let clean = sanitize_hint(text);
    if clean.is_empty() {
        return None;
    }
    if ["请用", "用", "以", "你说话"]
        .iter()
        .any(|prefix| clean.starts_with(prefix))
    {
        Some(clean)
    } else {
        Some(format!("请用{clean}的口吻回答"))
    }
}

fn unwrap_outer_brackets(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.trim();
    }
    if let Some(inner) = trimmed
        .strip_prefix('【')
        .and_then(|s| s.strip_suffix('】'))
    {
        return inner.trim();
    }
    trimmed
}

fn parse_directive_inner(
    inner: &str,
    configured_meanings: &[(String, String)],
) -> Option<VoiceToneDirective> {
    let (raw_tag, raw_detail) = match inner.split_once('|') {
        Some((tag, detail)) => (tag.trim(), Some(detail.trim())),
        None => (inner.trim(), None),
    };
    let clean_detail = raw_detail
        .map(sanitize_hint)
        .filter(|hint| !hint.is_empty());
    let tag_key = tone_tag_lookup_key(raw_tag);

    let base_style = configured_meanings
        .iter()
        .find(|(key, _)| key == &tag_key)
        .and_then(|(_, meaning)| format_style_from_meaning(meaning))
        .or_else(|| match tag_key.as_str() {
            "" | "neutral" | "calm" | "平和" => None,
            "warm" | "温和" | "亲切" => Some("请用温和亲切、略带关心的自然口吻回答".to_owned()),
            "cheerful" | "happy" | "轻快" | "愉悦" | "开心" => {
                Some("请用轻快愉悦、略带笑意的自然口吻回答".to_owned())
            }
            "serious" | "沉稳" | "认真" | "严肃" => {
                Some("请用沉稳认真、利落克制的专业口吻回答".to_owned())
            }
            "empathetic" | "gentle" | "安慰" | "安抚" => {
                Some("请用柔和耐心、体谅安抚的口吻回答".to_owned())
            }
            "urgent" | "crisp" | "紧凑" | "干脆" => {
                Some("请用紧凑干脆、突出重点的清晰口吻回答".to_owned())
            }
            "playful" | "humor" | "轻松" | "幽默" => {
                Some("请用轻松俏皮、带点幽默感的口吻回答".to_owned())
            }
            _ => None,
        });

    let instruction = match (base_style, clean_detail) {
        (Some(base), Some(detail)) => format!("{base}，{detail}"),
        (Some(base), None) => base,
        (None, Some(detail)) => detail,
        (None, None) => {
            if matches!(tag_key.as_str(), "" | "neutral" | "calm" | "平和") {
                return None;
            }
            format_style_from_meaning(unwrap_outer_brackets(raw_tag))?
        }
    };

    let clamped: String = instruction.chars().take(MAX_INSTRUCTION_CHARS).collect();
    if clamped.is_empty() {
        return None;
    }
    let tone = if tag_key.is_empty() {
        "custom".to_owned()
    } else {
        tag_key
    };
    Some(VoiceToneDirective {
        tone,
        instruction: clamped,
    })
}

fn sanitize_hint(raw: &str) -> String {
    raw.chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// 提示词泄漏特征：模型若复读给它的内部提示词，这些片段会直接进字幕与 TTS。
/// 正常口语不会出现这些词，命中即视为泄漏。
const PROMPT_LEAK_MARKERS: &[&str] = &[
    "内部编号",
    "handoff-",
    "callId=",
    "请以第一人称",
    "请以你自己的第一人称口吻",
    "不要提及委派",
    "不要提及内部流程",
    "以下是此前语音对话的近况",
    "[语音近况]",
    "（进度播报）",
    "结果摘要：",
];

/// 文本是否混入了给模型的内部提示词痕迹。
#[must_use]
pub(super) fn contains_prompt_leak(text: &str) -> bool {
    PROMPT_LEAK_MARKERS
        .iter()
        .any(|marker| text.contains(marker))
}

/// 逐行剔除含提示词痕迹的内容；未命中时原样返回。
#[must_use]
pub(super) fn scrub_prompt_leak(text: &str) -> String {
    if !contains_prompt_leak(text) {
        return text.to_owned();
    }
    text.split('\n')
        .filter(|line| !contains_prompt_leak(line))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

#[cfg(test)]
#[path = "voice_tone_tests.rs"]
mod tests;
