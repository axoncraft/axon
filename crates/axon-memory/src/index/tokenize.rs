//! CJK bigram + ASCII 词元分词（纯函数实现）。

use std::collections::HashSet;

/// 把文本切成检索词元：英文/数字整词（小写）+ CJK 单字与相邻二元组。
#[must_use]
pub fn tokenize_text(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii = String::new();
    let mut prev_cjk: Option<char> = None;

    for ch in text.chars() {
        if ch.is_alphanumeric() && !is_cjk(ch) {
            ascii.extend(ch.to_lowercase());
            prev_cjk = None;
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii, &mut tokens);
            if let Some(prev) = prev_cjk {
                tokens.push(format!("{prev}{ch}"));
            }
            tokens.push(ch.to_string());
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
    if buf.len() >= 2 {
        out.push(std::mem::take(buf));
    } else {
        buf.clear();
    }
}

/// 去重词元集合。
#[must_use]
pub fn unique_tokens(text: &str) -> HashSet<String> {
    tokenize_text(text).into_iter().collect()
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
