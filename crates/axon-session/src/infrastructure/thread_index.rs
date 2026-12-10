//! Thread 派生索引：把会话级读数（父子关系、标题、来源、状态与末轮时间）单独成行。
//!
//! 索引是**派生缓存**，不是第二事实源：thread 事件流仍是唯一真相，索引缺失或损坏时
//! 调用方回退整表投影，`rebuild` 可随时从事件流重建。它存在的理由只有一条：名册、
//! 保留策略与用量水位都需要「全体会话的少量标量」，逐会话解析整条历史会把这三条路径
//! 变成 O(语料) 的 JSON 反序列化。
//!
//! 写入点只有一个：`ThreadEventStore::append` 成功后追加一行补丁（失败只丢缓存，不影响
//! 事实写入）。每行只带本次事件改变的字段，读取时按 `thread_id` 逐行折叠。

use std::collections::{BTreeMap, HashMap};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::domain::{ThreadEvent, ThreadEventRecord, ThreadStatus, TurnStatus};
use crate::infrastructure::jsonl_store::{JsonlThreadEventStore, SHARD_STORE};

/// 索引文件名；与 thread 事件分片同目录，便于一起归档与一起删除。
pub const THREAD_INDEX_FILE: &str = "thread-index.v1.jsonl";
/// 进程内缓存最多保留多少个数据根的增量索引快照。
const MAX_CACHED_INDEX_ROOTS: usize = 16;

/// 单个索引分片的磁盘指纹。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ShardStamp {
    path: PathBuf,
    len: u64,
    mtime_ns: u128,
}

/// 进程内缓存的一份折叠后的 thread 索引。
///
/// `entries` 走 `Arc`：锁内只需取走一次引用，整表克隆与文件读都放到锁外，任一会话追加
/// 索引时不会阻塞其它会话的索引读取。
struct CachedThreadIndex {
    shards: Vec<ShardStamp>,
    entries: Arc<BTreeMap<String, ThreadIndexEntry>>,
    last_access: u64,
}

/// 进程内 thread 索引增量缓存：热路径只做分片 `stat`，追加写入只读新增尾部字节。
#[derive(Default)]
struct ThreadIndexCache {
    roots: HashMap<PathBuf, CachedThreadIndex>,
    tick: u64,
}

static THREAD_INDEX_CACHE: LazyLock<Mutex<ThreadIndexCache>> =
    LazyLock::new(|| Mutex::new(ThreadIndexCache::default()));

fn stat_shards(paths: &[PathBuf]) -> Result<Vec<ShardStamp>, String> {
    let mut stamps = Vec::with_capacity(paths.len());
    for path in paths {
        let meta = std::fs::metadata(path).map_err(|_| "无法读取 thread 索引元信息".to_owned())?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |elapsed| elapsed.as_nanos());
        stamps.push(ShardStamp {
            path: path.clone(),
            len: meta.len(),
            mtime_ns,
        });
    }
    Ok(stamps)
}

fn read_tail_lines(path: &Path, offset: u64, end: u64) -> Result<(Vec<Vec<u8>>, u64), String> {
    if end <= offset {
        return Ok((Vec::new(), offset));
    }
    let mut file =
        std::fs::File::open(path).map_err(|_| "无法打开 thread 索引增量分片".to_owned())?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|_| "无法定位 thread 索引增量分片".to_owned())?;
    let to_read = usize::try_from(end.saturating_sub(offset)).unwrap_or(0);
    let mut buf = vec![0_u8; to_read];
    let mut filled = 0_usize;
    while filled < to_read {
        let read = file
            .read(&mut buf[filled..])
            .map_err(|_| "无法读取 thread 索引增量分片".to_owned())?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    buf.truncate(filled);
    // 只推进到最后一个完整换行符：避免并发追加写入半行时漏掉补丁。
    let Some(last_nl) = buf.iter().rposition(|byte| *byte == b'\n') else {
        return Ok((Vec::new(), offset));
    };
    let consumed = u64::try_from(last_nl + 1).unwrap_or(0);
    let mut lines = Vec::new();
    for raw in buf[..=last_nl].split(|byte| *byte == b'\n') {
        let trimmed = raw.strip_suffix(b"\r").unwrap_or(raw);
        if !trimmed.is_empty() {
            lines.push(trimmed.to_vec());
        }
    }
    Ok((lines, offset.saturating_add(consumed)))
}

fn apply_raw_lines(entries: &mut BTreeMap<String, ThreadIndexEntry>, lines: Vec<Vec<u8>>) {
    for line in lines {
        if line.is_empty() {
            continue;
        }
        // 坏行只丢这一行的补丁：索引是缓存，不能因为它阻断检索。
        let Ok(patch) = serde_json::from_slice::<ThreadIndexPatch>(&line) else {
            continue;
        };
        apply_patch(entries, patch);
    }
}

fn can_read_incrementally(old: &[ShardStamp], new: &[ShardStamp]) -> bool {
    let Some(old_last_index) = old.len().checked_sub(1) else {
        return false;
    };
    if new.len() < old.len() {
        return false;
    }
    if old[..old_last_index] != new[..old_last_index] {
        return false;
    }
    let old_last = &old[old_last_index];
    let new_last = &new[old_last_index];
    old_last.path == new_last.path
        && new_last.len >= old_last.len
        && (new_last.len > old_last.len || new_last.mtime_ns == old_last.mtime_ns)
}

fn invalidate_cache(path: &Path) {
    let mut cache = THREAD_INDEX_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    cache.roots.remove(path);
}

fn with_cached_entries<R>(
    path: &Path,
    read_entries: impl FnOnce(&BTreeMap<String, ThreadIndexEntry>) -> R,
) -> Result<Option<R>, String> {
    let shard_paths = SHARD_STORE
        .shard_paths(path)
        .map_err(|_| "无法读取 thread 索引".to_owned())?;
    if shard_paths.is_empty() {
        invalidate_cache(path);
        return Ok(None);
    }
    let current_stamps = stat_shards(&shard_paths)?;
    /*
     * 锁内只做「比对 stamp 加取走内存快照」：文件 open/seek/read 与整表克隆一律放到锁外。
     * 任一会话在追加自己的索引时，其它会话的索引读取因此不会被磁盘读挡住。
     */
    let snapshot = {
        let mut cache = THREAD_INDEX_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.tick = cache.tick.saturating_add(1);
        let tick = cache.tick;
        let incremental = cache
            .roots
            .get(path)
            .is_some_and(|cached| can_read_incrementally(&cached.shards, &current_stamps));
        if incremental {
            let cached = cache.roots.get_mut(path).expect("已判定命中缓存");
            cached.last_access = tick;
            Some((Arc::clone(&cached.entries), cached.shards.clone()))
        } else {
            None
        }
    };

    if let Some((entries, cached_stamps)) = snapshot {
        if cached_stamps == current_stamps {
            return Ok(Some(read_entries(entries.as_ref())));
        }
        let old_last_index = cached_stamps.len() - 1;
        let old_last_len = cached_stamps[old_last_index].len;
        let mut updated_stamps = current_stamps;
        let (tail_lines, new_len) = read_tail_lines(
            &updated_stamps[old_last_index].path,
            old_last_len,
            updated_stamps[old_last_index].len,
        )?;
        let mut merged = (*entries).clone();
        apply_raw_lines(&mut merged, tail_lines);
        updated_stamps[old_last_index].len = new_len;
        for stamp in updated_stamps.iter_mut().skip(old_last_index + 1) {
            let (lines, consumed) = read_tail_lines(&stamp.path, 0, stamp.len)?;
            apply_raw_lines(&mut merged, lines);
            stamp.len = consumed;
        }
        let merged = Arc::new(merged);
        install_snapshot(
            path,
            Some(&cached_stamps),
            updated_stamps,
            Arc::clone(&merged),
        );
        return Ok(Some(read_entries(merged.as_ref())));
    }

    // 首次加载或分片发生截断/重写：回退全量读取并刷新缓存。
    let lines = SHARD_STORE
        .read_lines(path)
        .map_err(|_| "无法读取 thread 索引".to_owned())?;
    let mut entries = BTreeMap::<String, ThreadIndexEntry>::new();
    apply_raw_lines(&mut entries, lines);
    let entries = Arc::new(entries);
    let result = read_entries(entries.as_ref());
    install_snapshot(path, None, current_stamps, Arc::clone(&entries));
    Ok(Some(result))
}

/// 短锁安装一份折叠结果，并做容量淘汰。
///
/// `expected` 是这次增量所基于的旧 stamp：缓存已经被别的线程推进得更远时不回退它，
/// 下一次读取会按新 stamp 继续增量，两次结果一致。
fn install_snapshot(
    path: &Path,
    expected: Option<&[ShardStamp]>,
    shards: Vec<ShardStamp>,
    entries: Arc<BTreeMap<String, ThreadIndexEntry>>,
) {
    let mut cache = THREAD_INDEX_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(expected) = expected
        && cache
            .roots
            .get(path)
            .is_some_and(|cached| cached.shards.as_slice() != expected)
    {
        return;
    }
    cache.tick = cache.tick.saturating_add(1);
    let tick = cache.tick;
    if !cache.roots.contains_key(path)
        && cache.roots.len() >= MAX_CACHED_INDEX_ROOTS
        && let Some(evict_key) = cache
            .roots
            .iter()
            .min_by_key(|(_, value)| value.last_access)
            .map(|(key, _)| key.clone())
    {
        cache.roots.remove(&evict_key);
    }
    cache.roots.insert(
        path.to_path_buf(),
        CachedThreadIndex {
            shards,
            entries,
            last_access: tick,
        },
    );
}

/// 索引里的一个 thread 折叠结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadIndexEntry {
    /// Thread ID。
    pub thread_id: String,
    /// 父 thread ID。
    pub parent_thread_id: Option<String>,
    /// Thread 名称。
    pub name: Option<String>,
    /// 子会话来源。
    pub child_origin: Option<String>,
    /// 是否已归档。
    pub archived: bool,
    /// 最近更新时间（毫秒）。
    pub updated_at_ms: u64,
    /// 最近状态。
    pub status: ThreadStatus,
    /// 末轮状态。
    pub last_turn_status: Option<TurnStatus>,
    /// 末轮时间（毫秒）。
    pub last_turn_at_ms: Option<u64>,
    /// provider 名称。
    pub provider: String,
    /// 模型名称。
    pub model: String,
}

/// 索引读取结果：条目与最新活动时间。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadIndexSnapshot {
    /// 全部 thread 条目，按最近更新倒序。
    pub entries: Vec<ThreadIndexEntry>,
    /// 全部条目里最新的 `updated_at_ms`。
    pub max_updated_at_ms: u64,
}

/// 一行索引补丁：只带本次事件改变的字段。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadIndexPatch {
    /// thread ID。
    thread_id: String,
    /// 记录时间。
    at: u64,
    /// 父 thread；`Some(None)` 表示显式无父。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<Option<String>>,
    /// 名称。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<Option<String>>,
    /// 子会话来源。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<Option<String>>,
    /// 是否归档。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archived: Option<bool>,
    /// 状态。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<ThreadStatus>,
    /// 末轮状态。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_turn_status: Option<TurnStatus>,
    /// 末轮时间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_turn_at_ms: Option<u64>,
    /// 删除标记：会话被保留策略清理后写一条，读取时整条移除。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    deleted: bool,
    /// provider。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    /// 模型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
}

impl Default for ThreadIndexEntry {
    fn default() -> Self {
        Self {
            thread_id: String::new(),
            parent_thread_id: None,
            name: None,
            child_origin: None,
            archived: false,
            updated_at_ms: 0,
            status: ThreadStatus::Idle,
            last_turn_status: None,
            last_turn_at_ms: None,
            provider: String::new(),
            model: String::new(),
        }
    }
}

impl JsonlThreadEventStore {
    /// 索引逻辑路径：与 `threads/` 同级，避免被 thread 分片扫描当成事件文件。
    #[must_use]
    pub fn thread_index_path(root: &Path) -> PathBuf {
        Self::path(root)
            .parent()
            .map(|directory| directory.join(THREAD_INDEX_FILE))
            .unwrap_or_else(|| PathBuf::from(THREAD_INDEX_FILE))
    }

    /// 读取索引；索引缺失时返回 `None`，调用方据此回退整表投影。
    ///
    /// 走进程内增量缓存：分片未变时零磁盘读取，追加写入时只读新增尾部字节。
    pub fn read_thread_index(&self, root: &Path) -> Result<Option<ThreadIndexSnapshot>, String> {
        let path = Self::thread_index_path(root);
        with_cached_entries(&path, |map| {
            let mut entries = map.values().cloned().collect::<Vec<_>>();
            entries.sort_by(|left, right| {
                right
                    .updated_at_ms
                    .cmp(&left.updated_at_ms)
                    .then_with(|| left.thread_id.cmp(&right.thread_id))
            });
            let max_updated_at_ms = entries
                .iter()
                .map(|entry| entry.updated_at_ms)
                .max()
                .unwrap_or(0);
            ThreadIndexSnapshot {
                entries,
                max_updated_at_ms,
            }
        })
    }

    /// 按需读取指定一组 `thread_id` 的索引条目，避免整表克隆与排序。
    ///
    /// `thread_ids` 为空时直接返回空表且不触盘。
    pub fn read_thread_index_entries(
        &self,
        root: &Path,
        thread_ids: &[&str],
    ) -> Result<Option<HashMap<String, ThreadIndexEntry>>, String> {
        if thread_ids.is_empty() {
            return Ok(Some(HashMap::new()));
        }
        let path = Self::thread_index_path(root);
        with_cached_entries(&path, |map| {
            let mut found = HashMap::with_capacity(thread_ids.len());
            for id in thread_ids {
                if let Some(entry) = map.get(*id) {
                    found.insert((*id).to_owned(), entry.clone());
                }
            }
            found
        })
    }

    /// 治理压缩：当索引物理体积超过阈值且历史补丁行数远大于活跃条目数时，
    /// 在分片锁内原子折叠为每条 thread 仅留一行最终快照。
    ///
    /// 返回 `Ok(true)` 表示执行了压缩，`Ok(false)` 表示未达阈值而跳过。
    pub fn compact_thread_index_if_needed(
        &self,
        root: &Path,
        min_bytes: u64,
        bloat_ratio: usize,
    ) -> Result<bool, String> {
        let path = Self::thread_index_path(root);
        let shard_paths = SHARD_STORE
            .shard_paths(&path)
            .map_err(|_| "无法读取 thread 索引分片".to_owned())?;
        if shard_paths.is_empty() {
            return Ok(false);
        }
        let total_bytes: u64 = shard_paths
            .iter()
            .filter_map(|shard| std::fs::metadata(shard).ok())
            .map(|meta| meta.len())
            .sum();
        if total_bytes < min_bytes {
            return Ok(false);
        }
        let compacted = SHARD_STORE
            .rewrite_if_changed(&path, |current_lines| {
                let mut entries = BTreeMap::<String, ThreadIndexEntry>::new();
                for line in current_lines {
                    if line.is_empty() {
                        continue;
                    }
                    let Ok(patch) = serde_json::from_slice::<ThreadIndexPatch>(line) else {
                        continue;
                    };
                    apply_patch(&mut entries, patch);
                }
                let threshold = entries.len().saturating_mul(bloat_ratio.max(2)).max(16);
                if current_lines.len() <= threshold {
                    return Ok((false, None));
                }
                let mut compacted_lines = Vec::with_capacity(entries.len());
                for entry in entries.into_values() {
                    let patch = ThreadIndexPatch::from_entry(&entry);
                    let encoded = serde_json::to_vec(&patch).map_err(std::io::Error::other)?;
                    compacted_lines.push(encoded);
                }
                Ok((true, Some(compacted_lines)))
            })
            .map_err(|_| "thread 索引压缩写入失败".to_owned())?;
        if compacted {
            invalidate_cache(&path);
        }
        Ok(compacted)
    }

    /// 从事件流重建索引：先写临时文件再替换，崩溃不会留下半份索引。
    pub fn rebuild_thread_index(&self, root: &Path) -> Result<(), String> {
        let scan = self.scan_all(root)?;
        let mut entries = BTreeMap::<String, ThreadIndexEntry>::new();
        for record in &scan.records {
            if let Some(patch) = index_patch(record) {
                apply_patch(&mut entries, patch);
            }
        }
        let path = Self::thread_index_path(root);
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)
                .map_err(|_| "无法创建 thread 索引目录".to_owned())?;
        }
        let mut body = Vec::new();
        for entry in entries.into_values() {
            let patch = ThreadIndexPatch::from_entry(&entry);
            let line =
                serde_json::to_vec(&patch).map_err(|_| "thread 索引序列化失败".to_owned())?;
            body.extend_from_slice(&line);
            body.push(b'\n');
        }
        let temporary = path.with_extension("tmp");
        std::fs::write(&temporary, &body).map_err(|_| "thread 索引写入失败".to_owned())?;
        std::fs::rename(&temporary, &path).map_err(|_| "thread 索引替换失败".to_owned())?;
        invalidate_cache(&path);
        Ok(())
    }
}

impl ThreadIndexPatch {
    fn from_entry(entry: &ThreadIndexEntry) -> Self {
        Self {
            thread_id: entry.thread_id.clone(),
            at: entry.updated_at_ms,
            parent: Some(entry.parent_thread_id.clone()),
            name: Some(entry.name.clone()),
            origin: Some(entry.child_origin.clone()),
            archived: Some(entry.archived),
            status: Some(entry.status),
            last_turn_status: entry.last_turn_status,
            last_turn_at_ms: entry.last_turn_at_ms,
            provider: Some(entry.provider.clone()),
            model: Some(entry.model.clone()),
            deleted: false,
        }
    }
}

/// 追加一条索引补丁；失败只丢缓存，不影响事件写入本身。
pub(crate) fn append_index_patch(root: &Path, record: &ThreadEventRecord) {
    let Some(patch) = index_patch(record) else {
        return;
    };
    let Ok(line) = serde_json::to_string(&patch) else {
        return;
    };
    let _ = SHARD_STORE.append_line(
        JsonlThreadEventStore::thread_index_path(root),
        line.as_bytes(),
    );
}

/// 会话被清理时同步写一条删除补丁，避免索引留下幽灵条目。
pub(crate) fn append_thread_removed(root: &Path, thread_id: &str) {
    let patch = ThreadIndexPatch {
        thread_id: thread_id.to_owned(),
        at: axon_time::unix_now_ms(),
        parent: None,
        name: None,
        origin: None,
        archived: None,
        status: None,
        last_turn_status: None,
        last_turn_at_ms: None,
        provider: None,
        model: None,
        deleted: true,
    };
    let Ok(line) = serde_json::to_string(&patch) else {
        return;
    };
    let _ = SHARD_STORE.append_line(
        JsonlThreadEventStore::thread_index_path(root),
        line.as_bytes(),
    );
}

fn index_patch(record: &ThreadEventRecord) -> Option<ThreadIndexPatch> {
    let at = record.recorded_at_ms;
    let mut patch = ThreadIndexPatch {
        thread_id: record.thread_id.clone(),
        at,
        parent: None,
        name: None,
        origin: None,
        archived: None,
        status: None,
        last_turn_status: None,
        last_turn_at_ms: None,
        provider: None,
        model: None,
        deleted: false,
    };
    match &record.event {
        ThreadEvent::ThreadStarted {
            parent_thread_id,
            settings,
            ..
        } => {
            patch.parent = Some(parent_thread_id.clone());
            patch.provider = Some(settings.provider.clone());
            patch.model = Some(settings.model.clone());
            patch.status = Some(ThreadStatus::Idle);
        }
        ThreadEvent::TurnStarted { .. } => {
            patch.status = Some(ThreadStatus::Active);
            patch.last_turn_status = Some(TurnStatus::Active);
            patch.last_turn_at_ms = Some(at);
        }
        ThreadEvent::TurnCompleted { turn } => {
            patch.status = Some(if turn.status == TurnStatus::Active {
                ThreadStatus::Active
            } else {
                ThreadStatus::Idle
            });
            patch.last_turn_status = Some(turn.status);
            patch.last_turn_at_ms = Some(turn.completed_at_ms.unwrap_or(at));
        }
        ThreadEvent::TurnFailed { turn_id, .. } => {
            patch.status = Some(ThreadStatus::Idle);
            patch.last_turn_status = Some(TurnStatus::Failed);
            patch.last_turn_at_ms = Some(at);
            let _ = turn_id;
        }
        ThreadEvent::TurnInterrupted { turn_id, .. } => {
            patch.status = Some(ThreadStatus::Idle);
            patch.last_turn_status = Some(TurnStatus::Interrupted);
            patch.last_turn_at_ms = Some(at);
            let _ = turn_id;
        }
        ThreadEvent::ThreadNamed { name } => {
            patch.name = Some(name.clone());
        }
        ThreadEvent::ThreadAnnotated { child_origin } => {
            patch.origin = Some(child_origin.clone());
        }
        ThreadEvent::ThreadArchived => {
            patch.archived = Some(true);
            patch.status = Some(ThreadStatus::Archived);
        }
        ThreadEvent::ThreadUnarchived => {
            patch.archived = Some(false);
            patch.status = Some(ThreadStatus::Idle);
        }
        ThreadEvent::ThreadClosed => {
            patch.status = Some(ThreadStatus::NotLoaded);
        }
        // 纯噪声事件不写索引：只有会话级标量变化才值得一行，否则索引会随 item 数量膨胀。
        ThreadEvent::TurnItemsAppended { .. }
        | ThreadEvent::TurnMetadataPatched { .. }
        | ThreadEvent::ToolResultsFolded { .. }
        | ThreadEvent::ThreadResumed
        | ThreadEvent::ThreadCompacted { .. }
        | ThreadEvent::ThreadCheckpoint { .. }
        | ThreadEvent::ThreadForked { .. } => return None,
    }
    Some(patch)
}

fn apply_patch(entries: &mut BTreeMap<String, ThreadIndexEntry>, patch: ThreadIndexPatch) {
    if patch.deleted {
        entries.remove(&patch.thread_id);
        return;
    }
    let entry = entries
        .entry(patch.thread_id.clone())
        .or_insert_with(|| ThreadIndexEntry {
            thread_id: patch.thread_id.clone(),
            status: ThreadStatus::Idle,
            ..ThreadIndexEntry::default()
        });
    if let Some(parent) = patch.parent {
        entry.parent_thread_id = parent;
    }
    if let Some(name) = patch.name {
        entry.name = name;
    }
    if let Some(origin) = patch.origin {
        entry.child_origin = origin;
    }
    if let Some(archived) = patch.archived {
        entry.archived = archived;
    }
    if let Some(status) = patch.status {
        entry.status = status;
    }
    if let Some(last_turn_status) = patch.last_turn_status {
        entry.last_turn_status = Some(last_turn_status);
    }
    if let Some(last_turn_at_ms) = patch.last_turn_at_ms {
        entry.last_turn_at_ms = Some(last_turn_at_ms);
    }
    if let Some(provider) = patch.provider {
        entry.provider = provider;
    }
    if let Some(model) = patch.model {
        entry.model = model;
    }
    entry.updated_at_ms = entry.updated_at_ms.max(patch.at);
}
