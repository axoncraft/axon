//! 卡片写入辅助：字段规范化、相对路径生成、ID/URI 分配、目录扫描与 palace 读取。

use std::path::{Path, PathBuf};

use axon_domain::{AxonError, AxonResult, MemoryKind};
use sha2::{Digest, Sha256};

use crate::card::codec::read_card_file;
use crate::card::types::{CARD_BODY_MAX_CHARS, CardDiagnostic, CardWriteDraft, MemoryCard};
use crate::library::CardTableSnapshot;

pub(crate) fn apply_optional_fields_replace(card: &mut MemoryCard, draft: &CardWriteDraft) {
    if let Some(title) = draft.title.as_deref() {
        card.title = title.trim().to_owned();
    }
    if let Some(cue) = draft.trigger_cue.as_deref() {
        card.trigger_cue = cue.trim().to_owned();
    }
    if let Some(anti_pattern) = draft.anti_pattern.as_deref() {
        card.anti_pattern = crate::card::types::normalize_anti_pattern(anti_pattern);
    }
    if !draft.tags.is_empty() {
        card.tags = normalize_tags(draft.tags.clone());
    }
    if let Some(body) = draft.body.as_deref() {
        card.body = body.trim().chars().take(CARD_BODY_MAX_CHARS).collect();
    }
    card.palace_anchor = draft.palace_anchor;
    card.palace_loci = draft
        .palace_loci
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(m) = draft
        .modality
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        card.modality = m.to_ascii_lowercase();
    } else if card.modality.trim().is_empty() {
        card.modality = "text".to_owned();
    }
    card.depends_on = normalize_uri_list(&draft.depends_on);
    card.derived_from = normalize_uri_list(&draft.derived_from);
    card.caused_by = normalize_uri_list(&draft.caused_by);
}

/// 同摘要合并写入时使用：保留旧卡已有的锚点、巡检位置、标签与图谱关系（只做并集追加与布尔 OR）。
pub(crate) fn apply_optional_fields_merge(card: &mut MemoryCard, draft: &CardWriteDraft) {
    if let Some(title) = draft
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        card.title = title.to_owned();
    }
    if let Some(cue) = draft
        .trigger_cue
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        card.trigger_cue = cue.to_owned();
    }
    if let Some(anti_pattern) = draft
        .anti_pattern
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        card.anti_pattern = crate::card::types::normalize_anti_pattern(anti_pattern);
    }
    if !draft.tags.is_empty() {
        let mut combined = card.tags.clone();
        combined.extend(draft.tags.iter().cloned());
        card.tags = normalize_tags(combined);
    }
    if let Some(body) = draft
        .body
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        card.body = body.chars().take(CARD_BODY_MAX_CHARS).collect();
    }
    card.palace_anchor |= draft.palace_anchor;
    merge_string_list(&mut card.palace_loci, &draft.palace_loci);
    if let Some(m) = draft
        .modality
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lower = m.to_ascii_lowercase();
        if lower != "text" || card.modality.trim().is_empty() {
            card.modality = lower;
        }
    } else if card.modality.trim().is_empty() {
        card.modality = "text".to_owned();
    }
    merge_string_list(&mut card.depends_on, &normalize_uri_list(&draft.depends_on));
    merge_string_list(
        &mut card.derived_from,
        &normalize_uri_list(&draft.derived_from),
    );
    merge_string_list(&mut card.caused_by, &normalize_uri_list(&draft.caused_by));
}

fn merge_string_list(target: &mut Vec<String>, incoming: &[String]) {
    for value in incoming {
        let trimmed = value.trim();
        if !trimmed.is_empty() && !target.iter().any(|existing| existing == trimmed) {
            target.push(trimmed.to_owned());
        }
    }
}

pub(crate) fn normalize_uri_list(values: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.starts_with("mem://") && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

pub(crate) fn normalize_library_root(path: &Path) -> PathBuf {
    let cleaned = strip_verbatim_prefix(path);
    if let Ok(resolved) = std::fs::canonicalize(&cleaned) {
        return strip_verbatim_prefix(&resolved);
    }
    let absolute = if cleaned.is_absolute() {
        cleaned
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&cleaned))
            .unwrap_or(cleaned)
    };
    let lexical = lexical_clean_path(&absolute);
    if let Ok(resolved) = std::fs::canonicalize(&lexical) {
        return strip_verbatim_prefix(&resolved);
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = lexical.as_path();
    loop {
        if let Ok(base) = std::fs::canonicalize(cursor) {
            let mut out = strip_verbatim_prefix(&base);
            for part in tail.iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(name) = cursor.file_name() else {
            return lexical;
        };
        tail.push(name.to_os_string());
        match cursor.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => cursor = parent,
            _ => return lexical,
        }
    }
}

fn lexical_clean_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(stripped) = text
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| text.strip_prefix("//?/UNC/"))
    {
        return PathBuf::from(format!(r"\\{stripped}"));
    }
    if let Some(stripped) = text
        .strip_prefix(r"\\?\")
        .or_else(|| text.strip_prefix("//?/"))
    {
        return PathBuf::from(stripped);
    }
    path.to_path_buf()
}

pub(crate) fn validate_draft(draft: &CardWriteDraft) -> AxonResult<()> {
    let summary = draft.summary.trim();
    if summary.is_empty() {
        return Err(AxonError::invalid_input("summary 不能为空"));
    }
    if summary.chars().count() > 2_000 {
        return Err(AxonError::invalid_input("summary 不能超过 2000 字符"));
    }
    let evidence = draft.evidence.trim();
    if evidence.is_empty() {
        return Err(AxonError::invalid_input("evidence 不能为空"));
    }
    if evidence.chars().count() > 20_000 {
        return Err(AxonError::invalid_input("evidence 不能超过 20000 字符"));
    }
    Ok(())
}

/// 当写入未指定标签时，从 `title + summary` 自动提取最多 3 个高信息短词作为默认标签。
pub(crate) fn auto_extract_tags(title: &str, summary: &str) -> Vec<String> {
    let text = format!("{title} {summary}");
    let mut freq: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for tok in crate::index::tokenize::informative_tokens(&text) {
        let len = tok.chars().count();
        if (2..=16).contains(&len) {
            *freq.entry(tok).or_insert(0) += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = freq.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().take(3).map(|(k, _)| k).collect()
}

pub(crate) fn normalize_tags(tags: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tag in tags {
        for piece in tag.split([',', '，', ' ']) {
            let clean = piece.trim().trim_start_matches('#');
            if clean.is_empty() || out.iter().any(|t| t == clean) {
                continue;
            }
            out.push(clean.chars().take(32).collect());
            if out.len() >= 10 {
                return out;
            }
        }
    }
    out
}

pub(crate) fn relative_card_path(kind: MemoryKind, draft: &CardWriteDraft, card_id: u64) -> String {
    let seed = format!("{}:{}", draft.title.as_deref().unwrap_or(""), draft.summary);
    let slug = ascii_slug(draft.title.as_deref().unwrap_or(""), &seed);
    let hash6 = format!("{:06x}", (card_id & 0xFF_FFFF) as u32);
    format!("cards/{}/{slug}-{hash6}.md", kind.as_str())
}

fn ascii_slug(title: &str, fallback_seed: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && slug.len() < 32 {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 32 {
            break;
        }
    }
    let trimmed = slug.trim_end_matches('-');
    if trimmed.len() >= 3 {
        return trimmed.to_owned();
    }
    let digest = Sha256::digest(fallback_seed.as_bytes());
    format!(
        "note-{:08x}",
        u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]])
    )
}

pub(crate) fn allocate_id_and_uri(
    snap: &CardTableSnapshot,
    is_personal: bool,
    draft: &CardWriteDraft,
    namespace_ref: &str,
) -> (String, u64) {
    let seed = format!(
        "{namespace_ref}|{}|{}|{}|{}",
        draft.kind.as_str(),
        draft.summary.trim(),
        crate::now_unix_ms(),
        uuid::Uuid::new_v4()
    );
    for salt in 0..64u32 {
        let digest = Sha256::digest(format!("{seed}|{salt}").as_bytes());
        let raw =
            u64::from_be_bytes(digest[..8].try_into().unwrap_or([0; 8])) & 0x7FFF_FFFF_FFFF_FFFF;
        let card_id = raw.max(1);
        if snap.id_to_path.contains_key(&card_id) {
            continue;
        }
        let hash6 = format!("{:06x}", (card_id & 0xFF_FFFF) as u32);
        let base_slug = ascii_slug(draft.title.as_deref().unwrap_or(""), &draft.summary);
        let uri = if is_personal {
            format!("mem://p/{base_slug}-{hash6}")
        } else {
            let ns8 = namespace_ref
                .trim_start_matches("workspace:")
                .chars()
                .take(8)
                .collect::<String>();
            format!("mem://w/{ns8}/{base_slug}-{hash6}")
        };
        if !snap.uri_to_path.contains_key(&uri) {
            return (uri, card_id);
        }
    }
    let card_id = (crate::now_unix_ms() << 16) | u64::from(uuid::Uuid::new_v4().as_bytes()[0]);
    (format!("mem://p/card-{card_id}"), card_id)
}

pub(crate) fn axon_error_message(error: &AxonError) -> String {
    error.to_string()
}

pub(crate) fn scan_cards_from_paths(
    library_root: &Path,
    mut paths: Vec<PathBuf>,
    snapshot: &mut CardTableSnapshot,
    diagnostics: &mut Vec<CardDiagnostic>,
) {
    use rayon::prelude::*;

    paths.sort();
    let parsed: Vec<_> = paths
        .into_par_iter()
        .map(|path| {
            let res = read_card_file(&path, library_root);
            (path, res)
        })
        .collect();
    for (path, res) in parsed {
        match res {
            Ok((card, status)) => {
                if snapshot.id_to_path.contains_key(&card.card_id)
                    || snapshot.uri_to_path.contains_key(&card.uri)
                {
                    diagnostics.push(CardDiagnostic {
                        relative_path: card.relative_path.clone(),
                        message: "重复的 card_id 或 uri".to_owned(),
                    });
                    continue;
                }
                snapshot.insert_card_shared(path, card, status);
            }
            Err(error) => diagnostics.push(CardDiagnostic {
                relative_path: path
                    .strip_prefix(library_root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/"),
                message: axon_error_message(&error),
            }),
        }
    }
}

/// 读取 `palace/*.md` 常驻文档（按文件名稳定排序，单文件上限 4 KiB）。
#[must_use]
pub fn read_palace_documents(library_root: &Path) -> Vec<String> {
    const PALACE_FILE_MAX_BYTES: usize = 4_096;
    let Ok(entries) = std::fs::read_dir(library_root.join("palace")) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("md") && path.is_file()
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .take(16)
        .filter_map(|file| {
            let text = std::fs::read_to_string(&file).ok()?;
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            if trimmed.len() > PALACE_FILE_MAX_BYTES {
                axon_logger::warning(&format!(
                    "palace 文档超过 4 KiB，已截断: {}",
                    file.display()
                ));
                let mut end = PALACE_FILE_MAX_BYTES;
                while end > 0 && !trimmed.is_char_boundary(end) {
                    end -= 1;
                }
                return Some(trimmed[..end].to_owned());
            }
            Some(trimmed.to_owned())
        })
        .collect()
}
