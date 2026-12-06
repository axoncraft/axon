//! 语音前脑情绪/语气头流式解析与 TTS 风格指令映射。
//!
//! 前脑可在回复最开头输出可选的 `[tone:标签]` 或 `[tone:标签|简短语气说明]`。
//! 本模块在流式增量阶段尽早识别并剥离该头部（绝不透出到聊天气泡、转录或 TTS 朗读正文），
//! 并将其映射为云端流式 TTS（火山 `context_texts` / 百炼 `instruction`）可理解的自然语言风格指令。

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
}

impl StreamingToneParser {
    pub(super) fn new() -> Self {
        Self {
            buffer: String::new(),
            resolved: false,
            directive: None,
            skip_leading_ws: false,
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

        let (prefix, close_char) = if trimmed.starts_with('[') {
            ("[tone:", ']')
        } else if trimmed.starts_with('【') {
            ("【tone:", '】')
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
        let Some(close_rel) = body_and_rest.find(close_char) else {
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
        let directive = parse_directive_inner(inner);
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
    let mut parser = StreamingToneParser::new();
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
}

impl Default for SpeechMarkerFilter {
    fn default() -> Self {
        Self {
            at_line_start: true,
            pending: String::new(),
            pending_tag: false,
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
        self.at_line_start = false;
        std::mem::take(&mut self.pending)
    }

    fn push_char(&mut self, ch: char, out: &mut String) {
        if self.pending_tag {
            self.pending.push(ch);
            if ch == ']' {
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
            if ch == '\n' || self.pending.len() > 64 {
                out.push_str(&self.pending);
                self.pending.clear();
                self.pending_tag = false;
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

fn bracket_tag_after_leading_ws(input: &str) -> Option<&str> {
    let trimmed = input.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
    let rest = trimmed.strip_prefix('[')?;
    let close = rest.find(']')?;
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

fn parse_directive_inner(inner: &str) -> Option<VoiceToneDirective> {
    let (raw_tag, raw_detail) = match inner.split_once('|') {
        Some((tag, detail)) => (tag.trim(), Some(detail.trim())),
        None => (inner.trim(), None),
    };
    let clean_detail = raw_detail
        .map(sanitize_hint)
        .filter(|hint| !hint.is_empty());
    let tag_lower = raw_tag.to_ascii_lowercase();
    let preset = match tag_lower.as_str() {
        "" | "neutral" | "calm" | "平和" => None,
        "warm" | "温和" | "亲切" => Some("请用温和亲切、略带关心的自然口吻回答"),
        "cheerful" | "happy" | "轻快" | "愉悦" | "开心" => {
            Some("请用轻快愉悦、略带笑意的自然口吻回答")
        }
        "serious" | "沉稳" | "认真" | "严肃" => Some("请用沉稳认真、利落克制的专业口吻回答"),
        "empathetic" | "gentle" | "安慰" | "安抚" => Some("请用柔和耐心、体谅安抚的口吻回答"),
        "urgent" | "crisp" | "紧凑" | "干脆" => Some("请用紧凑干脆、突出重点的清晰口吻回答"),
        "playful" | "humor" | "轻松" | "幽默" => Some("请用轻松俏皮、带点幽默感的口吻回答"),
        _ => None,
    };

    let instruction = match (preset, clean_detail) {
        (Some(base), Some(detail)) => format!("{base}，{detail}"),
        (Some(base), None) => base.to_owned(),
        (None, Some(detail)) => detail,
        (None, None) => {
            let clean_tag = sanitize_hint(raw_tag);
            if clean_tag.is_empty() || matches!(tag_lower.as_str(), "neutral" | "calm" | "平和") {
                return None;
            }
            format!("请用{clean_tag}的口吻回答")
        }
    };

    let clamped: String = instruction.chars().take(MAX_INSTRUCTION_CHARS).collect();
    if clamped.is_empty() {
        return None;
    }
    let tone = if tag_lower.is_empty() {
        "custom".to_owned()
    } else {
        tag_lower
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

#[cfg(test)]
mod tests {
    use super::{
        SpeechMarkerFilter, StreamingToneParser, speech_text_from_reply, strip_protocol_markers,
        strip_tone_header,
    };

    #[test]
    fn speech_text_strips_text_tag_with_bom_and_fullwidth_whitespace() {
        let reply =
            "\u{feff}\u{3000}[TEXT]\u{3000}我看看高德天气的接口怎么调。\n[voice] 这条不是播报行。";
        assert_eq!(
            speech_text_from_reply(reply),
            "我看看高德天气的接口怎么调。"
        );
        assert_eq!(
            strip_protocol_markers("\u{feff}\u{3000}[voice]\u{3000}看下天气。"),
            "看下天气。"
        );

        let mut filter = SpeechMarkerFilter::new();
        let mut streamed = filter.push("\u{feff}\u{3000}[te");
        streamed.push_str(&filter.push("xt]\u{3000}看下天气。"));
        assert_eq!(streamed, "看下天气。");
    }

    #[test]
    fn split_token_tone_header_is_stripped_and_mapped() {
        let mut parser = StreamingToneParser::new();
        let mut resolved_seen = Vec::new();
        let mut out = String::new();
        for piece in ["[to", "ne:cheer", "ful|语速稍", "快]  \n", "太好", "了！"] {
            let (dir, clean) = parser.push(piece);
            if let Some(val) = dir {
                resolved_seen.push(val);
            }
            out.push_str(&clean);
        }
        out.push_str(&parser.finish());

        assert_eq!(resolved_seen.len(), 1);
        let directive = resolved_seen[0].as_ref().expect("应解析出愉悦语气");
        assert_eq!(directive.tone, "cheerful");
        assert!(directive.instruction.contains("轻快愉悦"));
        assert!(directive.instruction.contains("语速稍快"));
        assert_eq!(out, "太好了！");
    }

    #[test]
    fn fullwidth_brackets_and_neutral_tag_work_cleanly() {
        let (d_warm, clean_warm) = strip_tone_header("【TONE:warm】\n先生好，我在。");
        let warm = d_warm.expect("全角括号应识别");
        assert_eq!(warm.tone, "warm");
        assert!(warm.instruction.contains("温和亲切"));
        assert_eq!(clean_warm, "先生好，我在。");

        let (d_neutral, clean_neutral) = strip_tone_header("[tone:neutral] 收到，马上办。");
        assert!(d_neutral.is_none(), "neutral 且无补充说明不额外下发条件");
        assert_eq!(clean_neutral, "收到，马上办。");
    }

    #[test]
    fn non_tone_bracket_and_plain_text_flush_immediately() {
        let mut parser = StreamingToneParser::new();
        let (d1, c1) = parser.push("[注意]");
        assert_eq!(d1, Some(None));
        assert_eq!(c1, "[注意]");
        let (d2, c2) = parser.push("这里有风险");
        assert!(d2.is_none());
        assert_eq!(c2, "这里有风险");

        let mut plain = StreamingToneParser::new();
        let (dp, cp) = plain.push("普通开场");
        assert_eq!(dp, Some(None));
        assert_eq!(cp, "普通开场");
    }

    #[test]
    fn truncated_prefix_is_not_lost_on_finish() {
        let mut parser = StreamingToneParser::new();
        let (d, c) = parser.push("[to");
        assert!(d.is_none());
        assert!(c.is_empty());
        assert_eq!(parser.finish(), "[to");
    }

    #[test]
    fn newline_or_oversized_header_falls_back_to_plain_text() {
        let mut parser = StreamingToneParser::new();
        let (d, c) = parser.push("[tone:warm\n还是普通文本");
        assert_eq!(d, Some(None));
        assert_eq!(c, "[tone:warm\n还是普通文本");
    }

    #[test]
    fn strip_tone_header_handles_long_multibyte_body() {
        let reply = "[tone:empathetic]调一天没出来，那种越使劲越打滑的感觉我最清楚，不是你不会，是这坑本身黏人。先吃点东西、走两圈，回来我们从最小可复现那一步重新切，别硬扛。";
        assert!(reply.len() > 200, "回归样本必须覆盖旧 192 字节阈值之上");
        let (directive, clean) = strip_tone_header(reply);
        let directive = directive.expect("长正文开头的语气头必须仍被识别");
        assert_eq!(directive.tone, "empathetic");
        assert!(directive.instruction.contains("柔和耐心"));
        assert!(!clean.contains("[tone:"));
        assert!(clean.starts_with("调一天没出来"));
    }

    #[test]
    fn single_chunk_long_delta_strips_tone_header() {
        let mut parser = StreamingToneParser::new();
        let long_delta = format!(
            "[tone:cheerful|语速轻快] 太好了！{}",
            "这问题终于查清并稳稳修住了，后面就能顺顺当当推进啦。".repeat(4)
        );
        assert!(long_delta.len() > 250);
        let (resolved, mut out) = parser.push(&long_delta);
        out.push_str(&parser.finish());

        let directive = resolved
            .flatten()
            .expect("单包长增量也必须完整识别语气指令");
        assert_eq!(directive.tone, "cheerful");
        assert!(directive.instruction.contains("语速轻快"));
        assert!(!out.contains("[tone:"));
        assert!(out.starts_with("太好了！"));
    }

    #[test]
    fn bom_and_fullwidth_space_before_tone_header_are_stripped() {
        let (directive, clean) = strip_tone_header("\u{feff}\u{3000}[tone:warm] 你好，先生。");
        let directive = directive.expect("BOM 与全角空白前缀不得干扰语气头解析");
        assert_eq!(directive.tone, "warm");
        assert_eq!(clean, "你好，先生。");
    }
}
