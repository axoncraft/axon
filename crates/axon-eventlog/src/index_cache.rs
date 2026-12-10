//! 帧索引的进程内 LRU 缓存。
//!
//! 每次事件读取原本都要重新 `fs::read` 整份 `.idx`（数百 KB）并逐条校验所有条目；
//! 这里按 `(log_path)` 保留最近活跃会话的 `Arc<FrameIndex>`，热路径只做一次 `.idx`
//! `metadata` 校验 `(log_len, idx_len, idx_mtime_ns)`，未变时零磁盘读取、零校验分配。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::UNIX_EPOCH;

use crate::index::{FrameIndex, index_file, index_path};

/// 进程内最多缓存多少条会话日志的帧索引。
const MAX_CACHED_INDEXES: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
struct IndexStamp {
    log_len: u64,
    idx_len: u64,
    idx_mtime_ns: u128,
}

struct CachedIndex {
    stamp: IndexStamp,
    index: Arc<FrameIndex>,
    last_access: u64,
}

#[derive(Default)]
struct IndexCache {
    entries: HashMap<PathBuf, CachedIndex>,
    tick: u64,
}

static INDEX_CACHE: LazyLock<Mutex<IndexCache>> =
    LazyLock::new(|| Mutex::new(IndexCache::default()));

fn stat_index(log_path: &Path, log_len: u64) -> Option<IndexStamp> {
    let meta = std::fs::metadata(index_path(log_path)).ok()?;
    let idx_mtime_ns = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |elapsed| elapsed.as_nanos());
    Some(IndexStamp {
        log_len,
        idx_len: meta.len(),
        idx_mtime_ns,
    })
}

/// 优先从进程内 LRU 缓存读取已校验索引；`.idx` 长度或修改时间变化时自动重读。
pub(crate) fn load_cached(log_path: &Path, log_len: u64) -> Option<Arc<FrameIndex>> {
    let stamp = stat_index(log_path, log_len)?;
    {
        let mut cache = INDEX_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.tick = cache.tick.saturating_add(1);
        let tick = cache.tick;
        if let Some(cached) = cache.entries.get_mut(log_path)
            && cached.stamp == stamp
        {
            cached.last_access = tick;
            return Some(Arc::clone(&cached.index));
        }
    }
    let loaded = Arc::new(index_file::load(log_path, log_len)?);
    let mut cache = INDEX_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if !cache.entries.contains_key(log_path)
        && cache.entries.len() >= MAX_CACHED_INDEXES
        && let Some(evict_key) = cache
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_access)
            .map(|(path, _)| path.clone())
    {
        cache.entries.remove(&evict_key);
    }
    cache.tick = cache.tick.saturating_add(1);
    let tick = cache.tick;
    cache.entries.insert(
        log_path.to_path_buf(),
        CachedIndex {
            stamp,
            index: Arc::clone(&loaded),
            last_access: tick,
        },
    );
    Some(loaded)
}

/// 日志或索引被整体重写时主动失效缓存，避免同纳秒时间戳窗口读到旧条目。
pub(crate) fn invalidate(log_path: &Path) {
    let mut cache = INDEX_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.entries.remove(log_path);
}
