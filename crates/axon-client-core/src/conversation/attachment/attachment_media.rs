//! 媒体 Range 读取：本机文件、网关分块与魔数校验。

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use super::{FileSource, current_source, media_mime};

/// 单次 Range 响应的字节上限；更大的区间由播放器继续请求下一段。
pub const MAX_RANGE_BYTES: u64 = 4 * 1024 * 1024;

/// 校验一个可流式读取的媒体路径：只认类型、存在与文件，不设整段体积上限。
///
/// 体积由调用方按区间控制；这里再卡 8 MiB 会把长视频挡在门外。
///
/// # Errors
///
/// 路径不是可预览媒体、文件不存在或内容与扩展名不一致。
pub fn resolve_media(path: &str) -> Result<(PathBuf, &'static str, u64), String> {
    let candidate = Path::new(path.trim());
    let mime = media_mime(candidate).ok_or_else(|| "该附件不是可预览的媒体".to_string())?;
    let canonical = candidate
        .canonicalize()
        .map_err(|error| format!("读取附件信息失败：{error}"))?;
    let metadata =
        std::fs::metadata(&canonical).map_err(|error| format!("读取附件信息失败：{error}"))?;
    if !metadata.is_file() {
        return Err("附件不存在或不是文件".to_string());
    }
    if !media_magic_matches(&canonical, mime) {
        return Err("媒体内容与扩展名不一致".to_string());
    }
    Ok((canonical, mime, metadata.len()))
}

/// `Range` 头的解析结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeSpec {
    /// 无法识别的范围单位；RFC 9110 §14.2 要求忽略，按无 `Range` 处理。
    Ignore,
    /// 可满足的闭区间。
    Satisfiable(u64, u64),
    /// 语法无效、多区间或整段落在文件之外；HTTP 层回 416。
    Rejected,
}

/// 解析 `Range: bytes=start-end`，返回三态结论。
///
/// 只有单区间、单位 `bytes` 且区间可满足时才返回 [`RangeSpec::Satisfiable`]。
/// 未知单位按 RFC 9110 §14.2 忽略（[`RangeSpec::Ignore`]），按无 `Range` 处理；
/// 其余畸形语法、多区间与越界区间一律 [`RangeSpec::Rejected`]，HTTP 层回 416。
/// `bytes=-N` 表示末尾 N 字节，`bytes=N-` 表示从 N 到文件尾。
pub fn parse_range(header: &str, total: u64) -> RangeSpec {
    let Some(spec) = header.trim().strip_prefix("bytes=") else {
        return RangeSpec::Ignore;
    };
    let spec = spec.trim();
    if spec.contains(',') {
        return RangeSpec::Rejected;
    }
    let Some((start_raw, end_raw)) = spec.split_once('-') else {
        return RangeSpec::Rejected;
    };
    let start_raw = start_raw.trim();
    let end_raw = end_raw.trim();
    if start_raw.is_empty() {
        let Ok(suffix) = end_raw.parse::<u64>() else {
            return RangeSpec::Rejected;
        };
        if suffix == 0 || total == 0 {
            return RangeSpec::Rejected;
        }
        let suffix = suffix.min(total);
        return RangeSpec::Satisfiable(total - suffix, total - 1);
    }
    let Ok(start) = start_raw.parse::<u64>() else {
        return RangeSpec::Rejected;
    };
    if start >= total {
        return RangeSpec::Rejected;
    }
    let end = if end_raw.is_empty() {
        total - 1
    } else {
        let Ok(end) = end_raw.parse::<u64>() else {
            return RangeSpec::Rejected;
        };
        end.min(total - 1)
    };
    if end < start {
        return RangeSpec::Rejected;
    }
    RangeSpec::Satisfiable(start, end)
}

/// 按区间读取媒体字节，返回字节、MIME 与总大小。
///
/// 单次最多 [`MAX_RANGE_BYTES`]：播放器要更长会自己再发一段，进程内存不随文件增长。
///
/// # Errors
///
/// 云档案转发或本机读取失败时返回中文原因。
pub fn read_preview_range(
    path: &str,
    start: u64,
    end: u64,
) -> Result<(Vec<u8>, &'static str, u64), String> {
    if current_source() == FileSource::Gateway {
        // 云档案的字节在远端：按同一区间语义经网关分块接口转发。
        let (root, name) = crate::workspace_files_gateway::preview_target(path)?;
        let mime = media_mime(Path::new(path.trim()))
            .ok_or_else(|| "该附件不是可预览的媒体".to_string())?;
        let limit = (end.saturating_sub(start) + 1).min(MAX_RANGE_BYTES);
        let chunk = crate::workspace_media::fetch_media_chunk(&root, &name, start, limit as usize)?;
        return Ok((chunk.data, mime, chunk.total_bytes));
    }
    let (canonical, mime, total) = resolve_media(path)?;
    read_range_from_file(&canonical, mime, total, start, end)
}

/// 从已解析的本机文件里读一段；与档案来源解耦，便于单测覆盖边界。
pub(crate) fn read_range_from_file(
    canonical: &Path,
    mime: &'static str,
    total: u64,
    start: u64,
    end: u64,
) -> Result<(Vec<u8>, &'static str, u64), String> {
    if start >= total {
        return Err("请求区间超出文件大小".to_string());
    }
    let end = end.min(total - 1);
    let length = end - start + 1;
    if length > MAX_RANGE_BYTES {
        return Err("请求区间过大".to_string());
    }
    let mut file =
        std::fs::File::open(canonical).map_err(|error| format!("读取附件失败：{error}"))?;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| format!("定位附件失败：{error}"))?;
    let mut bytes = Vec::with_capacity(length as usize);
    file.take(length)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("读取附件失败：{error}"))?;
    Ok((bytes, mime, total))
}

/// 一段媒体字节及其在文件中的位置。
#[derive(Debug)]
pub struct MediaChunk {
    /// 起始偏移。
    pub start: u64,
    /// 文件总长度。
    pub total: u64,
    /// 媒体类型。
    pub mime: &'static str,
    /// 字节。
    pub bytes: Vec<u8>,
}

/// 媒体段读取失败。
#[derive(Debug)]
pub enum MediaChunkError {
    /// Range 无效或无法满足；HTTP 层应回 416，并带 `Content-Range: bytes */total`。
    NotSatisfiable {
        /// 文件总长度。
        total: u64,
    },
    /// 其他读取失败。
    Message(String),
}

impl std::fmt::Display for MediaChunkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSatisfiable { total } => {
                write!(formatter, "请求区间无效或超出文件大小（共 {total} 字节）")
            }
            Self::Message(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for MediaChunkError {}

impl From<String> for MediaChunkError {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

/// 按 `Range` 头读取一段媒体；来源差异（本机/远端）在本层收口，宿主只做 HTTP 映射。
///
/// # Errors
///
/// 路径不是可播放媒体、文件不可读或远端转发失败时返回中文原因。
pub fn read_media_chunk(path: &str, range: Option<&str>) -> Result<MediaChunk, MediaChunkError> {
    if current_source() == FileSource::Gateway {
        read_remote_chunk(path, range)
    } else {
        read_local_chunk(path, range)
    }
}

/// 本机媒体：解析 Range、按上限截断，再读文件。
fn read_local_chunk(path: &str, range: Option<&str>) -> Result<MediaChunk, MediaChunkError> {
    let (canonical, mime, total) = resolve_media(path)?;
    let span = match range {
        Some(value) => match parse_range(value, total) {
            RangeSpec::Satisfiable(start, end) => {
                (start, end.min(start.saturating_add(MAX_RANGE_BYTES - 1)))
            }
            RangeSpec::Rejected => return Err(MediaChunkError::NotSatisfiable { total }),
            RangeSpec::Ignore => (0, total.saturating_sub(1).min(MAX_RANGE_BYTES - 1)),
        },
        None => (0, total.saturating_sub(1).min(MAX_RANGE_BYTES - 1)),
    };
    let (bytes, mime, total) = read_range_from_file(&canonical, mime, total, span.0, span.1)?;
    Ok(MediaChunk {
        start: span.0,
        total,
        mime,
        bytes,
    })
}

/// 远端媒体：先取首段拿总长，再按 `Range` 命中首段或重读目标区间。
///
/// 首段只取 512 KiB：足以覆盖 faststart MP4 的 `moov`（含索引），又把穿透
/// 链路单次 JSON + base64 转发量降下来，避免回环代理写超时把起播打断。
fn read_remote_chunk(path: &str, range: Option<&str>) -> Result<MediaChunk, MediaChunkError> {
    const FIRST_CHUNK_BYTES: u64 = 512 * 1024;
    let head_end = FIRST_CHUNK_BYTES - 1;
    let (head, mime, total) = read_preview_range(path, 0, head_end)?;
    let head_span = (0, head_end.min(total.saturating_sub(1)));
    let span = match range {
        Some(value) => match parse_range(value, total) {
            RangeSpec::Satisfiable(start, end) => {
                (start, end.min(start.saturating_add(MAX_RANGE_BYTES - 1)))
            }
            RangeSpec::Rejected => return Err(MediaChunkError::NotSatisfiable { total }),
            RangeSpec::Ignore => head_span,
        },
        None => head_span,
    };
    let in_head = span.0 >= head_span.0 && span.1 <= head_span.1;
    let bytes = if in_head {
        head.get(span.0 as usize..=span.1 as usize)
            .map(<[u8]>::to_vec)
            .unwrap_or_default()
    } else {
        read_preview_range(path, span.0, span.1)?.0
    };
    Ok(MediaChunk {
        start: span.0,
        total,
        mime,
        bytes,
    })
}

/// 允许读取附件协议的页面来源：只认 Tauri 自身页面，不放行任意网页与 opaque origin。
#[must_use]
pub fn is_trusted_protocol_origin(origin: &str) -> bool {
    matches!(
        origin,
        "http://tauri.localhost" | "https://tauri.localhost" | "tauri://localhost"
    )
}

/// 扩展名与内容魔数一致性校验：只放行确实是对应媒体的文件。
fn media_magic_matches(path: &Path, mime: &str) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 16];
    let Ok(read) = file.read(&mut head) else {
        return false;
    };
    let head = &head[..read];
    match mime {
        "audio/mpeg" => {
            head.starts_with(b"ID3")
                || (head.len() >= 2 && head[0] == 0xFF && (head[1] & 0xE0) == 0xE0)
        }
        "audio/wav" => head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WAVE",
        "audio/mp4" | "video/mp4" | "video/x-m4v" | "video/quicktime" => {
            head.len() >= 8
                && matches!(
                    &head[4..8],
                    b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide" | b"skip"
                )
        }
        "audio/aac" => head.len() >= 2 && head[0] == 0xFF && (head[1] & 0xF6) == 0xF0,
        "audio/ogg" | "video/ogg" => head.starts_with(b"OggS"),
        "audio/flac" => head.starts_with(b"fLaC"),
        "audio/opus" => head.starts_with(b"OggS") || head.starts_with(b"OpusHead"),
        "video/webm" => head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// 造一个带合法 MP4 头、总长为 `total` 的临时文件；`name` 区分并行用例。
    fn mp4_fixture(name: &str, total: u64) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "axon-media-{name}-{total}-{}.mp4",
            std::process::id()
        ));
        let mut file = std::fs::File::create(&path).expect("创建临时媒体");
        file.write_all(b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom")
            .expect("写 MP4 头");
        file.set_len(total).expect("扩展临时媒体");
        path
    }

    #[test]
    fn open_ended_range_is_capped_at_max_range_bytes() {
        let total = MAX_RANGE_BYTES + 1024 * 1024;
        let path = mp4_fixture("open-ended", total);
        let chunk = read_local_chunk(path.to_str().unwrap(), Some("bytes=0-"))
            .expect("大文件 bytes=0- 必须可读");
        assert_eq!(chunk.start, 0);
        assert_eq!(chunk.total, total);
        assert_eq!(chunk.bytes.len() as u64, MAX_RANGE_BYTES);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn range_starting_at_total_is_not_satisfiable() {
        let total = 5 * 1024 * 1024;
        let path = mp4_fixture("start-at-total", total);
        let error = read_local_chunk(path.to_str().unwrap(), Some(&format!("bytes={total}-")))
            .expect_err("超出文件尾的 Range 必须 416");
        assert!(
            matches!(error, MediaChunkError::NotSatisfiable { total: value } if value == total)
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn suffix_range_reads_the_tail() {
        let total = 5 * 1024 * 1024;
        let path = mp4_fixture("suffix-tail", total);
        let chunk = read_local_chunk(path.to_str().unwrap(), Some("bytes=-1024"))
            .expect("suffix range 必须可读");
        assert_eq!(chunk.start, total - 1024);
        assert_eq!(chunk.bytes.len(), 1024);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn bounded_range_is_honored() {
        let total = 5 * 1024 * 1024;
        let path = mp4_fixture("bounded", total);
        let chunk = read_local_chunk(path.to_str().unwrap(), Some("bytes=0-1048575"))
            .expect("有界 range 必须可读");
        assert_eq!(chunk.bytes.len(), 1_048_576);
        std::fs::remove_file(path).ok();
    }
}
