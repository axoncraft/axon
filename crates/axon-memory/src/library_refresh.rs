//! 跨进程卡片新鲜度刷新：后台增量同步 + 写锁内强一致同步 + 热路径零文件系统扫描。
//!
//! 一致性模型：
//! - `LibraryRuntime::search` 热路径只读内存 `Arc` 快照与 `ArcSwap` 侧车，绝不遍历 `cards/` 目录、
//!   绝不逐个 `stat` 卡片文件、绝不读取 `CURRENT`，因此 P99 不受磁盘抖动影响。
//! - `notify` 事件监听（250ms 防抖）与后台周期同步线程（200ms 间隔）在后台完成 `cards/` 元数据签名核对与
//!   增量重读；外部改盘正常亚秒级（<1s）自动可见。若 `.index` 目录被外部删除或 `CURRENT` 被替换，
//!   后台同步会发现并触发自动重建/重挂代际。
//! - 本进程所有写操作（`write_card` / `revise_card` / `set_archived` / `forget_card` / `delete_card`）在持有
//!   跨进程 `write.lock` 写锁期间强制 `refresh_from_disk(true)` 同步后再改，杜绝后写进程用旧内存漏掉其它进程写入。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, UNIX_EPOCH};

use axon_domain::{AxonError, AxonResult};

use crate::card::codec::read_card_file;
use crate::card::types::{CardDiagnostic, CardEmbeddingStatus, MemoryCard};
use crate::library::{CardTableSnapshot, LibraryRuntime};
use crate::retrieval::sidecar_snapshot::IndexSnapshot;
use crate::storage::fs_atomic::is_visible_card_path;

/// 显式非 force `refresh_from_disk(false)` 调用的最小同步间隔。
const REFRESH_MIN_INTERVAL_MS: u64 = 200;
/// 后台周期扫描间隔（watcher 正常工作时 3s 兜底，未启动时 500ms 兜底）。
const BACKGROUND_SYNC_TICK_WATCHED_MS: u64 = 3_000;
const BACKGROUND_SYNC_TICK_FALLBACK_MS: u64 = 500;
/// 写后空闲多久触发一次后台侧车压实（毫秒）。
const IDLE_COMPACT_AFTER_MS: u64 = 30_000;
/// 热路径探测 `.index/CURRENT` 外部删除/替换的最小间隔（纯内存节流，仅到期时一次元数据调用）。
const SIDECAR_PROBE_INTERVAL_MS: u64 = 2_000;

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

/// 热路径侧车指针文件轻量探测状态（避免每次查询都 stat `CURRENT`）。
#[derive(Debug, Default)]
pub struct SidecarCheckState {
    pub last_probe_ms: u64,
    pub last_current_stamp: Option<FileStamp>,
    pub sidecar_missing_since_ms: u64,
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

fn entry_stamp(entry: &fs::DirEntry) -> Option<FileStamp> {
    let meta = entry.metadata().ok()?;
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

/// 收集库内所有可见卡片文件路径及其签名（复用 `DirEntry::metadata`，不逐文件重新 `stat`）。
pub fn scan_visible_stamps(cards_dir: &Path) -> HashMap<PathBuf, FileStamp> {
    let mut out = HashMap::new();
    let mut stack = vec![cards_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file()
                && is_visible_card_path(&entry.path())
                && let Some(stamp) = entry_stamp(&entry)
            {
                out.insert(entry.path(), stamp);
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

pub(crate) fn spawn_background_sync(runtime: &Arc<LibraryRuntime>) {
    let weak = Arc::downgrade(runtime);
    let _ = std::thread::Builder::new()
        .name("mem-bg-sync".to_owned())
        .spawn(move || {
            loop {
                let Some(rt) = weak.upgrade() else {
                    break;
                };
                let wait_ms = if rt.has_watcher.load(Ordering::Acquire) {
                    BACKGROUND_SYNC_TICK_WATCHED_MS
                } else {
                    BACKGROUND_SYNC_TICK_FALLBACK_MS
                };
                let (lock, cvar) = &rt.sync_wake;
                let _woken = if let Ok(mut pending) = lock.lock() {
                    if !*pending {
                        let res = cvar.wait_timeout(pending, Duration::from_millis(wait_ms));
                        pending = match res {
                            Ok((g, _)) => g,
                            Err(p) => p.into_inner().0,
                        };
                    }
                    let was = *pending;
                    *pending = false;
                    was
                } else {
                    false
                };
                // 普通唤醒严格遵守 REFRESH_MIN_INTERVAL_MS 节流，防止查询风暴触发全盘重扫。
                let _ = rt.sync_with_disk(false);
                let last_write = rt.last_write_ms.load(Ordering::Acquire);
                if last_write > 0 && now_ms().saturating_sub(last_write) >= IDLE_COMPACT_AFTER_MS {
                    rt.maybe_spawn_background_compact(1);
                }
                drop(rt);
            }
        });
}

impl LibraryRuntime {
    /// 显式读路径刷新：`force=false` 时后台异步执行（绝不阻塞当前线程），`force=true` 时同步核对磁盘签名。
    pub fn refresh_from_disk(&self, force: bool) -> AxonResult<()> {
        if force {
            self.sync_with_disk(true)
        } else {
            self.schedule_disk_refresh();
            Ok(())
        }
    }

    /// 非阻塞唤醒后台 `mem-bg-sync` 线程（0 次 `thread::spawn`）。
    pub(crate) fn schedule_disk_refresh(&self) {
        let (lock, cvar) = &self.sync_wake;
        if let Ok(mut pending) = lock.lock() {
            *pending = true;
            cvar.notify_one();
        }
    }

    /// 管理面显式查询前的轻量同步对齐（200ms 节流，避免多会话并发放大目录扫描）。
    pub(crate) fn refresh_sync_for_admin(&self) {
        let _ = self.sync_with_disk(false);
        self.ensure_sidecar_fresh_for_search();
    }

    /// 搜索热路径专用的侧车指针守卫：绝大多数查询 0 syscall，仅每 2s 异步核对一次 `CURRENT` 是否被外部删除/替换。
    pub(crate) fn ensure_sidecar_fresh_for_search(&self) {
        let now = now_ms();
        if let Ok(mut guard) = self.sidecar_check.try_lock()
            && now.saturating_sub(guard.last_probe_ms) >= SIDECAR_PROBE_INTERVAL_MS
        {
            guard.last_probe_ms = now;
            let current_path = self.library_root.join(".index").join("CURRENT");
            let stamp = file_stamp_of(&current_path);
            if stamp != guard.last_current_stamp {
                guard.last_current_stamp = stamp;
                if stamp.is_some() {
                    guard.sidecar_missing_since_ms = 0;
                } else if guard.sidecar_missing_since_ms == 0 {
                    // 首次观察到缺失只记录时间戳，等 3 秒宽限期确认不是压实瞬态窗口，避免多进程同时自愈压实。
                    guard.sidecar_missing_since_ms = now;
                    return;
                }
                if stamp.is_none() && now.saturating_sub(guard.sidecar_missing_since_ms) < 3_000 {
                    return;
                }
                drop(guard);
                if stamp.is_none() {
                    self.sidecar.store(None);
                    self.bump_sidecar_epoch();
                }
                // 后台异步对齐侧车代际或触发自愈压实，绝不占用搜索线程做压实/解析。
                self.schedule_sidecar_check();
                if let Ok(mut g2) = self.sidecar_check.lock() {
                    g2.last_current_stamp = file_stamp_of(&current_path);
                    g2.last_probe_ms = now_ms();
                    g2.sidecar_missing_since_ms = 0;
                }
            }
        }
    }

    pub(crate) fn schedule_sidecar_check(&self) {
        if self
            .sidecar_check_inflight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let Some(weak) = self.self_weak.get().cloned() else {
            self.sidecar_check_inflight.store(false, Ordering::Release);
            return;
        };
        std::thread::spawn(move || {
            if let Some(rt) = weak.upgrade() {
                struct InflightGuard(Arc<LibraryRuntime>);
                impl Drop for InflightGuard {
                    fn drop(&mut self) {
                        self.0
                            .sidecar_check_inflight
                            .store(false, Ordering::Release);
                    }
                }
                let _guard = InflightGuard(Arc::clone(&rt));
                let _ = rt.sync_sidecar_from_disk_or_compact();
            }
        });
    }

    pub(crate) fn sync_sidecar_from_disk_or_compact(&self) -> AxonResult<()> {
        let current_path = self.library_root.join(".index").join("CURRENT");
        if !current_path.is_file() {
            self.sidecar.store(None);
            self.bump_sidecar_epoch();
            let _ = self.compact_now(true)?;
            return Ok(());
        }
        let Ok(raw) = fs::read_to_string(&current_path) else {
            return Ok(());
        };
        let Some((gen_name, _)) = crate::storage::stats_wal::parse_current_line(&raw) else {
            return Ok(());
        };
        let cur = self.sidecar.load_full();
        if cur.as_ref().is_some_and(|s| s.gen_name() == gen_name) {
            return Ok(());
        }
        if let Ok(Some(disk_snap)) = IndexSnapshot::open_from_current(&self.library_root) {
            self.sidecar.store(Some(Arc::new(disk_snap)));
            self.bump_sidecar_epoch();
            self.reconcile_overlay_if_needed_fast();
            if let Ok(mut g) = self.sidecar_check.lock() {
                g.last_current_stamp = file_stamp_of(&current_path);
                g.last_probe_ms = now_ms();
            }
        } else {
            self.sidecar.store(None);
            let _ = self.compact_now(true)?;
        }
        Ok(())
    }

    pub(crate) fn update_known_stamp(&self, path: &Path) {
        if let Ok(mut g) = self.refresh_state.lock()
            && let Some(stamp) = file_stamp_of(path)
        {
            g.known.insert(path.to_path_buf(), stamp);
        }
    }

    pub(crate) fn sync_with_disk(&self, force: bool) -> AxonResult<()> {
        let now = now_ms();
        if !force {
            let guard = self
                .refresh_state
                .lock()
                .map_err(|_| AxonError::memory_persistence("refresh lock poisoned"))?;
            if now.saturating_sub(guard.last_refresh_ms) < REFRESH_MIN_INTERVAL_MS {
                self.refresh_in_progress.store(false, Ordering::Release);
                return Ok(());
            }
        }
        let result = self.sync_with_disk_inner(force, now);
        self.refresh_in_progress.store(false, Ordering::Release);
        result
    }

    fn sync_with_disk_inner(&self, force: bool, now: u64) -> AxonResult<()> {
        // 扫描与 diff 应用必须在同一把 refresh_state 锁内串行完成：
        // 否则旧扫描晚于新扫描拿锁，会把刚写入的新卡误判为 removed 删掉（跨进程丢卡竞态根因）。
        let mut guard = self
            .refresh_state
            .lock()
            .map_err(|_| AxonError::memory_persistence("refresh lock poisoned"))?;
        let disk_stamps = scan_visible_stamps(&self.cards_dir);
        if !force && now.saturating_sub(guard.last_refresh_ms) < REFRESH_MIN_INTERVAL_MS {
            return Ok(());
        }
        let changed_table = self.apply_stamps_diff(&disk_stamps, &mut guard);
        guard.last_refresh_ms = now;
        drop(guard);
        if changed_table {
            self.bump_table_revision();
            self.reconcile_overlay_if_needed_fast();
            self.maybe_spawn_background_compact(64);
        }
        // 只探测不重写：仅当侧车尚未挂载时构建首代索引；外部压实换代在读取侧车时安全挂载，
        // 绝不在本进程后台同步线程里主动重压实（避免多进程互相压实触发锁等待）。
        if self.sidecar.load_full().is_none() {
            self.sync_sidecar_from_disk_or_compact()?;
        }
        Ok(())
    }

    fn apply_stamps_diff(
        &self,
        disk_stamps: &HashMap<PathBuf, FileStamp>,
        guard: &mut RefreshState,
    ) -> bool {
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
            return false;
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
        let mut changed_table = false;
        if (!removed.is_empty() || !new_cards.is_empty())
            && let Ok(mut table_guard) = self.table.write()
        {
            let mut snap: CardTableSnapshot = (**table_guard).shallow_clone();
            for path in &removed {
                remove_path_from_snapshot(&mut snap, path);
            }
            let mut diags = Vec::new();
            for (path, card, status, _) in &new_cards {
                insert_card_into_snapshot(&mut snap, path, card, *status, &mut diags);
            }
            snap.rebuild_relations();
            *table_guard = Arc::new(snap);
            changed_table = true;
            self.index_dirty.store(true, Ordering::Relaxed);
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
        changed_table
    }
}

pub fn remove_path_from_snapshot(snap: &mut CardTableSnapshot, path: &Path) {
    snap.remove_card_shared(path);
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
        && let Some((existing_card, _)) = snap.find_by_id(card.card_id)
    {
        let existing_ts = existing_card.updated_at_ms;
        if card.updated_at_ms < existing_ts {
            diags.push(CardDiagnostic {
                relative_path: card.relative_path.clone(),
                message: format!("跨进程 card_id 冲突保留较新版本: {}", card.card_id),
            });
            return;
        }
        snap.remove_card_shared(&existing_path);
        diags.push(CardDiagnostic {
            relative_path: card.relative_path.clone(),
            message: format!("跨进程 card_id 冲突已用较新卡替换: {}", card.card_id),
        });
    }
    if let Some(old_path) = snap.uri_to_path.get(&card.uri).cloned()
        && old_path != path
    {
        snap.remove_card_shared(&old_path);
    }
    snap.insert_card_shared(path.to_path_buf(), card.clone(), status);
}
