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
/// 全部缓存条目（每帧一条索引项）的合计上限。
///
/// 只按会话数封顶不够：一条两万帧的长会话索引就有约 30 万条目，128 条这样的索引会长期
/// 占住几十 MB。按条目总量做 LRU 淘汰后，常驻内存有确定上界（约 6 MB 索引项），代价只是
/// 长尾会话的索引偶尔重读一次 `.idx`。
const MAX_CACHED_INDEX_ENTRIES: usize = 262_144;

#[derive(Clone, Copy, PartialEq, Eq)]
struct IndexStamp {
    log_len: u64,
    idx_len: u64,
    idx_mtime_ns: u128,
}

struct CachedIndex {
    stamp: IndexStamp,
    index: Arc<FrameIndex>,
    /// 该索引的条目数，用于按条目总量做淘汰。
    entry_count: usize,
    last_access: u64,
}

#[derive(Default)]
struct IndexCache {
    entries: HashMap<PathBuf, CachedIndex>,
    /// 当前所有缓存条目的索引项总数。
    total_entries: usize,
    tick: u64,
}

impl IndexCache {
    /// 为即将插入的条目腾出空间：会话数上限与条目总量上限任一触顶都按 LRU 淘汰。
    ///
    /// 单个索引本身就可能超出条目预算：此时清空后仍会插入它（缓存一份总比每次重读好），
    /// 上界由那一条索引自身的规模决定，不会无界增长。
    fn evict_for(&mut self, incoming: usize) {
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_CACHED_INDEXES
                || self.total_entries.saturating_add(incoming) > MAX_CACHED_INDEX_ENTRIES)
        {
            let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_access)
                .map(|(path, _)| path.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict_key) {
                self.total_entries = self.total_entries.saturating_sub(removed.entry_count);
            }
        }
    }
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
    let entry_count = loaded.entries().len();
    let mut cache = INDEX_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(previous) = cache.entries.remove(log_path) {
        cache.total_entries = cache.total_entries.saturating_sub(previous.entry_count);
    }
    cache.evict_for(entry_count);
    cache.tick = cache.tick.saturating_add(1);
    let tick = cache.tick;
    cache.entries.insert(
        log_path.to_path_buf(),
        CachedIndex {
            stamp,
            index: Arc::clone(&loaded),
            entry_count,
            last_access: tick,
        },
    );
    cache.total_entries = cache.total_entries.saturating_add(entry_count);
    Some(loaded)
}

/// 日志或索引被整体重写时主动失效缓存，避免同纳秒时间戳窗口读到旧条目。
pub(crate) fn invalidate(log_path: &Path) {
    let mut cache = INDEX_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(removed) = cache.entries.remove(log_path) {
        cache.total_entries = cache.total_entries.saturating_sub(removed.entry_count);
    }
}
