use std::io::Write as _;
use std::path::{Path, PathBuf};

use clap::Args;
use serde_json::json;
use zip::write::SimpleFileOptions;

use crate::{CliRunResult, OutputFormat, management_commands::cli_error};

use super::{MemoryCliContext, display_path};

/// `axon memory export` 参数：把 Personal 卡片库导出为 zip。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemoryExportCommand {
    /// 输出 zip 文件路径。
    #[arg(long)]
    pub output: PathBuf,
}

pub(super) fn run_memory_export(
    format: OutputFormat,
    context: &MemoryCliContext,
    command: &MemoryExportCommand,
) -> CliRunResult {
    if command.output.as_os_str().is_empty() {
        return cli_error("export 必须提供 --output <path.zip>");
    }
    let lib_root = context.orchestrator.config().memory_dir;
    let files = match collect_markdown_files(&lib_root) {
        Ok(files) => files,
        Err(error) => return cli_error(error),
    };
    if let Some(parent) = command.output.parent()
        && !parent.as_os_str().is_empty()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        return cli_error(format!("创建导出目录失败: {error}"));
    }
    let file = match std::fs::File::create(&command.output) {
        Ok(file) => file,
        Err(error) => return cli_error(format!("创建 zip 文件失败: {error}")),
    };
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (rel, path) in &files {
        if zip.start_file(rel.as_str(), options).is_err() {
            return cli_error(format!("写入 zip 条目失败: {rel}"));
        }
        match std::fs::read(path) {
            Ok(bytes) => {
                if let Err(error) = zip.write_all(&bytes) {
                    return cli_error(format!("写入 zip 内容失败: {error}"));
                }
            }
            Err(error) => return cli_error(format!("读取卡片失败 {}: {error}", path.display())),
        }
    }
    if zip.finish().is_err() {
        return cli_error("完成 zip 写入失败");
    }
    super::render::render_value(
        format,
        &json!({
            "status": "memory_exported",
            "output": display_path(&command.output),
            "exportedFiles": files.len(),
            "sourceLibrary": display_path(&lib_root),
        }),
    )
}

fn collect_markdown_files(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = Vec::new();
    for sub in ["cards", "palace"] {
        let dir = root.join(sub);
        if dir.is_dir() {
            walk(root, &dir, &mut out)?;
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("读取目录失败 {}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| format!("读取目录项失败: {e}"))?.path();
        if path.is_dir() {
            walk(root, &path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("md") {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}
