//! 写入前确定性密钥/凭据扫描器（单一真相源）：防止明文密钥落盘到可 Git 同步的 `.md` 卡片。

/// 检查文本中是否包含常见真实密钥、令牌或私钥特征。
#[must_use]
pub fn contains_secret_material(text: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    if text.contains("PRIVATE KEY-----") {
        return true;
    }
    for prefix in [
        "sk-", "ghp_", "gho_", "ghu_", "ghs_", "xoxb-", "xoxp-", "xoxa-", "AKIA",
    ] {
        if has_token_with_prefix(text, prefix, 16) {
            return true;
        }
    }
    has_kv_secret(text)
}

fn has_token_with_prefix(text: &str, prefix: &str, min_tail_len: usize) -> bool {
    let mut rest = text;
    while let Some(idx) = rest.find(prefix) {
        let after = &rest[idx + prefix.len()..];
        let tail_len = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
            .count();
        if tail_len >= min_tail_len {
            return true;
        }
        rest = &rest[idx + prefix.len()..];
    }
    false
}

fn has_kv_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    for key in ["api_key", "apikey", "api_token", "secret", "password"] {
        let mut rest = lower.as_str();
        while let Some(idx) = rest.find(key) {
            let after = rest[idx + key.len()..].trim_start();
            let after = if let Some(v) = after.strip_prefix('=').or_else(|| after.strip_prefix(':'))
            {
                v.trim_start()
            } else {
                rest = &rest[idx + key.len()..];
                continue;
            };
            let after = after.trim_start_matches(['"', '\'']);
            let val_len = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                .count();
            if val_len >= 16 {
                return true;
            }
            rest = &rest[idx + key.len()..];
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_api_keys_private_keys_and_passwords() {
        let sk_sample = format!("key={}{}", "sk-", "1234567890abcdefghij");
        let ghp_sample = format!("{}{}", "ghp_", "1234567890abcdefghij");
        let pem_sample = format!("-----{} {}-----", "BEGIN RSA", "PRIVATE KEY");
        let pwd_sample = format!("{} = {}", "password", "supersecretvalue1234");
        assert!(contains_secret_material(&sk_sample));
        assert!(contains_secret_material(&ghp_sample));
        assert!(contains_secret_material(&pem_sample));
        assert!(contains_secret_material(&pwd_sample));
        assert!(!contains_secret_material(
            "常规构建命令 cargo test -p axon-memory"
        ));
        assert!(!contains_secret_material("环境变量 OPENAI_API_KEY"));
    }
}
