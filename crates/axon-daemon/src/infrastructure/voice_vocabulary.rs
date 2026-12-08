//! 语音热词表构建：合并用户自定义热词、当前工作区高频术语与内置技术热词。
//!
//! 只做轻量浅层扫描（工作区名、顶层目录、Cargo/Node 清单及 `crates/` / `packages/` 子包名），
//! 严格跳过 `.git` / `target` / `node_modules` 等大目录，绝不阻塞实时语音建连。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 与协议控制帧对齐的热词总数上限。
const MAX_HOT_WORDS: usize = 200;
/// 用户显式热词最短字符数（支持 C、R 等单字母技术词，与配置校验一致）。
const MIN_USER_HOT_WORD_CHARS: usize = 1;
/// 自动扫描术语最短字符数，过滤单字符噪声。
const MIN_AUTO_TERM_CHARS: usize = 2;
/// 单条热词字符上限。
const MAX_HOT_WORD_CHARS: usize = 64;
/// 单次最多从工作区提取的术语条数。
const MAX_WORKSPACE_TERMS: usize = 80;
/// 单文件读取体积上限（防止异常大清单拖慢建连）。
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// 工作区术语缓存有效期。
const WORKSPACE_TERMS_CACHE_TTL: Duration = Duration::from_secs(30);
/// 工作区术语缓存最多保留的工作区条数。
const WORKSPACE_TERMS_CACHE_MAX_ENTRIES: usize = 32;

/// 常见中英混说研发高频词：在工作区术语之后补齐，提升跨语种识别率。
const BUILTIN_DEV_HOT_WORDS: [&str; 18] = [
    "Axon",
    "Cargo",
    "Rust",
    "Tauri",
    "Clippy",
    "Git",
    "MCP",
    "Skill",
    "CLI",
    "API",
    "JSON",
    "TOML",
    "WebSocket",
    "TypeScript",
    "React",
    "Vite",
    "SQLite",
    "Daemon",
];

const IGNORED_DIRS: [&str; 9] = [
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".next",
    ".turbo",
    ".venv",
    "__pycache__",
];

/// 通用目录名不作为高辨识度热词，避免稀释火山 1500B 上下文与纠错词表配额。
const GENERIC_DIR_NAMES: &[&str] = &[
    "docs",
    "doc",
    "scripts",
    "script",
    "tools",
    "tool",
    "crates",
    "packages",
    "apps",
    "app",
    "src",
    "source",
    "tests",
    "test",
    "examples",
    "example",
    "assets",
    "public",
    "static",
    "config",
    "configs",
    "installer",
    "installers",
    "bin",
    "lib",
    "libs",
    "vendor",
    "third_party",
    "tmp",
    "temp",
    "logs",
    "log",
    "data",
    "fixtures",
    "benches",
    "migrations",
    "schemas",
    "templates",
    "locales",
    "i18n",
    "types",
    "utils",
    "helpers",
    "common",
    "shared",
    "internal",
    "pkg",
    "cmd",
    "api",
    "web",
    "mobile",
    "desktop",
    "ui",
    "client",
    "server",
    "backend",
    "frontend",
    "core",
    "out",
    "output",
    "release",
    "debug",
];

fn is_generic_dir_name(name: &str) -> bool {
    GENERIC_DIR_NAMES
        .iter()
        .any(|generic| generic.eq_ignore_ascii_case(name))
}

type WorkspaceTermsCache = Mutex<HashMap<PathBuf, (Instant, Vec<String>)>>;

fn workspace_terms_cache() -> &'static WorkspaceTermsCache {
    static CACHE: OnceLock<WorkspaceTermsCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 按「用户热词 -> 工作区术语 -> 内置高频词」优先级去重合并，输出最多 200 条热词。
pub(super) fn collect_voice_hot_words(
    config_hot_words: &[String],
    workspace_root: Option<&Path>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for word in config_hot_words {
        push_term(
            &mut out,
            &mut seen,
            word,
            MIN_USER_HOT_WORD_CHARS,
            MAX_HOT_WORDS,
        );
    }
    if let Some(root) = workspace_root {
        let workspace_terms = extract_workspace_terms(root);
        for term in workspace_terms {
            push_term(
                &mut out,
                &mut seen,
                &term,
                MIN_AUTO_TERM_CHARS,
                MAX_HOT_WORDS,
            );
        }
    }
    for term in BUILTIN_DEV_HOT_WORDS {
        push_term(
            &mut out,
            &mut seen,
            term,
            MIN_AUTO_TERM_CHARS,
            MAX_HOT_WORDS,
        );
    }
    out
}

fn push_term(
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    raw: &str,
    min_chars: usize,
    limit: usize,
) {
    if out.len() >= limit {
        return;
    }
    let trimmed = raw.trim();
    let char_len = trimmed.chars().count();
    if !(min_chars..=MAX_HOT_WORD_CHARS).contains(&char_len) {
        return;
    }
    if seen.insert(trimmed.to_ascii_lowercase()) {
        out.push(trimmed.to_owned());
    }
}

fn push_auto_term(out: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str, limit: usize) {
    let trimmed = raw.trim();
    if is_generic_dir_name(trimmed) {
        return;
    }
    push_term(out, seen, trimmed, MIN_AUTO_TERM_CHARS, limit);
}

fn extract_workspace_terms(root: &Path) -> Vec<String> {
    let now = Instant::now();
    {
        let cache = workspace_terms_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((cached_at, terms)) = cache.get(root)
            && now.saturating_duration_since(*cached_at) < WORKSPACE_TERMS_CACHE_TTL
        {
            return terms.clone();
        }
    }
    let terms = extract_workspace_terms_uncached(root);
    let mut cache = workspace_terms_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    cache.retain(|_, (ts, _)| now.saturating_duration_since(*ts) < WORKSPACE_TERMS_CACHE_TTL);
    if cache.len() >= WORKSPACE_TERMS_CACHE_MAX_ENTRIES
        && let Some(oldest_key) = cache
            .iter()
            .min_by_key(|(_, (ts, _))| *ts)
            .map(|(k, _)| k.clone())
    {
        cache.remove(&oldest_key);
    }
    cache.insert(root.to_path_buf(), (now, terms.clone()));
    terms
}

fn extract_workspace_terms_uncached(root: &Path) -> Vec<String> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut terms = Vec::new();
    let mut seen = HashSet::new();

    if let Some(name) = root.file_name().and_then(|value| value.to_str()) {
        push_auto_term(&mut terms, &mut seen, name, MAX_WORKSPACE_TERMS);
    }
    extract_cargo_terms(root, &mut terms, &mut seen);
    extract_package_json_terms(root, &mut terms, &mut seen);
    extract_dir_names(root, &mut terms, &mut seen);
    for sub in ["crates", "packages", "apps"] {
        let dir = root.join(sub);
        if dir.is_dir() {
            extract_dir_names(&dir, &mut terms, &mut seen);
        }
    }
    terms
}

fn extract_dir_names(dir: &Path, terms: &mut Vec<String>, seen: &mut HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|ft| ft.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            !name.starts_with('.')
                && !IGNORED_DIRS.contains(&name.as_str())
                && !is_generic_dir_name(name)
        })
        .collect();
    names.sort();
    for name in names {
        push_auto_term(terms, seen, &name, MAX_WORKSPACE_TERMS);
        if terms.len() >= MAX_WORKSPACE_TERMS {
            break;
        }
    }
}

fn read_bounded_utf8(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_MANIFEST_BYTES as u64 {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn extract_cargo_terms(root: &Path, terms: &mut Vec<String>, seen: &mut HashSet<String>) {
    let Some(raw) = read_bounded_utf8(&root.join("Cargo.toml")) else {
        return;
    };
    let mut section = "";
    let mut in_members = false;
    for line in raw.lines() {
        let code = line.split('#').next().unwrap_or("").trim();
        if code.is_empty() {
            continue;
        }
        if code.starts_with('[') && code.ends_with(']') {
            section = code.trim_matches(['[', ']']).trim();
            in_members = false;
            continue;
        }
        if section == "package"
            && let Some((key, val)) = code.split_once('=')
            && key.trim() == "name"
            && let Some(name) = unquote_toml_str(val)
        {
            push_auto_term(terms, seen, name, MAX_WORKSPACE_TERMS);
        }
        if section == "workspace" {
            let chunk = if in_members {
                code
            } else if let Some((key, val)) = code.split_once('=')
                && key.trim() == "members"
            {
                in_members = true;
                val.trim()
            } else {
                continue;
            };
            extract_quoted_member_leaves(chunk, terms, seen);
            if chunk.contains(']') {
                in_members = false;
            }
        }
    }
}

fn unquote_toml_str(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|rest| rest.strip_suffix('\''))
        })
}

fn extract_quoted_member_leaves(chunk: &str, terms: &mut Vec<String>, seen: &mut HashSet<String>) {
    let mut rest = chunk;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('"') else {
            break;
        };
        let member_path = &after[..end];
        if let Some(leaf) = member_path.rsplit(['/', '\\']).next()
            && !leaf.contains('*')
        {
            push_auto_term(terms, seen, leaf, MAX_WORKSPACE_TERMS);
        }
        rest = &after[end + 1..];
    }
}

fn extract_package_json_terms(root: &Path, terms: &mut Vec<String>, seen: &mut HashSet<String>) {
    let Some(raw) = read_bounded_utf8(&root.join("package.json")) else {
        return;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    if let Some(name) = parsed.get("name").and_then(serde_json::Value::as_str) {
        let stripped = name.strip_prefix('@').unwrap_or(name);
        for part in stripped.split('/') {
            push_auto_term(terms, seen, part, MAX_WORKSPACE_TERMS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::collect_voice_hot_words;

    #[test]
    fn collects_user_workspace_and_builtin_terms_with_dedup_and_ignore() {
        let temp = tempfile::tempdir().expect("创建临时目录");
        let root = temp.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/axon-voice\", \"crates/axon-daemon\"]\n[package]\nname = \"axon-code\"\n",
        )
        .unwrap();
        std::fs::write(root.join("package.json"), r#"{"name":"@axon/ui-core"}"#).unwrap();
        std::fs::create_dir_all(root.join("crates/axon-custom")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        std::fs::create_dir_all(root.join("tools")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(root.join(".git/objects")).unwrap();

        let words = collect_voice_hot_words(
            &[
                "Axon".to_owned(),
                "知微".to_owned(),
                "C".to_owned(),
                "x".repeat(65),
            ],
            Some(root),
        );

        assert_eq!(words[0], "Axon", "用户热词保持最前且保留原始大小写");
        assert_eq!(words[1], "知微");
        assert_eq!(words[2], "C", "单字符用户热词应保留，与配置校验口径一致");
        assert!(words.contains(&"axon-voice".to_owned()));
        assert!(words.contains(&"axon-custom".to_owned()));
        assert!(words.contains(&"ui-core".to_owned()));
        assert!(words.contains(&"Tauri".to_owned()));
        for ignored in [
            "target",
            "node_modules",
            ".git",
            "docs",
            "scripts",
            "tools",
            "crates",
            "src",
        ] {
            assert!(
                !words.contains(&ignored.to_owned()),
                "通用或忽略目录不应挤占热词配额：{ignored}"
            );
        }
        assert!(
            !words.iter().any(|w| w.chars().count() > 64),
            "超长热词必须被过滤"
        );
        assert_eq!(
            words
                .iter()
                .filter(|item| item.eq_ignore_ascii_case("axon"))
                .count(),
            1,
            "大小写无关去重"
        );
    }

    #[test]
    fn enforces_200_hot_word_limit() {
        let custom: Vec<String> = (0..250).map(|idx| format!("term-{idx:03}")).collect();
        let words = collect_voice_hot_words(&custom, None);
        assert_eq!(words.len(), 200);
        assert_eq!(words[0], "term-000");
        assert_eq!(words[199], "term-199");
    }
}
