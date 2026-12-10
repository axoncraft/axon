//! `ShardedJsonlStore` 的路径、锁与分片连续性辅助原语。

use std::{
    collections::HashMap,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use super::{JSONL_SUFFIX, SHARD_SEQUENCE_WIDTH, ShardedJsonlStore};

/// 分片序号必须从 0 起连续。
///
/// 缺口是重写替换到一半崩溃（或手工删块）的现场：按剩余分片继续拼接只会安静地少一段历史。
pub(super) fn ensure_contiguous_shards(
    logical_path: &Path,
    shards: &[(u64, PathBuf)],
) -> io::Result<()> {
    for (expected, (sequence, _)) in shards.iter().enumerate() {
        let expected = u64::try_from(expected)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "JSONL 分片数量超出上限"))?;
        if *sequence != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "JSONL 分片序号不连续：{} 缺少序号 {expected}",
                    logical_path.display()
                ),
            ));
        }
    }
    Ok(())
}

/// 测试注入的改名失败：真实环境无法稳定复现目标被占用，因此只在测试里按路径注入。
#[cfg(not(test))]
pub(super) fn injected_rename_failure(_target: &Path) -> bool {
    false
}

#[cfg(test)]
pub(super) fn injected_rename_failure(target: &Path) -> bool {
    crate::tests::take_rename_failure(target)
}

pub(super) fn retained_lines<F>(
    lines: &[Vec<u8>],
    now_ms: u64,
    max_age_ms: u64,
    recorded_at: &F,
) -> io::Result<Vec<Vec<u8>>>
where
    F: Fn(&[u8]) -> io::Result<u64>,
{
    let cutoff = now_ms.saturating_sub(max_age_ms);
    let mut retained = Vec::with_capacity(lines.len());
    for line in lines {
        if recorded_at(line)? >= cutoff {
            retained.push(line.clone());
        }
    }
    Ok(retained)
}

pub(super) fn logical_prefix(logical_path: &Path) -> io::Result<String> {
    let file_name = logical_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "JSONL 逻辑路径无效"))?;
    let stem = file_name.strip_suffix(JSONL_SUFFIX).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "JSONL 逻辑路径缺少 .jsonl 后缀",
        )
    })?;
    Ok(format!("{stem}."))
}

pub(super) fn logical_directory(logical_path: &Path) -> io::Result<&Path> {
    logical_path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "JSONL 逻辑路径缺少父目录"))
}

pub(super) fn shard_path(logical_path: &Path, sequence: u64) -> io::Result<PathBuf> {
    let prefix = logical_prefix(logical_path)?;
    Ok(logical_directory(logical_path)?.join(format!(
        "{prefix}{sequence:0width$}{JSONL_SUFFIX}",
        width = SHARD_SEQUENCE_WIDTH
    )))
}

pub(super) fn remove_shards(logical_path: &Path) -> io::Result<()> {
    let shards = ShardedJsonlStore::new().shard_paths(logical_path)?;
    for path in shards {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// 追加一行：行内容与换行一次写出，避免多进程 `O_APPEND` 并发追加时插出半行。
pub(super) fn write_line(path: &Path, line: &[u8], sync_data: bool) -> io::Result<()> {
    let mut buffer = line.to_vec();
    buffer.push(b'\n');
    let mut file = open_append(path)?;
    file.write_all(&buffer)?;
    file.flush()?;
    if sync_data {
        file.sync_data()?;
    }
    Ok(())
}

fn open_append(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new().create(true).append(true).open(path)
}

pub(super) fn lock_path(logical_path: &Path) -> PathBuf {
    logical_path.with_extension("lock")
}

pub(super) fn process_lock_for(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = locks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        locks
            .entry(path.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}
