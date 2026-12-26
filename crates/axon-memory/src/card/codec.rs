//! Markdown 卡片 frontmatter 与正文的确定性解析和序列化。

use std::path::{Path, PathBuf};

use super::types::{
    CARD_FILE_MAX_BYTES, CARD_FRONTMATTER_MAX_BYTES, CardEmbeddingStatus, CardFrontmatter,
    MemoryCard, origin_from_code,
};
use axon_domain::{AxonError, AxonResult, MemoryKind};

/// 把 `.md` 全文解析为 `MemoryCard`。
///
/// 严格约定：去 BOM、统一 LF、首行精确 `---`、后续第一个顶格 `---` 为闭合行。
pub fn parse_card_markdown(
    raw: &str,
    library_root: &Path,
    relative_path: &str,
) -> AxonResult<(MemoryCard, CardEmbeddingStatus)> {
    if raw.len() > CARD_FILE_MAX_BYTES {
        return Err(AxonError::memory_persistence(format!(
            "卡片文件超过 512 KiB 上限：{relative_path}"
        )));
    }
    let stripped = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let normalized: std::borrow::Cow<'_, str> = if stripped.contains("\r\n") {
        std::borrow::Cow::Owned(stripped.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(stripped)
    };
    let mut lines = normalized.split('\n');
    if lines.next() != Some("---") {
        return Err(AxonError::memory_persistence(format!(
            "卡片缺少顶格 frontmatter 起始行 ---：{relative_path}"
        )));
    }
    let mut fm_bytes = 0usize;
    let mut rest_start_offset = 0usize;
    let mut offset = 4usize; // "---\n"
    let mut closed = false;
    for line in lines {
        fm_bytes += line.len() + 1;
        if fm_bytes > CARD_FRONTMATTER_MAX_BYTES {
            return Err(AxonError::memory_persistence(format!(
                "卡片 frontmatter 超过 64 KiB 上限：{relative_path}"
            )));
        }
        if line == "---" {
            rest_start_offset = (offset + 4).min(normalized.len());
            closed = true;
            break;
        }
        offset += line.len() + 1;
    }
    if !closed {
        return Err(AxonError::memory_persistence(format!(
            "卡片 frontmatter 未闭合：{relative_path}"
        )));
    }
    let yaml_text = &normalized[4..offset];
    let fm: CardFrontmatter = serde_saphyr::from_str(yaml_text).map_err(|error| {
        AxonError::memory_persistence(format!("frontmatter YAML 非法 ({relative_path}): {error}"))
    })?;
    let card_id = parse_positive_u64(&fm.card_id, "card_id")?;
    let kind = MemoryKind::from_code(fm.kind.trim())
        .ok_or_else(|| AxonError::memory_persistence(format!("非法 memory kind: {}", fm.kind)))?;
    validate_card_fields(
        &fm,
        card_id,
        kind,
        &rest_start_offset,
        &normalized,
        relative_path,
    )?;

    let body_full = normalized[rest_start_offset..]
        .trim_matches('\n')
        .to_owned();
    let (evidence, rest_body) = split_evidence_body(&body_full);
    let embedding_status = parse_embedding_marker(&normalized);

    let workspace_root = fm
        .workspace_root
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);

    let card = MemoryCard {
        card_id,
        uri: fm.uri.trim().to_owned(),
        title: fm.title.trim().to_owned(),
        summary: fm.summary.trim().to_owned(),
        trigger_cue: fm.trigger_cue.trim().to_owned(),
        anti_pattern: fm.anti_pattern.trim().to_owned(),
        kind,
        tags: fm
            .tags
            .into_iter()
            .map(|tag| tag.trim().to_owned())
            .filter(|tag| !tag.is_empty())
            .collect(),
        archived: fm.archived,
        palace_anchor: fm.palace_anchor,
        palace_loci: fm
            .palace_loci
            .into_iter()
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect(),
        modality: {
            let m = fm.modality.trim().to_ascii_lowercase();
            if m.is_empty() { "text".to_owned() } else { m }
        },
        depends_on: fm.depends_on,
        derived_from: fm.derived_from,
        caused_by: fm.caused_by,
        confidence_bp: fm.confidence_bp.min(10_000),
        importance_bp: fm.importance_bp.min(10_000),
        supersedes: fm.supersedes,
        superseded_by: fm.superseded_by.filter(|value| !value.trim().is_empty()),
        namespace_ref: fm.namespace_ref.trim().to_owned(),
        workspace_root,
        user_ref: fm.user_ref.filter(|value| !value.trim().is_empty()),
        source_origin: origin_from_code(&fm.source_origin, kind),
        source_session: fm.source_session.filter(|value| !value.trim().is_empty()),
        created_at_ms: fm.created_at_ms,
        updated_at_ms: fm.updated_at_ms,
        evidence,
        body: extract_supplement_body(&rest_body),
        library_root: library_root.to_path_buf(),
        relative_path: relative_path.replace('\\', "/"),
    };
    Ok((card, embedding_status))
}

fn validate_card_fields(
    fm: &CardFrontmatter,
    card_id: u64,
    kind: MemoryKind,
    rest_offset: &usize,
    normalized: &str,
    rel: &str,
) -> AxonResult<()> {
    let _ = card_id;
    if !fm.uri.trim().starts_with("mem://") {
        return Err(AxonError::memory_persistence(format!(
            "uri 必须以 mem:// 开头 ({rel})"
        )));
    }
    if fm.summary.trim().is_empty() {
        return Err(AxonError::memory_persistence(format!(
            "summary 不能为空 ({rel})"
        )));
    }
    if *rest_offset > normalized.len() || !normalized.is_char_boundary(*rest_offset) {
        return Err(AxonError::memory_persistence(format!(
            "frontmatter 边界越界 ({rel})"
        )));
    }
    if matches!(kind, MemoryKind::Profile | MemoryKind::Preference)
        && fm
            .workspace_root
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    {
        return Err(AxonError::memory_persistence(format!(
            "个人记忆不能携带 workspace_root ({rel})"
        )));
    }
    Ok(())
}

fn parse_positive_u64(value: &str, field: &str) -> AxonResult<u64> {
    let parsed = value
        .trim()
        .parse::<u64>()
        .map_err(|_| AxonError::memory_persistence(format!("{field} 必须是正整数")))?;
    if parsed == 0 {
        return Err(AxonError::memory_persistence(format!("{field} 不能为 0")));
    }
    Ok(parsed)
}

fn split_evidence_body(text: &str) -> (String, String) {
    let mut evidence = String::new();
    let mut rest_lines = Vec::new();
    let mut in_evidence = false;
    for line in text.lines() {
        let heading = line.trim_end();
        if heading == "## 证据" || heading.eq_ignore_ascii_case("## Evidence") {
            in_evidence = true;
            continue;
        }
        if in_evidence && line.starts_with("## ") {
            in_evidence = false;
        }
        if in_evidence {
            evidence.push_str(line);
            evidence.push('\n');
        } else {
            rest_lines.push(line);
        }
    }
    (
        evidence.trim().to_owned(),
        rest_lines.join("\n").trim_matches('\n').to_owned(),
    )
}

fn extract_supplement_body(body: &str) -> String {
    let mut lines: Vec<&str> = body.lines().collect();
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    if lines
        .first()
        .is_some_and(|line| line.trim().starts_with("<!--"))
    {
        lines.remove(0);
        while lines.first().is_some_and(|line| line.trim().is_empty()) {
            lines.remove(0);
        }
    }
    if lines.first().is_some_and(|line| line.starts_with("# ")) {
        lines.remove(0);
        while lines.first().is_some_and(|line| line.trim().is_empty()) {
            lines.remove(0);
        }
    }
    // 跳过序列化器写出的首段 summary 行（位于 `# title` 后、第一个 `## ` 标题前）。
    if lines
        .first()
        .is_some_and(|line| !line.trim().is_empty() && !line.starts_with("## "))
    {
        lines.remove(0);
    }
    let mut kept = Vec::new();
    let mut in_known_other = false;
    for line in lines {
        let heading = line.trim_end();
        if heading.starts_with("## ") {
            if heading == "## 补充正文"
                || heading == "## 正文"
                || heading.eq_ignore_ascii_case("## Body")
            {
                in_known_other = false;
                continue;
            }
            if heading == "## 触发场景"
                || heading == "## 反模式"
                || heading.eq_ignore_ascii_case("## Anti-Pattern")
                || heading == "## 证据"
                || heading.eq_ignore_ascii_case("## Evidence")
            {
                in_known_other = true;
                continue;
            }
            // 保留自定义 `## ` 段落不丢弃。
            in_known_other = false;
            kept.push(line);
            continue;
        }
        // 保留外部编辑器手写的无标题追加段落与补充正文段落。
        if !in_known_other {
            kept.push(line);
        }
    }
    kept.join("\n").trim().to_owned()
}

fn parse_embedding_marker(text: &str) -> super::types::CardEmbeddingStatus {
    const PREFIX: &str = "<!-- embedding-status: ";
    for line in text.lines().take(64) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(PREFIX) {
            let code = rest.trim_end_matches("-->").trim();
            return super::types::CardEmbeddingStatus::from_code(code);
        }
    }
    super::types::CardEmbeddingStatus::Disabled
}

/// 把卡片序列化为确定性 `.md` 文本（固定字段顺序、JSON 双引号字符串保证合法 YAML）。
#[must_use]
pub fn serialize_card_markdown(
    card: &MemoryCard,
    embedding_status: super::types::CardEmbeddingStatus,
) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str("---\n");
    push_quoted(&mut out, "card_id", &card.card_id.to_string());
    push_field(&mut out, "uri", &card.uri);
    push_field(&mut out, "title", &card.title);
    push_field(&mut out, "summary", &card.summary);
    push_field(&mut out, "trigger_cue", &card.trigger_cue);
    push_field(&mut out, "anti_pattern", &card.anti_pattern);
    push_field(&mut out, "kind", card.kind.as_str());
    push_list(&mut out, "tags", &card.tags);
    push_bool(&mut out, "archived", card.archived);
    push_bool(&mut out, "palace_anchor", card.palace_anchor);
    if !card.palace_loci.is_empty() {
        push_list(&mut out, "palace_loci", &card.palace_loci);
    }
    let modality = card.modality.trim();
    if !modality.is_empty() && modality != "text" {
        push_field(&mut out, "modality", modality);
    }
    push_list(&mut out, "depends_on", &card.depends_on);
    push_list(&mut out, "derived_from", &card.derived_from);
    push_list(&mut out, "caused_by", &card.caused_by);
    out.push_str(&format!("confidence_bp: {}\n", card.confidence_bp));
    out.push_str(&format!("importance_bp: {}\n", card.importance_bp));
    push_list(&mut out, "supersedes", &card.supersedes);
    push_field(
        &mut out,
        "superseded_by",
        card.superseded_by.as_deref().unwrap_or(""),
    );
    push_field(&mut out, "namespace_ref", &card.namespace_ref);
    push_field(
        &mut out,
        "workspace_root",
        card.workspace_root
            .as_ref()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .as_deref()
            .unwrap_or(""),
    );
    push_field(&mut out, "user_ref", card.user_ref.as_deref().unwrap_or(""));
    push_field(
        &mut out,
        "source_origin",
        super::types::memory_origin_code(card.source_origin),
    );
    push_field(
        &mut out,
        "source_session",
        card.source_session.as_deref().unwrap_or(""),
    );
    out.push_str(&format!("created_at_ms: {}\n", card.created_at_ms));
    out.push_str(&format!("updated_at_ms: {}\n", card.updated_at_ms));
    out.push_str("---\n\n");
    out.push_str(&format!(
        "<!-- embedding-status: {} -->\n\n",
        embedding_status.as_str()
    ));

    if !card.title.trim().is_empty() {
        out.push_str(&format!("# {}\n\n", card.title.trim()));
    }
    out.push_str(&format!("{}\n", card.summary.trim()));
    if !card.trigger_cue.trim().is_empty() {
        out.push_str(&format!("\n## 触发场景\n\n{}\n", card.trigger_cue.trim()));
    }
    if !card.anti_pattern.trim().is_empty() {
        out.push_str(&format!("\n## 反模式\n\n{}\n", card.anti_pattern.trim()));
    }
    if !card.evidence.trim().is_empty() {
        out.push_str(&format!("\n## 证据\n\n{}\n", card.evidence.trim()));
    }
    if !card.body.trim().is_empty() {
        out.push_str(&format!("\n## 补充正文\n\n{}\n", card.body.trim()));
    }
    out
}

fn yaml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

fn push_quoted(out: &mut String, key: &str, value: &str) {
    out.push_str(&format!("{key}: {}\n", yaml_string(value)));
}

fn push_field(out: &mut String, key: &str, value: &str) {
    out.push_str(&format!("{key}: {}\n", yaml_string(value)));
}

fn push_bool(out: &mut String, key: &str, value: bool) {
    out.push_str(&format!(
        "{key}: {}\n",
        if value { "true" } else { "false" }
    ));
}

fn push_list(out: &mut String, key: &str, items: &[String]) {
    if items.is_empty() {
        out.push_str(&format!("{key}: []\n"));
        return;
    }
    out.push_str(&format!("{key}:\n"));
    for item in items {
        out.push_str(&format!("  - {}\n", yaml_string(item)));
    }
}

/// 从磁盘读取并解析一张卡片。
pub fn read_card_file(
    path: &Path,
    library_root: &Path,
) -> AxonResult<(MemoryCard, super::types::CardEmbeddingStatus)> {
    let metadata = std::fs::metadata(path).map_err(|error| {
        AxonError::memory_persistence(format!("读取卡片元数据失败 {}: {error}", path.display()))
    })?;
    if metadata.len() as usize > CARD_FILE_MAX_BYTES {
        return Err(AxonError::memory_persistence(format!(
            "卡片超过大小上限：{}",
            path.display()
        )));
    }
    let raw = std::fs::read_to_string(path).map_err(|error| {
        AxonError::memory_persistence(format!("读取卡片失败 {}: {error}", path.display()))
    })?;
    let rel = path
        .strip_prefix(library_root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    parse_card_markdown(&raw, library_root, &rel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::types::origin_for_kind;

    fn sample_card() -> MemoryCard {
        MemoryCard {
            card_id: 8_079_221_640_628_927_909,
            uri: "mem://w/abc12345/test-slug-a1b2c3".to_owned(),
            title: "测试标题".to_owned(),
            summary: "一句话结论，包含 --- 分隔符测试".to_owned(),
            trigger_cue: "触发场景描述".to_owned(),
            anti_pattern: "禁止用纯文本打印日志".to_owned(),
            kind: MemoryKind::Knowledge,
            tags: vec!["rust".to_owned(), "memory".to_owned()],
            archived: false,
            palace_anchor: true,
            palace_loci: Vec::new(),
            modality: "text".to_owned(),
            depends_on: vec!["mem://w/abc12345/dep-card".to_owned()],
            derived_from: vec!["mem://w/abc12345/src-card".to_owned()],
            caused_by: vec!["mem://w/abc12345/cause-card".to_owned()],
            confidence_bp: 8500,
            importance_bp: 8000,
            supersedes: vec!["mem://w/abc12345/old-card".to_owned()],
            superseded_by: None,
            namespace_ref: "workspace:1234567890abcdef".to_owned(),
            workspace_root: Some(PathBuf::from("E:/repo")),
            user_ref: None,
            source_origin: origin_for_kind(MemoryKind::Knowledge),
            source_session: Some("12345".to_owned()),
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_001_000,
            evidence: "命令实测通过\n第二行证据".to_owned(),
            body: "额外补充段落".to_owned(),
            library_root: PathBuf::from("E:/repo/.axon/memory"),
            relative_path: "cards/knowledge/test-slug-a1b2c3.md".to_owned(),
        }
    }

    #[test]
    fn roundtrip_preserves_fields_and_summary_with_dashes() {
        let card = sample_card();
        let md = serialize_card_markdown(&card, super::super::types::CardEmbeddingStatus::Ready);
        let (parsed, status) =
            parse_card_markdown(&md, &card.library_root, &card.relative_path).unwrap();
        assert_eq!(parsed.card_id, card.card_id);
        assert_eq!(parsed.summary, card.summary);
        assert_eq!(parsed.evidence, card.evidence);
        assert_eq!(parsed.anti_pattern, card.anti_pattern);
        assert_eq!(parsed.tags, card.tags);
        assert_eq!(parsed.supersedes, card.supersedes);
        assert_eq!(parsed.derived_from, card.derived_from);
        assert_eq!(parsed.caused_by, card.caused_by);
        assert_eq!(status, super::super::types::CardEmbeddingStatus::Ready);
    }

    #[test]
    fn rejects_indented_dash_and_missing_frontmatter() {
        let err = parse_card_markdown("title: x\n", Path::new("E:/lib"), "a.md").unwrap_err();
        assert!(err.to_string().contains("frontmatter"));
        let raw = "---\ncard_id: \"12\"\nuri: \"mem://p/a\"\nsummary: |\n  ---\nkind: preference\nnamespace_ref: \"personal:u\"\ncreated_at_ms: 1\nupdated_at_ms: 1\n---\n";
        let parsed = parse_card_markdown(raw, Path::new("E:/lib"), "b.md");
        assert!(
            parsed.is_ok(),
            "块标量内的 --- 不应提前闭合 frontmatter: {parsed:?}"
        );
        let (card, _) = parsed.unwrap();
        assert_eq!(card.summary, "---");
    }
}
