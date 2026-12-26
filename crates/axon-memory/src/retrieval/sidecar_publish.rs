//! 侧车 staging 落盘 fsync、`rename` 发布、CURRENT 指针原子切换与 `LibraryRuntime` 代际维护。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axon_domain::{AxonError, AxonResult};

use super::sidecar_build::{BuiltFiles, build_blobs};
use crate::card::types::MemoryCard;
use crate::library::LibraryRuntime;
use crate::storage::fs_atomic::{FileWriteLock, atomic_write_bytes};

const WAL_TRUNCATE_THRESHOLD_BYTES: u64 = 64 * 1024;

pub(super) fn write_staging_and_publish(
    library_root: &Path,
    built: BuiltFiles,
) -> AxonResult<(PathBuf, u64)> {
    let consumed_wal = built.manifest.wal_offset;
    let should_truncate_wal = consumed_wal >= WAL_TRUNCATE_THRESHOLD_BYTES;
    let index_dir = library_root.join(".index");
    fs::create_dir_all(&index_dir)
        .map_err(|e| AxonError::memory_persistence(format!("创建索引目录失败: {e}")))?;
    let staging = index_dir.join(format!("staging-{}", built.manifest.generation_id));
    let gen_dir = index_dir.join(format!("gen-{}", built.manifest.generation_id));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    fs::create_dir_all(&staging)
        .map_err(|e| AxonError::memory_persistence(format!("创建 staging 目录失败: {e}")))?;
    let write_result = (|| -> AxonResult<()> {
        for (name, data) in &built.blobs {
            let path = staging.join(name);
            let mut f = fs::File::create(&path).map_err(|e| {
                AxonError::memory_persistence(format!("创建侧车文件 {name} 失败: {e}"))
            })?;
            f.write_all(data).map_err(|e| {
                AxonError::memory_persistence(format!("写入侧车文件 {name} 失败: {e}"))
            })?;
            f.sync_all().map_err(|e| {
                AxonError::memory_persistence(format!("同步侧车文件 {name} 失败: {e}"))
            })?;
        }
        let manifest_bytes = serde_json::to_vec_pretty(&built.manifest)
            .map_err(|e| AxonError::memory_persistence(format!("序列化 manifest 失败: {e}")))?;
        let mpath = staging.join("manifest.json");
        let mut mf = fs::File::create(&mpath)
            .map_err(|e| AxonError::memory_persistence(format!("创建 manifest 失败: {e}")))?;
        mf.write_all(&manifest_bytes)
            .and_then(|()| mf.sync_all())
            .map_err(|e| AxonError::memory_persistence(format!("写入 manifest 失败: {e}")))?;
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = fs::remove_dir_all(&staging);
        return Err(e);
    }
    fs::rename(&staging, &gen_dir).map_err(|e| {
        let _ = fs::remove_dir_all(&staging);
        AxonError::memory_persistence(format!("staging 原子改名为 gen 失败: {e}"))
    })?;
    // 严格先切换 CURRENT 到新代际与 consumed_wal，确保任何崩溃窗口都不会丢失 WAL 尾部统计。
    atomic_write_bytes(
        &index_dir.join("CURRENT"),
        format!("gen-{} {consumed_wal}\n", built.manifest.generation_id).as_bytes(),
    )?;
    let effective_wal = if should_truncate_wal {
        crate::storage::stats_wal::global_stats()
            .truncate_consumed_wal_after_publish(
                library_root,
                &built.manifest.generation_id,
                consumed_wal,
            )
            .unwrap_or(consumed_wal)
    } else {
        consumed_wal
    };
    Ok((gen_dir, effective_wal))
}

pub(super) fn cleanup_stale_generations(library_root: &Path, keep_gen_name: &str) {
    let index_dir = library_root.join(".index");
    let Ok(entries) = fs::read_dir(&index_dir) else {
        return;
    };
    let mut old_gens: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if name.starts_with("staging-") {
            if now.duration_since(mtime).unwrap_or_default().as_secs() >= 60 {
                let _ = fs::remove_dir_all(&path);
            }
            continue;
        }
        if name.starts_with("gen-") && name != keep_gen_name {
            old_gens.push((mtime, path));
        }
    }
    // 始终保留当前代际 + 最近 2 个旧代际，且仅清理超过 60s 的陈旧代际，防止跨进程打开竞态。
    old_gens.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (mtime, path) in old_gens.into_iter().skip(2) {
        if now.duration_since(mtime).unwrap_or_default().as_secs() >= 60 {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

fn current_wal_committed_offset(library_root: &Path) -> u64 {
    use std::io::{Read, Seek, SeekFrom};
    crate::storage::stats_wal_io::ensure_wal_migrated(library_root);
    let path = crate::storage::stats_wal_io::wal_path_for(library_root);
    let Ok(mut f) = fs::File::open(&path) else {
        return 0;
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len == 0 {
        return 0;
    }
    let window = len.min(64 * 1024);
    let start = len - window;
    if f.seek(SeekFrom::Start(start)).is_err() {
        return 0;
    }
    let mut buf = vec![0_u8; window as usize];
    if f.read_exact(&mut buf).is_err() {
        return 0;
    }
    buf.iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |pos| start + pos as u64 + 1)
}

impl LibraryRuntime {
    /// 立即构建并发布新一代侧车索引（Shadow Swap）。
    ///
    /// `force` 为 true 时允许对跨进程压实锁做短暂自旋重试（最多约 500ms），仍抢不到则安全返回 `Ok(false)`。
    pub fn compact_now(&self, force: bool) -> AxonResult<bool> {
        let _local_guard = self
            .compact_lock
            .lock()
            .map_err(|_| AxonError::memory_persistence("compact lock poisoned"))?;
        let index_dir = self.library_root.join(".index");
        let mut file_guard = FileWriteLock::try_acquire(&index_dir, "compaction")?;
        if file_guard.is_none() && force {
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(25));
                file_guard = FileWriteLock::try_acquire(&index_dir, "compaction")?;
                if file_guard.is_some() {
                    break;
                }
            }
        }
        let Some(_file_guard) = file_guard else {
            return Ok(false);
        };

        // 注意：压实线程绝不在持有 compact_lock 时调用 refresh_from_disk(true)（后者末尾也可能触发压实/侧车同步，
        // 多进程下极易形成「等待 compact_lock + 等待 write.lock」循环）。改为只读当前已同步的内存表快照做构建，
        // 期间磁盘新增卡片自然留在 Overlay 中继续可召回，不丢一致性。
        let table = self.read_snapshot();
        let wal_offset = current_wal_committed_offset(&self.library_root);
        let gen_id = format!(
            "{:x}{:x}",
            crate::now_unix_ms(),
            uuid::Uuid::new_v4().simple()
        );
        let vector_store = self
            .vector_store_ref
            .read()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(|| Arc::new(crate::embedding::MemoryVectorStore::default()));
        let vectors = |card: &MemoryCard| vector_store.get(&card.uri);
        let model_fingerprint = self.model_fingerprint();
        let built = build_blobs(
            &table,
            &self.library_root,
            &gen_id,
            wal_offset,
            &vectors,
            model_fingerprint,
        )?;
        let (_, effective_wal_offset) = write_staging_and_publish(&self.library_root, built)?;
        let mut snap = crate::retrieval::sidecar_snapshot::IndexSnapshot::open(
            &self.library_root,
            &format!("gen-{gen_id}"),
        )?;
        snap.effective_wal_offset = effective_wal_offset;
        self.sidecar.store(Some(Arc::new(snap)));
        if let Ok(mut g) = self.sidecar_check.lock() {
            g.last_current_stamp =
                crate::library_refresh::file_stamp_of(&index_dir.join("CURRENT"));
            g.last_probe_ms = crate::library_refresh::now_ms();
        }
        self.bump_sidecar_epoch();
        self.reconcile_overlay_if_needed_fast();
        cleanup_stale_generations(&self.library_root, &format!("gen-{gen_id}"));
        Ok(true)
    }

    /// 校验 `CURRENT` 与对应代际全部文件完整性；空库且从未生成索引视为正常。
    pub fn verify_sidecar(&self) -> (usize, usize) {
        let index_dir = self.library_root.join(".index");
        if !index_dir.join("CURRENT").is_file() {
            return (0, 0);
        }
        match crate::retrieval::sidecar_snapshot::IndexSnapshot::open_from_current_verified(
            &self.library_root,
        ) {
            Ok(Some(_)) => (1, 0),
            _ => (1, 1),
        }
    }

    /// 强制重建侧车索引（修复损坏或缺失代际）。
    pub fn repair_sidecar(&self) -> bool {
        self.compact_now(true).unwrap_or(false)
    }
}
