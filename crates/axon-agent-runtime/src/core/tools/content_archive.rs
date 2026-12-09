//! 内容归档与有界预览。
//!
//! Build/Test 输出可能很长，模型只应收到有界 preview；完整输出写入本机归档路径，
//! 后续由 CLI/session 回放按引用查看。

use axon_crypto::{Sha256Hex, sha256_hex};
use axon_domain::{OutputArchiveReference, OutputRef, OutputRefId};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[path = "tool_result_inline_budget.rs"]
pub(crate) mod tool_result_inline_budget;

/// 默认预览最大字符数。
pub const CONTENT_ARCHIVE_DEFAULT_PREVIEW_CHARS: usize = 16_384;
/// 默认内容归档目录名。
pub const CONTENT_ARCHIVE_DIR_NAME: &str = "archive";
/// 结构化工具结果流名。
pub const CONTENT_ARCHIVE_RESULT_STREAM: &str = "result";
/// 工具输出来源追踪前缀。
pub const TOOL_OUTPUT_SOURCE_TRACE_PREFIX: &str = "tool://";
/// 归档文件默认后缀；原始进程输出使用 `.log`。
pub const CONTENT_ARCHIVE_DEFAULT_FILE_SUFFIX: &str = ".log";
const CONTENT_ARCHIVE_TEMP_SUFFIX: &str = ".tmp";
const CONTENT_ARCHIVE_COPY_BUFFER_BYTES: usize = 64 * 1024;
const OUTPUT_REF_ID_HEX_LEN: usize = 16;

/// 归档后的工具输出引用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolOutputReference {
    /// stdout/stderr 或其他稳定流名。
    pub stream: String,
    /// 有界预览。
    pub preview: String,
    /// 是否被截断。
    pub truncated: bool,
    /// 原始字符数。
    pub original_chars: usize,
    /// 预览字符数。
    pub retained_chars: usize,
    /// 原始内容 SHA-256。
    pub sha256: String,
    /// 可由 archive runtime 读取的完整输出引用。
    pub output_ref: Option<OutputRef>,
}

struct TextArchiveOptions<'a> {
    archive_root: &'a Path,
    stream: &'a str,
    text: &'a str,
    stable_id: &'a str,
    preview: &'a str,
    truncated: bool,
    sync_to_disk: bool,
}

/// 内容归档运行时。
#[derive(Debug, Clone, Copy)]
pub struct ContentArchiveRuntime {
    preview_chars: usize,
    file_suffix: &'static str,
}

impl ContentArchiveRuntime {
    /// 创建归档运行时；归档文件使用默认 `.log` 后缀。
    #[must_use]
    pub const fn new(preview_chars: usize) -> Self {
        Self::with_suffix(preview_chars, CONTENT_ARCHIVE_DEFAULT_FILE_SUFFIX)
    }

    /// 创建归档运行时并指定归档文件后缀，供结构化内容使用 `.md` 等语义后缀。
    #[must_use]
    pub const fn with_suffix(preview_chars: usize, file_suffix: &'static str) -> Self {
        Self {
            preview_chars,
            file_suffix,
        }
    }

    /// 归档文本输出，返回模型可消费的有界引用。
    pub fn archive_text(
        &self,
        archive_root: &Path,
        stream: &str,
        text: &str,
        stable_id: &str,
    ) -> io::Result<ToolOutputReference> {
        let original_chars = text.chars().count();
        let preview = text.chars().take(self.preview_chars).collect::<String>();
        let retained_chars = preview.chars().count();
        let truncated = original_chars > retained_chars;
        self.archive_text_with_preview(archive_root, stream, text, stable_id, &preview, truncated)
    }

    /// 为中等体量工具输出落盘影子归档（跳过 `fsync`，保留 sha256 去重与原子重命名）。
    pub fn archive_text_shadow(
        &self,
        archive_root: &Path,
        stream: &str,
        text: &str,
        stable_id: &str,
    ) -> io::Result<ToolOutputReference> {
        self.archive_text_with_options(TextArchiveOptions {
            archive_root,
            stream,
            text,
            stable_id,
            preview: "",
            truncated: true,
            sync_to_disk: false,
        })
    }

    /// 使用调用方已计算的预览和截断状态归档文本。
    pub fn archive_text_with_preview(
        &self,
        archive_root: &Path,
        stream: &str,
        text: &str,
        stable_id: &str,
        preview: &str,
        truncated: bool,
    ) -> io::Result<ToolOutputReference> {
        self.archive_text_with_options(TextArchiveOptions {
            archive_root,
            stream,
            text,
            stable_id,
            preview,
            truncated,
            sync_to_disk: true,
        })
    }

    fn archive_text_with_options(
        &self,
        options: TextArchiveOptions<'_>,
    ) -> io::Result<ToolOutputReference> {
        let original_chars = options.text.chars().count();
        let retained_chars = options.preview.chars().count();
        let output_ref = options
            .truncated
            .then(|| {
                self.archive_bytes_with_sync(
                    options.archive_root,
                    options.text.as_bytes(),
                    normalized_tool_source_trace(options.stable_id),
                    options.preview.to_owned(),
                    options.sync_to_disk,
                )
            })
            .transpose()?;
        Ok(ToolOutputReference {
            stream: options.stream.to_owned(),
            preview: options.preview.to_owned(),
            truncated: options.truncated,
            original_chars,
            retained_chars,
            sha256: sha256_hex(options.text.as_bytes()),
            output_ref,
        })
    }

    /// 将已有的完整工具产物复制到受控归档根，并返回统一 OutputRef。
    pub fn archive_file(
        &self,
        archive_root: &Path,
        source_path: &Path,
        source_trace: &str,
        preview: &str,
    ) -> io::Result<OutputRef> {
        let (sha256, byte_len, archive_ref) =
            persist_file(archive_root, source_path, self.file_suffix)?;
        Ok(OutputRef {
            id: output_ref_id(&sha256),
            byte_len,
            sha256,
            source_trace: source_trace.to_owned(),
            preview: preview.to_owned(),
            archive_ref: Some(archive_ref),
        })
    }

    /// 按相对引用读取完整正文，并校验长度与 hash。
    pub fn read_output(&self, archive_root: &Path, output_ref: &OutputRef) -> io::Result<Vec<u8>> {
        let archive_ref = output_ref
            .archive_ref
            .as_ref()
            .ok_or_else(|| invalid_archive("OutputRef 缺少 archive ref"))?;
        let path = resolve_archive_path(archive_root, archive_ref)?;
        let bytes = fs::read(path)?;
        validate_archive_bytes(&bytes, output_ref.byte_len, &output_ref.sha256)?;
        Ok(bytes)
    }

    fn archive_bytes_with_sync(
        &self,
        archive_root: &Path,
        bytes: &[u8],
        source_trace: String,
        preview: String,
        sync_to_disk: bool,
    ) -> io::Result<OutputRef> {
        let sha256 = sha256_hex(bytes);
        let archive_ref =
            persist_bytes_with_sync(archive_root, &sha256, bytes, self.file_suffix, sync_to_disk)?;
        Ok(OutputRef {
            id: output_ref_id(&sha256),
            byte_len: bytes.len(),
            sha256,
            source_trace,
            preview,
            archive_ref: Some(archive_ref),
        })
    }
}

impl Default for ContentArchiveRuntime {
    fn default() -> Self {
        Self::new(CONTENT_ARCHIVE_DEFAULT_PREVIEW_CHARS)
    }
}

fn persist_bytes_with_sync(
    archive_root: &Path,
    sha256: &str,
    bytes: &[u8],
    file_suffix: &str,
    sync_to_disk: bool,
) -> io::Result<OutputArchiveReference> {
    let directory = archive_root.join(CONTENT_ARCHIVE_DIR_NAME);
    fs::create_dir_all(&directory)?;
    let relative_path =
        PathBuf::from(CONTENT_ARCHIVE_DIR_NAME).join(format!("{sha256}{file_suffix}"));
    let destination = archive_root.join(&relative_path);
    if destination.exists() {
        validate_archive_file(&destination, bytes.len(), sha256)?;
        return Ok(OutputArchiveReference {
            relative_path: relative_path.to_string_lossy().into_owned(),
        });
    }

    let temporary = directory.join(format!(
        ".{sha256}-{}-{CONTENT_ARCHIVE_TEMP_SUFFIX}",
        unique_suffix()
    ));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    file.write_all(bytes)?;
    if sync_to_disk {
        file.sync_all()?;
    }
    drop(file);
    if let Err(error) = fs::rename(&temporary, &destination) {
        let _ = fs::remove_file(&temporary);
        if !destination.exists() {
            return Err(error);
        }
        validate_archive_file(&destination, bytes.len(), sha256)?;
    }
    Ok(OutputArchiveReference {
        relative_path: relative_path.to_string_lossy().into_owned(),
    })
}

fn persist_file(
    archive_root: &Path,
    source_path: &Path,
    file_suffix: &str,
) -> io::Result<(String, usize, OutputArchiveReference)> {
    let directory = archive_root.join(CONTENT_ARCHIVE_DIR_NAME);
    fs::create_dir_all(&directory)?;
    // 先做**只读**的哈希与长度计算，据此判重后再决定是否拷贝。
    //
    // 顺序很重要：原实现在落位时才判重（`persist_temporary`），而落位之前已经付过
    // 一次整份拷贝与 `sync_all()`：内容寻址去重因此对**性能**完全无效。同一会话被
    // `write_stdin` 轮询 N 次时，每次都白付一次临时文件写入与落盘。
    //
    // 契约前提：源文件**只追加**（tee 归档由 shell reader 线程顺序写入）。在此前提下
    // 「长度未变 ⇒ 内容未变」，拷贝循环可以完全不算哈希，未增长时直接复用 probe 哈希
    // （省去一遍全量 SHA-256，R2 审计 N-F-08 评估采纳）；仅在拷贝窗口内源继续追加的
    // 罕见场景才对临时文件补一次哈希。若将来出现非只追加的调用方，必须放弃该优化。
    let (probe_sha256, probe_len) = hash_file_contents(source_path)?;
    let probe_relative =
        PathBuf::from(CONTENT_ARCHIVE_DIR_NAME).join(format!("{probe_sha256}{file_suffix}"));
    if archive_root.join(&probe_relative).exists() {
        validate_archive_file(
            &archive_root.join(&probe_relative),
            probe_len,
            &probe_sha256,
        )?;
        return Ok((
            probe_sha256,
            probe_len,
            OutputArchiveReference {
                relative_path: probe_relative.to_string_lossy().into_owned(),
            },
        ));
    }

    // 未归档：拷贝到临时文件，只统计字节，不做哈希。
    //
    // 临时文件名由 `create_new` 独占创建成功后**才归本次调用所有**：此前的失败
    //（源打开失败、名字冲突）不得触碰同名文件，否则会在碰撞时误删他人的临时文件
    // （R2 审计 N-A-04）。
    let temporary = directory.join(format!(
        ".stream-{}-{CONTENT_ARCHIVE_TEMP_SUFFIX}",
        unique_suffix()
    ));
    let mut destination = (|| -> io::Result<File> {
        let _source = File::open(source_path)?;
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
    })()?;
    let copied_len = (|| -> io::Result<usize> {
        let mut source = File::open(source_path)?;
        let mut byte_len = 0_usize;
        let mut buffer = [0_u8; CONTENT_ARCHIVE_COPY_BUFFER_BYTES];
        loop {
            let read_len = source.read(&mut buffer)?;
            if read_len == 0 {
                break;
            }
            destination.write_all(&buffer[..read_len])?;
            byte_len = byte_len
                .checked_add(read_len)
                .ok_or_else(|| invalid_archive("工具输出长度超出 usize 范围"))?;
        }
        destination.sync_all()?;
        drop(destination);
        Ok(byte_len)
    })();
    let byte_len = match copied_len {
        Ok(byte_len) => byte_len,
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
    };
    let (sha256, byte_len) = if byte_len == probe_len {
        // 长度未变：只追加前提下内容必然与 probe 时一致，直接复用 probe 哈希。
        (probe_sha256, byte_len)
    } else {
        // 拷贝窗口内源继续追加：以实际拷贝到的内容为准重新哈希临时文件。
        let (actual_sha256, actual_len) = hash_file_contents(&temporary)?;
        if actual_len != byte_len {
            return Err(invalid_archive("临时归档长度与拷贝字节不一致"));
        }
        (actual_sha256, actual_len)
    };
    let archive_ref = persist_temporary(archive_root, &sha256, byte_len, &temporary, file_suffix)?;
    Ok((sha256, byte_len, archive_ref))
}

/// 只读地计算文件内容的长度与 SHA-256。
fn hash_file_contents(path: &Path) -> io::Result<(String, usize)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256Hex::new();
    let mut byte_len = 0_usize;
    let mut buffer = [0_u8; CONTENT_ARCHIVE_COPY_BUFFER_BYTES];
    loop {
        let read_len = file.read(&mut buffer)?;
        if read_len == 0 {
            break;
        }
        hasher.update(&buffer[..read_len]);
        byte_len = byte_len
            .checked_add(read_len)
            .ok_or_else(|| invalid_archive("工具输出长度超出 usize 范围"))?;
    }
    Ok((hasher.finalize_hex(), byte_len))
}

fn persist_temporary(
    archive_root: &Path,
    sha256: &str,
    byte_len: usize,
    temporary: &Path,
    file_suffix: &str,
) -> io::Result<OutputArchiveReference> {
    let relative_path =
        PathBuf::from(CONTENT_ARCHIVE_DIR_NAME).join(format!("{sha256}{file_suffix}"));
    let destination = archive_root.join(&relative_path);
    if destination.exists() {
        let result = validate_archive_file(&destination, byte_len, sha256);
        let _ = fs::remove_file(temporary);
        result?;
        return Ok(OutputArchiveReference {
            relative_path: relative_path.to_string_lossy().into_owned(),
        });
    }
    if let Err(error) = fs::rename(temporary, &destination) {
        let _ = fs::remove_file(temporary);
        if !destination.exists() {
            return Err(error);
        }
        validate_archive_file(&destination, byte_len, sha256)?;
    }
    Ok(OutputArchiveReference {
        relative_path: relative_path.to_string_lossy().into_owned(),
    })
}

fn validate_archive_file(
    path: &Path,
    expected_len: usize,
    expected_sha256: &str,
) -> io::Result<()> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256Hex::new();
    let mut byte_len = 0_usize;
    let mut buffer = [0_u8; CONTENT_ARCHIVE_COPY_BUFFER_BYTES];
    loop {
        let read_len = file.read(&mut buffer)?;
        if read_len == 0 {
            break;
        }
        hasher.update(&buffer[..read_len]);
        byte_len = byte_len
            .checked_add(read_len)
            .ok_or_else(|| invalid_archive("归档输出长度超出 usize 范围"))?;
    }
    if byte_len != expected_len || hasher.finalize_hex() != expected_sha256 {
        return Err(invalid_archive("归档内容长度或 SHA-256 校验失败"));
    }
    Ok(())
}

fn resolve_archive_path(
    archive_root: &Path,
    archive_ref: &OutputArchiveReference,
) -> io::Result<PathBuf> {
    let relative = Path::new(&archive_ref.relative_path);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(invalid_archive("archive ref 必须是安全的相对路径"));
    }
    let root = fs::canonicalize(archive_root)?;
    let path = fs::canonicalize(root.join(relative))?;
    if !path.starts_with(&root) {
        return Err(invalid_archive("archive ref 超出归档根路径"));
    }
    Ok(path)
}

fn validate_archive_bytes(
    bytes: &[u8],
    expected_len: usize,
    expected_sha256: &str,
) -> io::Result<()> {
    if bytes.len() != expected_len || sha256_hex(bytes) != expected_sha256 {
        return Err(invalid_archive("归档内容长度或 SHA-256 校验失败"));
    }
    Ok(())
}

fn output_ref_id(sha256: &str) -> OutputRefId {
    let value = &sha256[..OUTPUT_REF_ID_HEX_LEN.min(sha256.len())];
    OutputRefId(u64::from_str_radix(value, 16).unwrap_or_default())
}

/// 临时文件唯一后缀：纳秒时间戳 ⊕ 进程 ID ⊕ 进程内单调序号。
///
/// 仅用「纳秒 + pid」在 Windows 粗时钟下同一进程内可碰撞；序号保证进程内严格唯一，
/// 消除 `create_new` 冲突路径（R2 审计 N-A-04）。
fn unique_suffix() -> u128 {
    static TEMP_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = u128::from(TEMP_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos())
        .saturating_add(u128::from(std::process::id()) << 64)
        .saturating_add(sequence)
}

fn invalid_archive(message: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

/// 按工具 namespace/name 生成统一 source trace。
#[must_use]
pub fn tool_output_source_trace(namespace: &str, name: &str) -> String {
    format!("{TOOL_OUTPUT_SOURCE_TRACE_PREFIX}{namespace}/{name}")
}

/// 将 provider dispatch name（namespace.name）转换为统一 source trace。
#[must_use]
pub fn tool_output_source_trace_from_dispatch_name(dispatch_name: &str) -> String {
    dispatch_name.rsplit_once('.').map_or_else(
        || format!("{TOOL_OUTPUT_SOURCE_TRACE_PREFIX}{dispatch_name}"),
        |(namespace, name)| tool_output_source_trace(namespace, name),
    )
}

fn normalized_tool_source_trace(stable_id: &str) -> String {
    stable_id
        .strip_prefix(TOOL_OUTPUT_SOURCE_TRACE_PREFIX)
        .map_or_else(
            || format!("{TOOL_OUTPUT_SOURCE_TRACE_PREFIX}{stable_id}"),
            |value| format!("{TOOL_OUTPUT_SOURCE_TRACE_PREFIX}{value}"),
        )
}

#[cfg(test)]
#[path = "content_archive_tests.rs"]
mod tests;
