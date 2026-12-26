//! 内容寻址多模态媒体存储（`media/YYYY-MM/<sha256_16>.<ext>`，自动去重与路径穿越防护）。

use std::fs;
use std::path::{Path, PathBuf};

use axon_domain::{AxonError, AxonResult};
use sha2::{Digest, Sha256};

/// 将源媒体文件按内容哈希写入 `media/YYYY-MM/<hash16>.<ext>` 并返回库内相对路径（正斜杠）。
pub fn ingest_media_file(library_root: &Path, src_path: &Path, now_ms: u64) -> AxonResult<String> {
    let bytes = fs::read(src_path).map_err(|e| {
        AxonError::memory_persistence(format!("读取媒体文件失败 {}: {e}", src_path.display()))
    })?;
    let ext = src_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| {
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "bin".to_owned());
    ingest_media_bytes(library_root, &bytes, &ext, now_ms)
}

/// 将内存字节按内容哈希写入 `media/YYYY-MM/<hash16>.<ext>`（同内容自动去重）。
pub fn ingest_media_bytes(
    library_root: &Path,
    bytes: &[u8],
    ext: &str,
    now_ms: u64,
) -> AxonResult<String> {
    let digest = Sha256::digest(bytes);
    let hash16 = hex::encode(&digest[..8]);
    let (year, month, _) = crate::query::temporal::civil_from_days((now_ms / 86_400_000) as i64);
    let rel_dir = format!("media/{year:04}-{month:02}");
    let rel_path = format!("{rel_dir}/{hash16}.{ext}");
    let target = library_root.join(&rel_path);
    if target.is_file() {
        return Ok(rel_path);
    }
    crate::storage::fs_atomic::atomic_write_bytes(&target, bytes)?;
    Ok(rel_path)
}

/// 安全解析库内相对媒体路径，严禁逃逸出 `library_root/media/`。
pub fn resolve_media_path(library_root: &Path, rel_path: &str) -> AxonResult<PathBuf> {
    let normalized = rel_path.replace('\\', "/");
    if !normalized.starts_with("media/") || normalized.contains("..") {
        return Err(AxonError::invalid_input("非法媒体相对路径"));
    }
    let media_root = library_root.join("media");
    let full = library_root.join(&normalized);
    let canonical_root = media_root
        .canonicalize()
        .map_err(|e| AxonError::memory_persistence(format!("媒体根目录不可访问: {e}")))?;
    let canonical_full = full
        .canonicalize()
        .map_err(|e| AxonError::memory_persistence(format!("媒体文件不存在: {e}")))?;
    if !canonical_full.starts_with(&canonical_root) {
        return Err(AxonError::invalid_input("媒体路径越界"));
    }
    Ok(canonical_full)
}

/// 根据文件扩展名推断主模态类型。
#[must_use]
pub fn infer_modality_from_ext(ext: &str) -> &'static str {
    match ext
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" => "image",
        "mp3" | "wav" | "opus" | "ogg" | "m4a" | "flac" => "audio",
        "mp4" | "mov" | "mkv" | "webm" | "avi" => "video",
        "pdf" | "doc" | "docx" | "ppt" | "pptx" | "xls" | "xlsx" | "md" | "txt" | "csv" => {
            "document"
        }
        _ => "text",
    }
}

/// 媒体自动编目摘要信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaCatalogInfo {
    /// 主模态：`image` / `audio` / `video` / `document` / `text`。
    pub modality: &'static str,
    /// 可直接写入 L1/L2 的简短描述行。
    pub summary_line: String,
    /// 可用于检索的提取关键词。
    pub keywords: Vec<String>,
}

/// 对原始媒体字节执行纯本地零网络轻量编目（图片尺寸、文本/Markdown 摘要、其余格式元数据）。
#[must_use]
pub fn catalog_media_bytes(bytes: &[u8], ext: &str) -> MediaCatalogInfo {
    let modality = infer_modality_from_ext(ext);
    let size_kb = bytes.len().div_ceil(1024);
    let ext_lower = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if modality == "image"
        && let Some((w, h)) = parse_image_dimensions(bytes)
    {
        return MediaCatalogInfo {
            modality,
            summary_line: format!("image/{ext_lower} {w}x{h} ({size_kb} KB)"),
            keywords: vec!["image".to_owned(), ext_lower],
        };
    }
    if matches!(ext_lower.as_str(), "md" | "txt" | "csv" | "json")
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        let first_lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(3)
            .collect();
        let snippet: String = first_lines.join(" | ").chars().take(160).collect();
        if !snippet.is_empty() {
            let mut keywords = vec!["document".to_owned(), ext_lower.clone()];
            keywords.extend(extract_top_keywords(text, 5));
            return MediaCatalogInfo {
                modality,
                summary_line: format!("document/{ext_lower} ({size_kb} KB): {snippet}"),
                keywords,
            };
        }
    }
    if ext_lower == "wav"
        && let Some((rate, secs)) = parse_wav_summary(bytes)
    {
        return MediaCatalogInfo {
            modality,
            summary_line: format!("audio/wav {rate}Hz ~{secs}s ({size_kb} KB)"),
            keywords: vec!["audio".to_owned(), "wav".to_owned()],
        };
    }
    if ext_lower == "pdf"
        && let Some(title) = extract_pdf_title(bytes)
    {
        let mut keywords = vec!["document".to_owned(), "pdf".to_owned()];
        keywords.extend(extract_top_keywords(&title, 4));
        return MediaCatalogInfo {
            modality,
            summary_line: format!("document/pdf ({size_kb} KB): {title}"),
            keywords,
        };
    }
    MediaCatalogInfo {
        modality,
        summary_line: format!("{modality}/{ext_lower} ({size_kb} KB)"),
        keywords: vec![modality.to_owned(), ext_lower],
    }
}

fn extract_top_keywords(text: &str, max_items: usize) -> Vec<String> {
    let mut freq: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for tok in crate::index::tokenize::informative_tokens(text) {
        if tok.chars().count() <= 24 {
            *freq.entry(tok).or_insert(0) += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = freq.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().take(max_items).map(|(k, _)| k).collect()
}

fn parse_wav_summary(bytes: &[u8]) -> Option<(u32, u64)> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let sample_rate = u32::from_le_bytes(bytes[24..28].try_into().ok()?);
    let byte_rate = u32::from_le_bytes(bytes[28..32].try_into().ok()?) as u64;
    if sample_rate == 0 || byte_rate == 0 {
        return None;
    }
    let data_bytes = bytes.len().saturating_sub(44) as u64;
    Some((sample_rate, data_bytes / byte_rate))
}

fn extract_pdf_title(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(65_536)];
    let needle = b"/Title (";
    let pos = head.windows(needle.len()).position(|w| w == needle)?;
    let start = pos + needle.len();
    let end = head[start..].iter().position(|&b| b == b')')?;
    let raw = std::str::from_utf8(&head[start..start + end]).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.chars().take(120).collect())
}

fn parse_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG: 8B signature + 4B len + "IHDR" + 4B width + 4B height
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return Some((w, h));
    }
    // GIF: "GIF87a" / "GIF89a" + little-endian u16 width/height
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let w = u16::from_le_bytes(bytes[6..8].try_into().ok()?) as u32;
        let h = u16::from_le_bytes(bytes[8..10].try_into().ok()?) as u32;
        return Some((w, h));
    }
    // JPEG: scan SOF0 (0xC0) / SOF2 (0xC2)
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2_usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if marker == 0xC0 || marker == 0xC2 {
                let h = u16::from_be_bytes(bytes[i + 5..i + 7].try_into().ok()?) as u32;
                let w = u16::from_be_bytes(bytes[i + 7..i + 9].try_into().ok()?) as u32;
                return Some((w, h));
            }
            if marker == 0xD8 || marker == 0xD9 || marker == 0x01 || (0xD0..=0xD7).contains(&marker)
            {
                i += 2;
                continue;
            }
            let seg_len = u16::from_be_bytes(bytes[i + 2..i + 4].try_into().ok()?) as usize;
            if seg_len < 2 {
                break;
            }
            i += 2 + seg_len;
        }
    }
    // WebP: RIFF....WEBP + VP8X
    if bytes.len() >= 30
        && &bytes[0..4] == b"RIFF"
        && &bytes[8..12] == b"WEBP"
        && &bytes[12..16] == b"VP8X"
    {
        let w = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
        let h = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
        return Some((w, h));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ingest_deduplicates_and_rejects_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let rel1 = ingest_media_bytes(root, b"hello-media", "png", 1_798_000_000_000).unwrap();
        let rel2 = ingest_media_bytes(root, b"hello-media", "png", 1_798_000_000_000).unwrap();
        assert_eq!(rel1, rel2);
        assert!(resolve_media_path(root, &rel1).is_ok());
        assert!(resolve_media_path(root, "media/../cards/a.md").is_err());
        assert!(resolve_media_path(root, "cards/a.md").is_err());
    }
}
