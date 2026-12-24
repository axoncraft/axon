//! 跨进程卡片新鲜度刷新：元数据签名比对 + 增量重读 + 写锁内同步。
//!
//! 多进程并发写同一库（daemon、CLI、多个 Agent 会话）时，仅靠 `notify` 250ms 防抖会有可见延迟窗口；
//! 这里在读路径与写锁内用 `(mtime_ns, len)` 签名核对磁盘文件集合，保证：
//! - 跨进程写入/归档/遗忘/删除在下次读取立即可见；
//! - 写锁内先同步再改，杜绝后写进程用旧内存快照漏掉其他进程刚写入的卡片。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axon_domain::{AxonError, AxonResult};

use crate::card::codec::read_card_file;
use crate::card::types::{CardDiagnostic, CardEmbeddingStatus, MemoryCard};
use crate::library::{CardTableSnapshot, LibraryRuntime};
use crate::storage::fs_atomic::is_visible_card_path;

/// 读路径两次元数据扫描的最小间隔（防抖，避免高频查询反复 syscall）。
const REFRESH_MIN_INTERVAL_MS: u64 = 80;

/// 单个卡片文件的轻量变更签名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub mtime_ns: u128,
    pub len: u64,
}

/// 磁盘增量同步状态。
#[derive(Debug, Default)]
pub struct RefreshState {
    pub last_refresh_ms: u64,
    pub known: HashMap<PathBuf, FileStamp>,
}

pub fn now_ms() -> u64 {
    crate::now_unix_ms()
}

pub(crate) fn file_stamp_of(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(FileStamp {
        mtime_ns,
        len: meta.len(),
    })
}

fn stamp_of(path: &Path) -> Option<FileStamp> {
    file_stamp_of(path)
}

/// 收集库内所有可见卡片文件路径及其签名（不读文件内容）。
pub fn scan_visible_stamps(cards_dir: &Path) -> HashMap<PathBuf, FileStamp> {
    let mut out = HashMap::new();
    let mut stack = vec![cards_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file()
                && is_visible_card_path(&path)
                && let Some(stamp) = stamp_of(&path)
            {
                out.insert(path, stamp);
            }
        }
    }
    out
}

fn is_same_file_still_valid(path: &Path, expected: FileStamp) -> bool {
    stamp_of(path) == Some(expected)
}

fn read_card_with_stamp(
    path: &Path,
    library_root: &Path,
) -> Result<(PathBuf, MemoryCard, CardEmbeddingStatus, FileStamp), String> {
    for _ in 0..2 {
        let Some(before) = stamp_of(path) else {
            return Err(format!("卡片文件已消失: {}", path.display()));
        };
        match read_card_file(path, library_root) {
            Ok((card, status)) => {
                if stamp_of(path) == Some(before) {
                    return Ok((path.to_path_buf(), card, status, before));
                }
            }
            Err(err) => return Err(err.to_string()),
        }
    }
    Err(format!("卡片文件在读取期间被并发修改: {}", path.display()))
}

impl LibraryRuntime {
    /// 读路径刷新（带短防抖；`force` 时立即核对磁盘签名）。
    pub fn refresh_from_disk(&self, force: bool) -> AxonResult<()> {
        self.sync_with_disk(force)
    }

    pub(crate) fn sync_with_disk(&self, force: bool) -> AxonResult<()> {
        let now = now_ms();
        if !force {
            let guard = self
                .refresh_state
                .lock()
                .map_err(|_| AxonError::memory_persistence("refresh lock poisoned"))?;
            if now.saturating_sub(guard.last_refresh_ms) < REFRESH_MIN_INTERVAL_MS {
                return Ok(());
            }
        }
        let disk_stamps = scan_visible_stamps(&self.cards_dir);
        let mut guard = self
            .refresh_state
            .lock()
            .map_err(|_| AxonError::memory_persistence("refresh lock poisoned"))?;
        if !force && now.saturating_sub(guard.last_refresh_ms) < REFRESH_MIN_INTERVAL_MS {
            return Ok(());
        }
        self.apply_stamps_diff(&disk_stamps, &mut guard);
        guard.last_refresh_ms = now;
        Ok(())
    }

    fn apply_stamps_diff(
        &self,
        disk_stamps: &HashMap<PathBuf, FileStamp>,
        guard: &mut RefreshState,
    ) {
        let removed: Vec<PathBuf> = guard
            .known
            .keys()
            .filter(|p| !disk_stamps.contains_key(*p))
            .cloned()
            .collect();
        let changed: Vec<PathBuf> = disk_stamps
            .iter()
            .filter(|(p, stamp)| guard.known.get(*p) != Some(stamp))
            .map(|(p, _)| p.clone())
            .collect();
        if removed.is_empty() && changed.is_empty() {
            return;
        }

        let mut new_cards: Vec<(PathBuf, MemoryCard, CardEmbeddingStatus, FileStamp)> = Vec::new();
        let mut errors: Vec<(PathBuf, String)> = Vec::new();
        for path in &changed {
            match read_card_with_stamp(path, &self.library_root) {
                Ok(item) if is_same_file_still_valid(&item.0, item.3) => new_cards.push(item),
                Ok(_) => {}
                Err(err) => errors.push((path.clone(), err)),
            }
        }
        if (!removed.is_empty() || !new_cards.is_empty())
            && let Ok(mut table_guard) = self.table.write()
        {
                let mut snap: CardTableSnapshot = (**table_guard).clone();
                for path in &removed {
                    remove_path_from_snapshot(&mut snap, path);
                }
                let mut diags = Vec::new();
                for (path, card, status, _) in &new_cards {
                    insert_card_into_snapshot(&mut snap, path, card, *status, &mut diags);
                }
                snap.rebuild_relations();
                *table_guard = Arc::new(snap);
                self.index_dirty
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                if !diags.is_empty()
                    && let Ok(mut d) = self.diagnostics.write()
                {
                    d.extend(diags);
                }
        }
        if !errors.is_empty()
            && let Ok(mut d) = self.diagnostics.write()
        {
            for (path, message) in &errors {
                let rel = path
                    .strip_prefix(&self.library_root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/");
                if !d.iter().any(|item| item.relative_path == rel) {
                    d.push(CardDiagnostic {
                        relative_path: rel,
                        message: message.clone(),
                    });
                }
            }
        }

        for path in &removed {
            guard.known.remove(path);
        }
        for (path, stamp) in disk_stamps {
            let errored = errors.iter().any(|(p, _)| p == path);
            if !errored {
                guard.known.insert(path.clone(), *stamp);
            }
        }
    }
}

pub fn remove_path_from_snapshot(snap: &mut CardTableSnapshot, path: &Path) {
    if let Some((card, _)) = snap.cards_by_path.remove(path) {
        if snap.id_to_path.get(&card.card_id).map(|p| p.as_path()) == Some(path) {
            snap.id_to_path.remove(&card.card_id);
        }
        if snap.uri_to_path.get(&card.uri).map(|p| p.as_path()) == Some(path) {
            snap.uri_to_path.remove(&card.uri);
        }
    }
}

/// 将一张已校验的卡片写入 `CardTableSnapshot`（处理同 ID 不同路径冲突，保留较新 `updated_at_ms`）。
pub fn insert_card_into_snapshot(
    snap: &mut CardTableSnapshot,
    path: &Path,
    card: &MemoryCard,
    status: CardEmbeddingStatus,
    diags: &mut Vec<CardDiagnostic>,
) {
    if let Some(existing_path) = snap.id_to_path.get(&card.card_id).cloned()
        && existing_path != path
        && let Some((existing_card, _)) = snap.cards_by_path.get(&existing_path)
    {
        let existing_uri = existing_card.uri.clone();
        let existing_ts = existing_card.updated_at_ms;
        if card.updated_at_ms < existing_ts {
            diags.push(CardDiagnostic {
                relative_path: card.relative_path.clone(),
                message: format!("跨进程 card_id 冲突保留较新版本: {}", card.card_id),
            });
            return;
        }
        snap.cards_by_path.remove(&existing_path);
        snap.uri_to_path.remove(&existing_uri);
        diags.push(CardDiagnostic {
            relative_path: card.relative_path.clone(),
            message: format!("跨进程 card_id 冲突已用较新卡替换: {}", card.card_id),
        });
    }
    if let Some(old_path) = snap.uri_to_path.get(&card.uri).cloned()
        && old_path != path
    {
        if let Some((old_c, _)) = snap.cards_by_path.remove(&old_path)
            && snap.id_to_path.get(&old_c.card_id) == Some(&old_path)
        {
            snap.id_to_path.remove(&old_c.card_id);
        }
        snap.uri_to_path.remove(&card.uri);
    }
    snap.id_to_path.insert(card.card_id, path.to_path_buf());
    snap.uri_to_path
        .insert(card.uri.clone(), path.to_path_buf());
    snap.cards_by_path
        .insert(path.to_path_buf(), (card.clone(), status));
}
