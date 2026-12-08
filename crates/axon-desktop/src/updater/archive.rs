//! 桌面端更新包安全解压与目录遍历（防御 Zip/Tar Slip、软硬链接逃逸与解压炸弹）。

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};

use super::stage::StageError;

/// 单个压缩包最大允许解压体积（2 GiB），防止高压缩比炸弹写爆磁盘。
const MAX_EXTRACTED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// 单个压缩包最大允许条目数。
const MAX_ARCHIVE_ENTRIES: usize = 10_000;

/// 解压 `.zip` 或 `.tar.gz` / `.tgz` 安装包到 `dest`。
pub(super) fn extract_archive(archive: &Path, dest: &Path) -> Result<(), StageError> {
    fs::create_dir_all(dest).map_err(|error| {
        StageError::new(
            "创建解压目录失败",
            "检查磁盘空间后重试",
            format!("create_dir_all {}: {error}", dest.display()),
        )
    })?;
    let name = archive
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.ends_with(".zip") {
        extract_zip(archive, dest)
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        extract_tar_gz(archive, dest)
    } else {
        Err(StageError::new(
            "不支持的安装包压缩格式",
            "请前往发布页手动下载安装包",
            format!("unsupported archive format: {}", archive.display()),
        ))
    }
}

fn extract_zip(archive: &Path, dest: &Path) -> Result<(), StageError> {
    let file = File::open(archive)
        .map_err(|error| StageError::new("无法读取压缩包", "请重新下载更新", error.to_string()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|error| {
        StageError::new("安装包压缩格式损坏", "请重新下载更新", error.to_string())
    })?;
    if zip.len() > MAX_ARCHIVE_ENTRIES {
        return Err(StageError::new(
            "安装包条目数量异常",
            "请前往发布页手动下载安装包",
            format!(
                "zip entry count {} exceeds {MAX_ARCHIVE_ENTRIES}",
                zip.len()
            ),
        ));
    }
    let mut total_written: u64 = 0;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(|error| {
            StageError::new("读取压缩包条目失败", "请重新下载更新", error.to_string())
        })?;
        if let Some(mode) = entry.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            return Err(StageError::new(
                "安装包包含不安全的符号链接",
                "已拒绝解压，请前往官方发布页核对",
                format!("symlink entry in zip: {}", entry.name()),
            ));
        }
        let Some(rel_path) = entry.enclosed_name() else {
            return Err(StageError::new(
                "安装包包含不安全路径",
                "已拒绝解压，请前往官方发布页核对",
                format!("unsafe zip entry path: {}", entry.name()),
            ));
        };
        let out_path = dest.join(rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|error| {
                StageError::new("解压创建目录失败", "检查磁盘空间", error.to_string())
            })?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    StageError::new("解压创建目录失败", "检查磁盘空间", error.to_string())
                })?;
            }
            let mut out = File::create(&out_path).map_err(|error| {
                StageError::new("解压写入文件失败", "检查磁盘空间", error.to_string())
            })?;
            let remaining = MAX_EXTRACTED_BYTES.saturating_sub(total_written);
            let copied = copy_bounded(&mut entry, &mut out, remaining)?;
            total_written = total_written.saturating_add(copied);
        }
    }
    Ok(())
}

fn extract_tar_gz(archive: &Path, dest: &Path) -> Result<(), StageError> {
    let file = File::open(archive)
        .map_err(|error| StageError::new("无法读取压缩包", "请重新下载更新", error.to_string()))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    let entries = tar
        .entries()
        .map_err(|error| StageError::new("安装包归档损坏", "请重新下载更新", error.to_string()))?;
    let mut total_written: u64 = 0;
    let mut entry_count: usize = 0;

    for entry in entries {
        entry_count = entry_count.saturating_add(1);
        if entry_count > MAX_ARCHIVE_ENTRIES {
            return Err(StageError::new(
                "安装包条目数量异常",
                "请前往发布页手动下载安装包",
                format!("tar entries exceed {MAX_ARCHIVE_ENTRIES}"),
            ));
        }
        let mut entry = entry.map_err(|error| {
            StageError::new("读取归档条目失败", "请重新下载更新", error.to_string())
        })?;
        let entry_type = entry.header().entry_type();
        let path = entry
            .path()
            .map_err(|error| StageError::new("归档路径无效", "请重新下载更新", error.to_string()))?
            .into_owned();
        if !is_safe_relative_path(&path) {
            return Err(StageError::new(
                "安装包包含不安全路径",
                "已拒绝解压，请前往官方发布页核对",
                format!("unsafe tar entry path: {}", path.display()),
            ));
        }
        let out_path = dest.join(&path);
        if entry_type.is_dir() {
            fs::create_dir_all(&out_path).map_err(|error| {
                StageError::new("解压创建目录失败", "检查磁盘空间", error.to_string())
            })?;
        } else if entry_type.is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    StageError::new("解压创建目录失败", "检查磁盘空间", error.to_string())
                })?;
            }
            let mut out = File::create(&out_path).map_err(|error| {
                StageError::new("解压写入文件失败", "检查磁盘空间", error.to_string())
            })?;
            let remaining = MAX_EXTRACTED_BYTES.saturating_sub(total_written);
            let copied = copy_bounded(&mut entry, &mut out, remaining)?;
            total_written = total_written.saturating_add(copied);
        } else {
            return Err(StageError::new(
                "安装包包含禁止的链接或特殊条目",
                "已拒绝解压，请前往官方发布页核对",
                format!(
                    "forbidden tar entry type {:?}: {}",
                    entry_type,
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

fn copy_bounded<R: io::Read, W: io::Write>(
    reader: &mut R,
    writer: &mut W,
    remaining_budget: u64,
) -> Result<u64, StageError> {
    let mut limited = reader.take(remaining_budget.saturating_add(1));
    let copied = io::copy(&mut limited, writer)
        .map_err(|error| StageError::new("解压复制文件失败", "检查磁盘空间", error.to_string()))?;
    if copied > remaining_budget {
        return Err(StageError::new(
            "安装包解压后体积超出安全上限",
            "已拒绝继续解压，请前往官方发布页核对",
            format!("extracted bytes exceed {MAX_EXTRACTED_BYTES}"),
        ));
    }
    Ok(copied)
}

fn is_safe_relative_path(path: &Path) -> bool {
    !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

/// 递归查找指定文件名的普通文件（不跟随符号链接）。
pub(super) fn find_file_recursive(root: &Path, target_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            if let Some(found) = find_file_recursive(&path, target_name) {
                return Some(found);
            }
        } else if ft.is_file()
            && path.file_name().and_then(|name| name.to_str()) == Some(target_name)
        {
            return Some(path);
        }
    }
    None
}

/// 递归查找指定名称的目录（不跟随符号链接）。
pub(super) fn find_dir_named(root: &Path, name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if path.file_name().and_then(|v| v.to_str()) == Some(name) {
            return Some(path);
        }
        if let Some(found) = find_dir_named(&path, name) {
            return Some(found);
        }
    }
    None
}

/// 递归复制普通文件与目录（跳过符号链接）。
pub(super) fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else if ft.is_file() {
            fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

/// 在 Unix 平台确保目标可执行文件具有执行权限。
#[cfg(unix)]
pub(super) fn ensure_executable(path: &Path) -> Result<(), StageError> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut perms = fs::metadata(path)
        .map_err(|error| StageError::new("读取程序权限失败", "检查文件权限", error.to_string()))?
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms)
        .map_err(|error| StageError::new("设置程序执行权限失败", "检查文件权限", error.to_string()))
}

/// 非 Unix 平台无需额外设置执行权限位。
#[cfg(not(unix))]
pub(super) fn ensure_executable(_path: &Path) -> Result<(), StageError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::extract_archive;
    use std::io::Write as _;

    #[test]
    fn extracts_regular_tar_gz_and_rejects_symlinks_and_hardlinks() {
        let dir = axon_test_support::test_temp_dir();

        // 1) 正常 tar.gz
        let ok_tar = dir.path().join("ok.tar.gz");
        {
            let file = std::fs::File::create(&ok_tar).expect("创建 ok.tar.gz");
            let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut builder = tar::Builder::new(gz);
            let data = b"hello-axon";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "axon-0.0.9/axon", &data[..])
                .expect("追加文件");
            builder.into_inner().expect("tar").finish().expect("gzip");
        }
        let ok_dest = dir.path().join("ok_out");
        extract_archive(&ok_tar, &ok_dest).expect("正常 tar.gz 应解压成功");
        assert_eq!(
            std::fs::read(ok_dest.join("axon-0.0.9/axon")).expect("读取解压文件"),
            b"hello-axon"
        );

        // 2) symlink 逃逸
        let sym_tar = dir.path().join("sym.tar.gz");
        {
            let file = std::fs::File::create(&sym_tar).expect("创建 sym.tar.gz");
            let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut builder = tar::Builder::new(gz);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            builder
                .append_link(&mut header, "sub", "/tmp/outside")
                .expect("追加 symlink");
            builder.into_inner().expect("tar").finish().expect("gzip");
        }
        let err =
            extract_archive(&sym_tar, &dir.path().join("sym_out")).expect_err("symlink 应被拒绝");
        assert!(err.reason.contains("禁止的链接"), "{}", err.reason);

        // 3) hardlink 逃逸
        let hard_tar = dir.path().join("hard.tar.gz");
        {
            let file = std::fs::File::create(&hard_tar).expect("创建 hard.tar.gz");
            let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut builder = tar::Builder::new(gz);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Link);
            header.set_size(0);
            header.set_mode(0o644);
            builder
                .append_link(&mut header, "link", "/etc/passwd")
                .expect("追加 hardlink");
            builder.into_inner().expect("tar").finish().expect("gzip");
        }
        let err = extract_archive(&hard_tar, &dir.path().join("hard_out"))
            .expect_err("hardlink 应被拒绝");
        assert!(err.reason.contains("禁止的链接"), "{}", err.reason);
    }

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

        let err =
            extract_archive(&zip_path, &dir.path().join("zip_out")).expect_err("zip slip 应被拒绝");
        assert!(err.reason.contains("不安全路径"), "{}", err.reason);
    }
}
