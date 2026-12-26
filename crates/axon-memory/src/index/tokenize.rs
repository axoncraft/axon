//! CJK bigram + ASCII 词元分词（纯函数实现）。

use std::collections::HashSet;

/// 把文本切成检索词元：英文/数字整词（小写，保留 snake_case 整词并切分 `_` 与 CamelCase 子词）+ CJK 单字与相邻二元组。
#[must_use]
pub fn tokenize_text(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii = String::new();
    let mut prev_cjk: Option<char> = None;

    for ch in text.chars() {
        if (ch.is_alphanumeric() || ch == '_') && !is_cjk(ch) {
            ascii.push(ch);
            prev_cjk = None;
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii, &mut tokens);
            if let Some(prev) = prev_cjk {
                tokens.push(format!("{prev}{ch}"));
            }
            if !is_cjk_stopword(ch) {
                tokens.push(ch.to_string());
            }
            prev_cjk = Some(ch);
        } else {
            flush_ascii(&mut ascii, &mut tokens);
            prev_cjk = None;
        }
    }
    flush_ascii(&mut ascii, &mut tokens);
    tokens
}

fn flush_ascii(buf: &mut String, out: &mut Vec<String>) {
    if buf.is_empty() {
        return;
    }
    let raw = std::mem::take(buf);
    let trimmed = raw.trim_matches('_');
    if trimmed.is_empty() {
        return;
    }
    let lower = trimmed.to_lowercase();
    if lower.len() >= 2 && !is_ascii_stopword(&lower) {
        out.push(lower.clone());
    }
    // 拆分 snake_case / CamelCase 子词，避免查询部分标识符时漏召回。
    for part in trimmed.split('_') {
        if part.is_empty() {
            continue;
        }
        let pl = part.to_lowercase();
        if pl.len() >= 2 && pl != lower && !is_ascii_stopword(&pl) {
            out.push(pl.clone());
        }
        let mut sub = String::new();
        let chars: Vec<char> = part.chars().collect();
        for i in 0..chars.len() {
            let ch = chars[i];
            let prev_lower = i > 0 && chars[i - 1].is_ascii_lowercase();
            let next_lower = i + 1 < chars.len() && chars[i + 1].is_ascii_lowercase();
            if i > 0 && ch.is_ascii_uppercase() && (prev_lower || next_lower) && !sub.is_empty() {
                if sub.len() >= 2 && sub != pl && sub != lower && !is_ascii_stopword(&sub) {
                    out.push(sub.clone());
                }
                sub.clear();
            }
            sub.extend(ch.to_lowercase());
        }
        if sub.len() >= 2 && sub != pl && sub != lower && !is_ascii_stopword(&sub) {
            out.push(sub);
        }
    }
}

/// 查询意图枚举（用于召回破平亲和度微调，不压制跨类型命中）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryIntent {
    /// 故障排查/报错修复。
    DebugFix,
    /// 步骤流程/部署发布。
    Procedure,
    /// 个人偏好/规范红线。
    Preference,
    /// 通用查询。
    General,
}

/// 轻量零分配查询意图识别。
#[must_use]
pub fn detect_query_intent(query: &str) -> QueryIntent {
    let lower = query.to_ascii_lowercase();
    if [
        "报错", "失败", "异常", "超时", "崩溃", "error", "panic", "failed", "timeout", "crash",
        "bug", "500", "403",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return QueryIntent::DebugFix;
    }
    if [
        "步骤", "流程", "部署", "发布", "构建", "如何", "怎么", "deploy", "release", "build",
        "setup",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return QueryIntent::Procedure;
    }
    if [
        "偏好", "风格", "习惯", "不要", "禁止", "规则", "prefer", "avoid", "rule", "never",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return QueryIntent::Preference;
    }
    QueryIntent::General
}

/// 仅提取高信息量词元（字符数 >= 2，已剔除中英文停用词）。
#[must_use]
pub fn informative_tokens(text: &str) -> Vec<String> {
    tokenize_text(text)
        .into_iter()
        .filter(|tok| tok.chars().count() >= 2)
        .collect()
}

/// 提纯自动召回查询焦点：剥离代码块体、堆栈帧与超长十六进制/base64 噪声，裁剪到 600 字符。
#[must_use]
pub fn extract_query_focus(raw_prompt: &str) -> String {
    let trimmed = raw_prompt.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out_lines: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut fence_kept = false;
    for line in trimmed.lines() {
        let lt = line.trim();
        if lt.starts_with("```") {
            in_fence = !in_fence;
            if in_fence {
                fence_kept = false;
            }
            continue;
        }
        if in_fence {
            if !fence_kept && is_error_hint_line(lt) {
                out_lines.push(lt.chars().take(120).collect());
                fence_kept = true;
            }
            continue;
        }
        if is_noise_stack_line(lt) {
            continue;
        }
        let cleaned = strip_long_encoded_tokens(lt);
        if !cleaned.is_empty() {
            out_lines.push(cleaned);
        }
    }
    let joined = out_lines.join(" ");
    let joined = joined.trim();
    if joined.is_empty() {
        return trimmed.chars().take(600).collect();
    }
    let total_chars = joined.chars().count();
    if total_chars <= 600 {
        return joined.to_owned();
    }
    let head: String = joined.chars().take(400).collect();
    let tail: String = joined
        .chars()
        .rev()
        .take(200)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head} {tail}")
}

fn is_error_hint_line(line: &str) -> bool {
    if line.is_empty() || line.len() > 240 {
        return false;
    }
    let lower = line.to_ascii_lowercase();
    ["error", "panic", "failed", "exception", "errno", "denied"]
        .iter()
        .any(|kw| lower.contains(kw))
}

fn is_noise_stack_line(line: &str) -> bool {
    if line.is_empty() {
        return true;
    }
    if line.starts_with("Traceback (most recent call last)")
        || line.starts_with("at ") && line.contains('(') && line.contains(':')
    {
        return true;
    }
    if let Some((idx, rest)) = line.split_once(':')
        && idx.trim().chars().all(|c| c.is_ascii_digit())
        && rest.trim_start().starts_with("0x")
    {
        return true;
    }
    false
}

fn strip_long_encoded_tokens(line: &str) -> String {
    let mut kept = Vec::new();
    for word in line.split_whitespace() {
        if word.starts_with("data:") && word.len() > 32 {
            continue;
        }
        if word.len() >= 40
            && word
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
        {
            continue;
        }
        kept.push(word);
    }
    kept.join(" ")
}

/// 判断英文词元是否属于高频功能停用词（保留所有常见技术短词与数字端口）。
#[must_use]
pub fn is_ascii_stopword(word: &str) -> bool {
    matches!(
        word,
        "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "are"
            | "was"
            | "were"
            | "have"
            | "has"
            | "had"
            | "not"
            | "but"
            | "you"
            | "your"
            | "can"
            | "will"
            | "just"
            | "into"
            | "onto"
            | "about"
            | "then"
            | "than"
            | "also"
            | "been"
            | "being"
            | "there"
            | "their"
            | "they"
            | "them"
            | "what"
            | "when"
            | "where"
            | "which"
            | "while"
            | "should"
            | "would"
            | "could"
            | "please"
            | "need"
            | "want"
            | "make"
            | "use"
            | "using"
            | "used"
            | "how"
            | "why"
            | "who"
            | "all"
            | "any"
            | "some"
            | "more"
            | "most"
            | "other"
            | "such"
            | "only"
            | "very"
            | "too"
            | "here"
            | "now"
            | "out"
            | "off"
            | "over"
            | "under"
            | "again"
            | "once"
            | "each"
            | "both"
            | "few"
            | "same"
            | "own"
            | "does"
            | "did"
            | "doing"
            | "done"
            | "get"
            | "got"
            | "set"
            | "put"
            | "let"
            | "may"
            | "might"
            | "must"
            | "shall"
    )
}

/// 去重词元集合。
#[must_use]
pub fn unique_tokens(text: &str) -> HashSet<String> {
    tokenize_text(text).into_iter().collect()
}

/// 判断字符是否属于 CJK 高频功能停用单字（仍参与 bigram，但不作为独立 unigram 计分）。
#[must_use]
pub const fn is_cjk_stopword(ch: char) -> bool {
    matches!(
        ch,
        '的' | '了'
            | '在'
            | '是'
            | '我'
            | '你'
            | '他'
            | '她'
            | '它'
            | '们'
            | '有'
            | '和'
            | '与'
            | '中'
            | '时'
            | '将'
            | '把'
            | '被'
            | '对'
            | '这'
            | '那'
            | '一'
            | '个'
            | '为'
            | '以'
            | '到'
            | '从'
            | '就'
            | '也'
            | '都'
            | '而'
            | '及'
            | '或'
            | '但'
            | '并'
            | '很'
            | '更'
            | '最'
            | '要'
            | '会'
            | '可'
            | '能'
            | '吗'
            | '呢'
            | '吧'
            | '啊'
            | '哦'
            | '呀'
            | '哈'
            | '嗯'
            | '让'
            | '给'
            | '做'
            | '看'
            | '说'
            | '去'
            | '来'
            | '下'
            | '上'
            | '不'
            | '没'
            | '再'
            | '还'
            | '只'
            | '先'
            | '后'
    )
}

/// 判断字符是否属于 CJK 统一表意文字区间。
#[must_use]
pub const fn is_cjk(ch: char) -> bool {
    matches!(
        ch,
        '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{2a6df}'
            | '\u{2a700}'..='\u{2b73f}'
            | '\u{2b740}'..='\u{2b81f}'
            | '\u{2b820}'..='\u{2ceaf}'
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn cjk_and_ascii_tokens_are_extracted() {
        let tokens = super::tokenize_text("GitHub 推送失败 SSH 443 端口");
        assert!(tokens.contains(&"github".to_owned()));
        assert!(tokens.contains(&"ssh".to_owned()));
        assert!(tokens.contains(&"443".to_owned()));
        assert!(tokens.contains(&"推送".to_owned()));
        assert!(tokens.contains(&"失败".to_owned()));
    }
}
