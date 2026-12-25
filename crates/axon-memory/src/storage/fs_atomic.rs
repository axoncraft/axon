//! 跨平台原子文件写入与跨进程写锁。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use axon_domain::{AxonError, AxonResult};

use super::super::scope::AXON_HOME_MEMORY_NAMESPACE;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 原子写文件：同目录写 `.tmp-<pid>-<seq>` -> sync_all -> rename 覆盖目标。
///
/// 在 Windows NTFS 与普通 POSIX 文件系统上，普通文件到普通文件的 rename 覆盖都是原子操作。
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> AxonResult<()> {
    let parent = path.parent().ok_or_else(|| {
        AxonError::memory_persistence(format!("目标路径无父目录: {}", path.display()))
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        AxonError::memory_persistence(format!("创建目录失败 {}: {error}", parent.display()))
    })?;

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "card.md".to_owned());
    let tmp_path: PathBuf = parent.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));

    let write_result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(AxonError::memory_persistence(format!(
            "原子写入失败 {}: {error}",
            path.display()
        )));
    }
    Ok(())
}

/// RAII 跨进程排他文件锁（基于 Rust 标准库稳定 `File::lock` / `File::unlock`）。
pub struct FileWriteLock {
    file: File,
}

impl std::fmt::Debug for FileWriteLock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FileWriteLock")
            .finish_non_exhaustive()
    }
}

impl FileWriteLock {
    /// 在指定目录下获取排他锁（跨进程与进程内多线程均互斥）。
    pub fn acquire(lock_dir: &Path, name: &str) -> AxonResult<Self> {
        Self::open_lock_file(lock_dir, name, false)?
            .ok_or_else(|| AxonError::memory_persistence("锁文件获取失败"))
    }

    /// 非阻塞尝试获取排他锁（被其它进程或线程占用时返回 `Ok(None)`）。
    pub fn try_acquire(lock_dir: &Path, name: &str) -> AxonResult<Option<Self>> {
        Self::open_lock_file(lock_dir, name, true)
    }

    fn open_lock_file(lock_dir: &Path, name: &str, non_blocking: bool) -> AxonResult<Option<Self>> {
        fs::create_dir_all(lock_dir)
            .map_err(|error| AxonError::memory_persistence(format!("创建锁目录失败: {error}")))?;
        let path = lock_dir.join(format!("{name}.lock"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|error| {
                AxonError::memory_persistence(format!("打开锁文件失败 {}: {error}", path.display()))
            })?;
        if non_blocking {
            match file.try_lock() {
                Ok(()) => Ok(Some(Self { file })),
                Err(std::fs::TryLockError::WouldBlock) => Ok(None),
                Err(std::fs::TryLockError::Error(error)) => Err(AxonError::memory_persistence(
                    format!("尝试获取文件锁失败 {}: {error}", path.display()),
                )),
            }
        } else {
            file.lock().map_err(|error| {
                AxonError::memory_persistence(format!("获取文件锁失败 {}: {error}", path.display()))
            })?;
            Ok(Some(Self { file }))
        }
    }
}

impl Drop for FileWriteLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// 确保卡片库基础目录与 `.gitignore` 存在（不覆盖已有 `.gitignore` 的用户条目）。
pub fn ensure_library_layout(library_root: &Path, is_personal: bool) -> AxonResult<()> {
    for sub in [
        "cards/profile",
        "cards/preference",
        "cards/experience",
        "cards/knowledge",
        "cards/procedure",
        ".trash",
        ".index",
        "palace",
    ] {
        if sub == "palace" && !is_personal {
            continue;
        }
        fs::create_dir_all(library_root.join(sub)).map_err(|error| {
            AxonError::memory_persistence(format!(
                "初始化目录失败 {}: {error}",
                library_root.display()
            ))
        })?;
    }
    let gitignore = library_root.join(".gitignore");
    let existing = fs::read_to_string(&gitignore).unwrap_or_default();
    let mut lines: Vec<&str> = existing
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut changed = false;
    for required in ["/.index/", "/.trash/"] {
        if !lines.contains(&required) {
            lines.push(required);
            changed = true;
        }
    }
    if changed || !gitignore.exists() {
        let content = format!("{}\n", lines.join("\n"));
        atomic_write_bytes(&gitignore, content.as_bytes())?;
    }
    Ok(())
}

/// 判断路径是否为卡片 `.md`（跳过 `.trash/`、`.index/` 与隐藏临时文件）。
pub fn is_visible_card_path(path: &Path) -> bool {
    if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
        return false;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.starts_with('.') || name.starts_with("_") {
        return false;
    }
    !path.components().any(|comp| {
        let text = comp.as_os_str().to_string_lossy();
        text == ".index" || text == ".trash" || text == "palace"
    })
}

/// 供序列化引用的常量提示（主目录桶识别）。
pub fn is_axon_home_namespace(namespace_ref: &str) -> bool {
    namespace_ref == AXON_HOME_MEMORY_NAMESPACE
}
