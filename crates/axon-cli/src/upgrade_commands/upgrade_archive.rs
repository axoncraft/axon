//! 纯 Rust 安全归档解压：校验相对路径、禁止符号/硬链接逃逸与限制解压总大小。

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Component, Path};

/// 单个压缩包最大允许解压体积（2 GiB），防止 Zip/Gzip Bomb。
const MAX_EXTRACTED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// 单个压缩包最大允许条目数。
const MAX_ARCHIVE_ENTRIES: usize = 10_000;

/// 解压 `.zip` 或 `.tar.gz` / `.tgz` 安装包到 `destination`。
pub(super) fn extract_archive(archive: &Path, destination: &Path) -> Result<(), String> {
    fs::create_dir_all(destination).map_err(|error| format!("创建解压目录失败: {error}"))?;
    let name = archive
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.ends_with(".zip") {
        extract_zip(archive, destination)
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        extract_tar_gz(archive, destination)
    } else {
        Err(format!("不支持的 archive 格式: {}", archive.display()))
    }
}

fn extract_zip(archive: &Path, destination: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(|error| format!("读取 zip 失败: {error}"))?;
    let mut zip =
        zip::ZipArchive::new(file).map_err(|error| format!("解析 zip 归档失败: {error}"))?;
    if zip.len() > MAX_ARCHIVE_ENTRIES {
        return Err("zip 归档条目数超出安全上限".to_owned());
    }
    let mut total_written: u64 = 0;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|error| format!("读取 zip 条目失败: {error}"))?;
        if let Some(mode) = entry.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            return Err(format!("zip 包含禁止的符号链接条目: {}", entry.name()));
        }
        let Some(rel_path) = entry.enclosed_name() else {
            return Err(format!("zip 包含不安全路径条目: {}", entry.name()));
        };
        let out_path = destination.join(rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|error| format!("解压创建目录失败: {error}"))?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("解压创建目录失败: {error}"))?;
        }
        let mut out =
            File::create(&out_path).map_err(|error| format!("解压写入文件失败: {error}"))?;
        let remaining = MAX_EXTRACTED_BYTES.saturating_sub(total_written);
        let copied = copy_bounded(&mut entry, &mut out, remaining)?;
        total_written = total_written.saturating_add(copied);
    }
    Ok(())
}

fn extract_tar_gz(archive: &Path, destination: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(|error| format!("读取 tar.gz 失败: {error}"))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    let entries = tar
        .entries()
        .map_err(|error| format!("解析 tar 归档失败: {error}"))?;
    let mut total_written: u64 = 0;
    let mut entry_count: usize = 0;

    for entry in entries {
        entry_count = entry_count.saturating_add(1);
        if entry_count > MAX_ARCHIVE_ENTRIES {
            return Err("tar 归档条目数超出安全上限".to_owned());
        }
        let mut entry = entry.map_err(|error| format!("读取 tar 条目失败: {error}"))?;
        let entry_type = entry.header().entry_type();
        let path = entry
            .path()
            .map_err(|error| format!("归档路径无效: {error}"))?
            .into_owned();
        if !is_safe_relative_path(&path) {
            return Err(format!("tar 包含不安全路径条目: {}", path.display()));
        }
        let out_path = destination.join(&path);
        if entry_type.is_dir() {
            fs::create_dir_all(&out_path).map_err(|error| format!("解压创建目录失败: {error}"))?;
        } else if entry_type.is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|error| format!("解压创建目录失败: {error}"))?;
            }
            let mut out =
                File::create(&out_path).map_err(|error| format!("解压写入文件失败: {error}"))?;
            let remaining = MAX_EXTRACTED_BYTES.saturating_sub(total_written);
            let copied = copy_bounded(&mut entry, &mut out, remaining)?;
            total_written = total_written.saturating_add(copied);
        } else {
            return Err(format!(
                "tar 包含禁止的非普通文件条目（符号链接/硬链接/设备）: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

fn copy_bounded<R: io::Read, W: io::Write>(
    reader: &mut R,
    writer: &mut W,
    remaining_budget: u64,
) -> Result<u64, String> {
    let mut limited = reader.take(remaining_budget.saturating_add(1));
    let copied =
        io::copy(&mut limited, writer).map_err(|error| format!("解压复制文件失败: {error}"))?;
    if copied > remaining_budget {
        return Err("归档解压总大小超出安全上限".to_owned());
    }
    Ok(copied)
}

fn is_safe_relative_path(path: &Path) -> bool {
    !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

#[cfg(test)]
mod tests {
    use super::extract_archive;
    use std::io::Write as _;

    #[test]
    fn rejects_zip_slip_traversal() {
        let dir = axon_test_support::test_temp_dir();
        let zip_path = dir.path().join("evil.zip");
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        let opts = zip::write::SimpleFileOptions::default();
        writer.start_file("../escape.txt", opts).expect("写入条目");
        writer.write_all(b"evil").expect("写入内容");
        let bytes = writer.finish().expect("结束 zip").into_inner();
        std::fs::write(&zip_path, bytes).expect("落盘 zip");

        let dest = dir.path().join("out");
        let err = extract_archive(&zip_path, &dest).expect_err("路径穿越应被拒绝");
        assert!(err.contains("不安全路径"));
    }

    #[test]
    fn rejects_tar_symlink_escape() {
        let dir = axon_test_support::test_temp_dir();
        let tar_path = dir.path().join("evil.tar.gz");
        let file = std::fs::File::create(&tar_path).expect("创建 tar.gz");
        let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut builder = tar::Builder::new(gz);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        builder
            .append_link(&mut header, "sub", "/tmp/outside")
            .expect("写入 symlink 条目");
        let gz = builder.into_inner().expect("结束 tar");
        gz.finish().expect("结束 gzip");

        let dest = dir.path().join("out");
        let err = extract_archive(&tar_path, &dest).expect_err("符号链接条目应被拒绝");
        assert!(err.contains("禁止的非普通文件条目"));
    }
}
