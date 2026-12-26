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
    if lower.len() >= 2 {
        out.push(lower.clone());
    }
    // 拆分 snake_case / CamelCase 子词，避免查询部分标识符时漏召回。
    for part in trimmed.split('_') {
        if part.is_empty() {
            continue;
        }
        let pl = part.to_lowercase();
        if pl.len() >= 2 && pl != lower {
            out.push(pl.clone());
        }
        let mut sub = String::new();
        let chars: Vec<char> = part.chars().collect();
        for i in 0..chars.len() {
            let ch = chars[i];
            let prev_lower = i > 0 && chars[i - 1].is_ascii_lowercase();
            let next_lower = i + 1 < chars.len() && chars[i + 1].is_ascii_lowercase();
            if i > 0 && ch.is_ascii_uppercase() && (prev_lower || next_lower) && !sub.is_empty() {
                if sub.len() >= 2 && sub != pl && sub != lower {
                    out.push(sub.clone());
                }
                sub.clear();
            }
            sub.extend(ch.to_lowercase());
        }
        if sub.len() >= 2 && sub != pl && sub != lower {
            out.push(sub);
        }
    }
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
