//! `MemoryLibrary`：单个物理卡片库（Personal 库或某个 Workspace 库）的权威读写与治理入口。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use axon_domain::{AxonError, AxonResult};

use crate::card::codec::serialize_card_markdown;
use crate::card::types::{
    CARD_BODY_MAX_CHARS, CardDiagnostic, CardEmbeddingStatus, CardWriteDraft, CardWriteOutcome,
    MemoryCard, is_personal_kind, origin_for_kind,
};
use crate::embedding::MemoryVectorStore;
use crate::library_card_ops::{
    allocate_id_and_uri, apply_optional_fields, normalize_library_root, normalize_tags,
    relative_card_path, scan_cards_into, validate_draft,
};
use crate::retrieval::pipeline_types::OverlayState;
use crate::retrieval::sidecar_snapshot::IndexSnapshot;
use crate::storage::fs_atomic::{FileWriteLock, atomic_write_bytes, ensure_library_layout};
use crate::storage::watcher::ExternalCardWatcher;
use arc_swap::{ArcSwap, ArcSwapOption};

pub use crate::library_query::{CardLineage, LibrarySummary};

/// 卡片表快照（不可变条目共享 `Arc`，增量更新零深拷贝历史卡片正文）。
#[derive(Debug, Clone, Default)]
pub struct CardTableSnapshot {
    /// 路径到卡片与向量状态的映射（BTreeMap 保证遍历顺序稳定）。
    pub cards_by_path: BTreeMap<PathBuf, Arc<(MemoryCard, CardEmbeddingStatus)>>,
    /// 卡片 ID 到路径索引。
    pub id_to_path: HashMap<u64, PathBuf>,
    /// 卡片 URI 到路径索引。
    pub uri_to_path: HashMap<String, PathBuf>,
    /// 被替代旧 URI 到新卡路径索引。
    pub superseded_uri_map: HashMap<String, PathBuf>,
    /// 按 `card_id` 直接索引的卡片引用（O(1) 查询，避免 uri -> path -> BTreeMap 二次字符串比较）。
    pub by_id: HashMap<u64, Arc<(MemoryCard, CardEmbeddingStatus)>>,
    /// 按 `uri` 直接索引的卡片引用（O(1) 查询）。
    pub by_uri: HashMap<String, Arc<(MemoryCard, CardEmbeddingStatus)>>,
}

impl CardTableSnapshot {
    /// 按 ID 查卡片。
    pub fn find_by_id(&self, card_id: u64) -> Option<&(MemoryCard, CardEmbeddingStatus)> {
        self.by_id.get(&card_id).map(|entry| entry.as_ref())
    }

    /// 按 URI 查卡片。
    pub fn find_by_uri(&self, uri: &str) -> Option<&(MemoryCard, CardEmbeddingStatus)> {
        self.by_uri.get(uri).map(|entry| entry.as_ref())
    }

    /// 浅拷贝索引外壳与条目 `Arc`（零深拷贝卡片正文）。
    pub fn shallow_clone(&self) -> Self {
        Self {
            cards_by_path: self.cards_by_path.clone(),
            id_to_path: self.id_to_path.clone(),
            uri_to_path: self.uri_to_path.clone(),
            superseded_uri_map: self.superseded_uri_map.clone(),
            by_id: self.by_id.clone(),
            by_uri: self.by_uri.clone(),
        }
    }

    /// 插入一张卡片并同步维护 ID / URI 索引。
    pub fn insert_card_shared(
        &mut self,
        path: PathBuf,
        card: MemoryCard,
        status: CardEmbeddingStatus,
    ) {
        self.id_to_path.insert(card.card_id, path.clone());
        self.uri_to_path.insert(card.uri.clone(), path.clone());
        let entry = Arc::new((card, status));
        self.by_id.insert(entry.0.card_id, Arc::clone(&entry));
        self.by_uri.insert(entry.0.uri.clone(), Arc::clone(&entry));
        self.cards_by_path.insert(path, entry);
    }

    /// 移除指定路径卡片并同步清理索引。
    pub fn remove_card_shared(&mut self, path: &Path) {
        if let Some(entry) = self.cards_by_path.remove(path) {
            let (card, _) = entry.as_ref();
            if self.id_to_path.get(&card.card_id).map(PathBuf::as_path) == Some(path) {
                self.id_to_path.remove(&card.card_id);
            }
            if self.uri_to_path.get(&card.uri).map(PathBuf::as_path) == Some(path) {
                self.uri_to_path.remove(&card.uri);
            }
            if self
                .by_id
                .get(&card.card_id)
                .is_some_and(|e| Arc::ptr_eq(e, &entry))
            {
                self.by_id.remove(&card.card_id);
            }
            if self
                .by_uri
                .get(&card.uri)
                .is_some_and(|e| Arc::ptr_eq(e, &entry))
            {
                self.by_uri.remove(&card.uri);
            }
        }
    }

    /// 判断卡片是否已被其它活跃卡替代。
    pub fn is_superseded(&self, card: &MemoryCard) -> bool {
        self.superseded_uri_map.contains_key(&card.uri)
    }

    /// 返回替代该卡的最新活跃卡。
    pub fn superseding_card(&self, card: &MemoryCard) -> Option<&MemoryCard> {
        let path = self.superseded_uri_map.get(&card.uri)?;
        self.cards_by_path.get(path).map(|entry| &entry.0)
    }

    /// 重建替代关系索引。
    pub fn rebuild_relations(&mut self) {
        self.superseded_uri_map.clear();
        let active_cards: Vec<(&Path, &MemoryCard)> = self
            .cards_by_path
            .iter()
            .filter(|(_, entry)| !entry.0.archived)
            .map(|(p, entry)| (p.as_path(), &entry.0))
            .collect();
        for (path, card) in active_cards {
            for old_uri in &card.supersedes {
                let should_replace = self
                    .superseded_uri_map
                    .get(old_uri)
                    .and_then(|existing_path| self.cards_by_path.get(existing_path))
                    .map(|entry| &entry.0)
                    .is_none_or(|existing_card| card.updated_at_ms >= existing_card.updated_at_ms);
                if should_replace {
                    self.superseded_uri_map
                        .insert(old_uri.clone(), path.to_path_buf());
                }
            }
        }
    }
}

/// 单库运行态。
pub struct LibraryRuntime {
    /// 物理库根目录。
    pub library_root: PathBuf,
    /// 是否属于 Personal 库。
    pub is_personal: bool,
    pub(crate) table: RwLock<Arc<CardTableSnapshot>>,
    pub(crate) index_dirty: AtomicBool,
    pub(crate) diagnostics: RwLock<Vec<CardDiagnostic>>,
    pub(crate) refresh_state: Mutex<crate::library_refresh::RefreshState>,
    pub(crate) cards_dir: PathBuf,
    watcher: Mutex<Option<ExternalCardWatcher>>,
    pub(crate) sidecar: ArcSwapOption<IndexSnapshot>,
    pub(crate) overlay: ArcSwap<OverlayState>,
    pub(crate) overlay_lock: Mutex<()>,
    pub(crate) compact_lock: Mutex<()>,
    pub(crate) vector_store_ref: RwLock<Option<Arc<MemoryVectorStore>>>,
    pub(crate) compact_inflight: AtomicBool,
    pub(crate) self_weak: OnceLock<Weak<LibraryRuntime>>,
    pub(crate) table_revision: AtomicU64,
    pub(crate) sidecar_epoch: AtomicU64,
    pub(crate) reconciled_key: AtomicU64,
    pub(crate) sidecar_check: Mutex<crate::library_refresh::SidecarCheckState>,
    pub(crate) refresh_in_progress: AtomicBool,
}

impl std::fmt::Debug for LibraryRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibraryRuntime")
            .field("library_root", &self.library_root)
            .field("is_personal", &self.is_personal)
            .finish_non_exhaustive()
    }
}

impl LibraryRuntime {
    /// 打开库并扫描卡片（缺目录自动创建骨架与 `.gitignore`）。
    pub fn open(library_root: PathBuf, is_personal: bool) -> AxonResult<Arc<Self>> {
        let library_root = normalize_library_root(&library_root);
        ensure_library_layout(&library_root, is_personal)?;
        let cards_dir = library_root.join("cards");
        let initial_stamps = crate::library_refresh::scan_visible_stamps(&cards_dir);
        let mut snapshot = CardTableSnapshot::default();
        let mut diagnostics = Vec::new();
        scan_cards_into(&library_root, &mut snapshot, &mut diagnostics);
        snapshot.rebuild_relations();

        let runtime = Arc::new(Self {
            library_root: library_root.clone(),
            is_personal,
            table: RwLock::new(Arc::new(snapshot)),
            index_dirty: AtomicBool::new(false),
            diagnostics: RwLock::new(diagnostics),
            refresh_state: Mutex::new(crate::library_refresh::RefreshState {
                last_refresh_ms: crate::library_refresh::now_ms(),
                known: initial_stamps,
            }),
            cards_dir,
            watcher: Mutex::new(None),
            sidecar: ArcSwapOption::from(None),
            overlay: ArcSwap::from_pointee(OverlayState::default()),
            overlay_lock: Mutex::new(()),
            compact_lock: Mutex::new(()),
            vector_store_ref: RwLock::new(None),
            compact_inflight: AtomicBool::new(false),
            self_weak: OnceLock::new(),
            table_revision: AtomicU64::new(1),
            sidecar_epoch: AtomicU64::new(1),
            reconciled_key: AtomicU64::new(u64::MAX),
            sidecar_check: Mutex::new(crate::library_refresh::SidecarCheckState::default()),
            refresh_in_progress: AtomicBool::new(false),
        });

        let _ = runtime.self_weak.set(Arc::downgrade(&runtime));
        match IndexSnapshot::open_from_current(&library_root) {
            Ok(Some(snap)) => {
                runtime.sidecar.store(Some(Arc::new(snap)));
                runtime.bump_sidecar_epoch();
            }
            Ok(None) => {}
            Err(_) => {
                let _ = std::fs::remove_file(library_root.join(".index").join("CURRENT"));
            }
        }

        let weak_rt = Arc::downgrade(&runtime);
        if let Ok(watcher) = ExternalCardWatcher::start(&library_root, move |upserts, _, diags| {
            if let Some(rt) = weak_rt.upgrade() {
                rt.apply_watcher_delta(upserts, diags);
            }
        }) && let Ok(mut slot) = runtime.watcher.lock()
        {
            *slot = Some(watcher);
        }
        crate::library_refresh::spawn_background_sync(&runtime);
        Ok(runtime)
    }

    pub(crate) fn current_overlay_key(&self) -> u64 {
        let rev = self.table_revision.load(Ordering::Acquire);
        let epoch = self.sidecar_epoch.load(Ordering::Acquire);
        (rev << 32) | (epoch & 0xFFFF_FFFF)
    }

    pub(crate) fn bump_table_revision(&self) {
        self.table_revision.fetch_add(1, Ordering::AcqRel);
        self.reconciled_key.store(u64::MAX, Ordering::Release);
    }

    pub(crate) fn bump_sidecar_epoch(&self) {
        self.sidecar_epoch.fetch_add(1, Ordering::AcqRel);
        self.reconciled_key.store(u64::MAX, Ordering::Release);
    }

    /// 当前只读卡片表快照（纯内存读取，不在搜索热路径做文件系统扫描）。
    #[must_use]
    pub fn snapshot(&self) -> Arc<CardTableSnapshot> {
        self.schedule_disk_refresh();
        self.read_snapshot()
    }

    pub(crate) fn read_snapshot(&self) -> Arc<CardTableSnapshot> {
        self.table
            .read()
            .map(|guard| Arc::clone(&guard))
            .unwrap_or_else(|_| Arc::new(CardTableSnapshot::default()))
    }

    /// 挂载 `MemoryHub` 的共享向量库，供侧车构建与向量检索读取。
    pub fn attach_vector_store(&self, store: Arc<MemoryVectorStore>) {
        if let Ok(mut guard) = self.vector_store_ref.write() {
            *guard = Some(store);
        }
    }

    pub(crate) fn replace_table(&self, snapshot: CardTableSnapshot) {
        if let Ok(mut guard) = self.table.write() {
            *guard = Arc::new(snapshot);
        }
        self.index_dirty.store(true, Ordering::Relaxed);
        self.bump_table_revision();
        self.reconcile_overlay_if_needed_fast();
        self.maybe_spawn_background_compact(64);
    }

    fn apply_watcher_delta(
        &self,
        upserts: Vec<(PathBuf, MemoryCard, CardEmbeddingStatus)>,
        diagnostics: Vec<CardDiagnostic>,
    ) {
        let _ = upserts;
        if let Ok(mut d) = self.diagnostics.write() {
            for diag in diagnostics {
                if !d.iter().any(|item| {
                    item.relative_path == diag.relative_path && item.message == diag.message
                }) {
                    d.push(diag);
                }
            }
        }
        self.schedule_disk_refresh();
    }

    /// 写入新卡（含同 summary 合并与 `supersedes_ids` 替代）。
    pub fn write_card(
        self: &Arc<Self>,
        draft: CardWriteDraft,
        now_ms: u64,
        user_ref: Option<String>,
        namespace_ref: &str,
        workspace_root: Option<PathBuf>,
        embedding_enabled: bool,
    ) -> AxonResult<CardWriteOutcome> {
        validate_draft(&draft)?;
        let _guard = FileWriteLock::acquire(&self.library_root.join(".index"), "write")?;
        self.refresh_from_disk(true)?;
        let mut next = self.read_snapshot().shallow_clone();

        let canonical_summary = draft.summary.trim();
        let duplicate_path = next.cards_by_path.iter().find_map(|(path, entry)| {
            let card = &entry.0;
            (card.namespace_ref == namespace_ref
                && card.kind == draft.kind
                && !card.archived
                && !next.is_superseded(card)
                && card.summary == canonical_summary
                && !draft.supersedes_ids.contains(&card.card_id))
            .then(|| path.clone())
        });

        let mut supersedes_uris: Vec<String> = Vec::new();
        for old_id in &draft.supersedes_ids {
            if let Some((old_card, _)) = next.find_by_id(*old_id)
                && !supersedes_uris.contains(&old_card.uri)
            {
                supersedes_uris.push(old_card.uri.clone());
            }
        }

        let (card, path, merged_existing, prior_status) = if let Some(dup_path) = duplicate_path {
            let (existing, status) = next
                .cards_by_path
                .get(&dup_path)
                .map(|entry| (entry.0.clone(), entry.1))
                .ok_or_else(|| AxonError::memory_persistence("重复卡片索引不存在"))?;
            let mut updated = existing;
            if !updated
                .evidence
                .lines()
                .any(|line| line == draft.evidence.trim())
            {
                updated.evidence =
                    format!("{}\n{}", updated.evidence.trim(), draft.evidence.trim())
                        .trim()
                        .to_owned();
            }
            apply_optional_fields(&mut updated, &draft);
            for uri in &supersedes_uris {
                if !updated.supersedes.contains(uri) {
                    updated.supersedes.push(uri.clone());
                }
            }
            updated.updated_at_ms = now_ms;
            (updated, dup_path, true, status)
        } else {
            let (uri, card_id) =
                allocate_id_and_uri(&next, self.is_personal, &draft, namespace_ref);
            let rel = relative_card_path(draft.kind, &draft, card_id);
            let full_path = self.library_root.join(&rel);
            let card = MemoryCard {
                card_id,
                uri,
                title: draft.title.as_deref().unwrap_or("").trim().to_owned(),
                summary: canonical_summary.to_owned(),
                trigger_cue: draft.trigger_cue.as_deref().unwrap_or("").trim().to_owned(),
                kind: draft.kind,
                tags: normalize_tags(draft.tags.clone()),
                archived: false,
                confidence_bp: draft.confidence_bp.min(10_000),
                importance_bp: draft.importance_bp.min(10_000),
                supersedes: supersedes_uris,
                superseded_by: None,
                namespace_ref: namespace_ref.to_owned(),
                workspace_root: if is_personal_kind(draft.kind) {
                    None
                } else {
                    workspace_root
                },
                user_ref: if is_personal_kind(draft.kind) {
                    user_ref
                } else {
                    None
                },
                source_origin: origin_for_kind(draft.kind),
                source_session: draft.source_session.clone(),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                palace_anchor: draft.palace_anchor,
                depends_on: draft
                    .depends_on
                    .iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| s.starts_with("mem://"))
                    .collect(),
                evidence: draft.evidence.trim().to_owned(),
                body: draft
                    .body
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .chars()
                    .take(CARD_BODY_MAX_CHARS)
                    .collect(),
                library_root: self.library_root.clone(),
                relative_path: rel,
            };
            (card, full_path, false, CardEmbeddingStatus::Disabled)
        };

        let initial_status = if merged_existing && prior_status == CardEmbeddingStatus::Ready {
            CardEmbeddingStatus::Ready
        } else if embedding_enabled {
            CardEmbeddingStatus::Queued
        } else {
            CardEmbeddingStatus::Disabled
        };
        atomic_write_bytes(
            &path,
            serialize_card_markdown(&card, initial_status).as_bytes(),
        )?;

        next.insert_card_shared(path.clone(), card.clone(), initial_status);
        self.index_dirty.store(true, Ordering::Relaxed);
        next.rebuild_relations();

        // 附带把旧卡 archived 落盘（幂等优化；即使失败也不影响新卡 supersedes 已保证旧卡退出召回）。
        let mut superseded_ids = Vec::new();
        for old_uri in &card.supersedes {
            if let Some(old_path) = next.uri_to_path.get(old_uri).cloned()
                && let Some(entry) = next.cards_by_path.get(&old_path).cloned()
            {
                let old_status = entry.1;
                let mut old_updated = entry.0.clone();
                old_updated.archived = true;
                old_updated.superseded_by = Some(card.uri.clone());
                old_updated.updated_at_ms = now_ms;
                let old_id = old_updated.card_id;
                if atomic_write_bytes(
                    &old_path,
                    serialize_card_markdown(&old_updated, old_status).as_bytes(),
                )
                .is_ok()
                {
                    next.insert_card_shared(old_path.clone(), old_updated, old_status);
                    self.update_known_stamp(&old_path);
                }
                superseded_ids.push(old_id);
            }
        }
        next.rebuild_relations();

        self.replace_table(next);
        self.update_known_stamp(&path);

        Ok(CardWriteOutcome {
            card,
            superseded_ids,
            merged_existing,
            embedding_status: initial_status,
            embedding_reason: None,
        })
    }

    /// 原地修订卡片（保持 `card_id` 与 `uri` 不变）。
    pub fn revise_card(
        &self,
        card_id: u64,
        draft: &CardWriteDraft,
        now_ms: u64,
    ) -> AxonResult<MemoryCard> {
        validate_draft(draft)?;
        let _guard = FileWriteLock::acquire(&self.library_root.join(".index"), "write")?;
        self.refresh_from_disk(true)?;
        let mut next = self.read_snapshot().shallow_clone();
        let path = next
            .id_to_path
            .get(&card_id)
            .cloned()
            .ok_or_else(|| AxonError::memory_persistence(format!("卡片不存在: {card_id}")))?;
        let (existing, status) = next
            .find_by_id(card_id)
            .map(|(c, s)| (c.clone(), *s))
            .ok_or_else(|| AxonError::memory_persistence("卡片索引失效"))?;
        if draft.kind != existing.kind {
            return Err(AxonError::invalid_input("修订模式不允许改变记忆类型"));
        }
        let mut updated = existing;
        updated.summary = draft.summary.trim().to_owned();
        updated.evidence = draft.evidence.trim().to_owned();
        apply_optional_fields(&mut updated, draft);
        updated.tags = normalize_tags(draft.tags.clone());
        updated.body = draft
            .body
            .as_deref()
            .unwrap_or("")
            .trim()
            .chars()
            .take(CARD_BODY_MAX_CHARS)
            .collect();
        updated.updated_at_ms = now_ms;
        atomic_write_bytes(&path, serialize_card_markdown(&updated, status).as_bytes())?;
        next.insert_card_shared(path.clone(), updated.clone(), status);
        next.rebuild_relations();
        self.replace_table(next);
        self.update_known_stamp(&path);
        Ok(updated)
    }

    /// 归档 / 取消归档。
    pub fn set_archived(
        &self,
        card_id: u64,
        archived: bool,
        now_ms: u64,
    ) -> AxonResult<MemoryCard> {
        self.mutate_card(card_id, now_ms, |card| {
            card.archived = archived;
        })
    }

    /// 物理删除 `.md`（不可恢复）。
    pub fn delete_card(&self, card_id: u64) -> AxonResult<()> {
        let _guard = FileWriteLock::acquire(&self.library_root.join(".index"), "write")?;
        self.refresh_from_disk(true)?;
        let mut next = self.read_snapshot().shallow_clone();
        let path = next
            .id_to_path
            .get(&card_id)
            .cloned()
            .ok_or_else(|| AxonError::memory_persistence(format!("卡片不存在: {card_id}")))?;
        if path.exists() {
            std::fs::remove_file(&path)
                .map_err(|e| AxonError::memory_persistence(format!("删除卡片失败: {e}")))?;
        }
        next.remove_card_shared(&path);
        if let Ok(mut g) = self.refresh_state.lock() {
            g.known.remove(&path);
        }
        next.rebuild_relations();
        self.replace_table(next);
        Ok(())
    }

    /// 遗忘：移入 `.trash/`（退出召回与所有列表，30 天内可由管理员恢复文件）。
    pub fn forget_card(&self, card_id: u64, now_ms: u64) -> AxonResult<()> {
        let _guard = FileWriteLock::acquire(&self.library_root.join(".index"), "write")?;
        self.refresh_from_disk(true)?;
        let mut next = self.read_snapshot().shallow_clone();
        let path = next
            .id_to_path
            .get(&card_id)
            .cloned()
            .ok_or_else(|| AxonError::memory_persistence(format!("卡片不存在: {card_id}")))?;
        let trash_dir = self.library_root.join(".trash");
        std::fs::create_dir_all(&trash_dir)
            .map_err(|e| AxonError::memory_persistence(format!("创建回收目录失败: {e}")))?;
        let trash_path = trash_dir.join(format!("{now_ms}-{card_id}.md"));
        if path.exists() {
            std::fs::rename(&path, &trash_path)
                .map_err(|e| AxonError::memory_persistence(format!("移入回收目录失败: {e}")))?;
        }
        next.remove_card_shared(&path);
        if let Ok(mut g) = self.refresh_state.lock() {
            g.known.remove(&path);
        }
        next.rebuild_relations();
        self.replace_table(next);
        Ok(())
    }

    fn mutate_card<F>(&self, card_id: u64, now_ms: u64, mutate: F) -> AxonResult<MemoryCard>
    where
        F: FnOnce(&mut MemoryCard),
    {
        let _guard = FileWriteLock::acquire(&self.library_root.join(".index"), "write")?;
        self.refresh_from_disk(true)?;
        let mut next = self.read_snapshot().shallow_clone();
        let path = next
            .id_to_path
            .get(&card_id)
            .cloned()
            .ok_or_else(|| AxonError::memory_persistence(format!("卡片不存在: {card_id}")))?;
        let (existing, status) = next
            .find_by_id(card_id)
            .map(|(c, s)| (c.clone(), *s))
            .ok_or_else(|| AxonError::memory_persistence("卡片索引失效"))?;
        let mut updated = existing;
        mutate(&mut updated);
        updated.updated_at_ms = now_ms;
        atomic_write_bytes(&path, serialize_card_markdown(&updated, status).as_bytes())?;
        next.insert_card_shared(path.clone(), updated.clone(), status);
        next.rebuild_relations();
        self.replace_table(next);
        self.update_known_stamp(&path);
        Ok(updated)
    }

    pub(crate) fn update_embedding_status(&self, card_id: u64, status: CardEmbeddingStatus) {
        let Ok(_guard) = FileWriteLock::acquire(&self.library_root.join(".index"), "write") else {
            return;
        };
        let _ = self.refresh_from_disk(true);
        let mut next = self.read_snapshot().shallow_clone();
        if let Some(path) = next.id_to_path.get(&card_id).cloned()
            && let Some((card, cur)) = next.find_by_id(card_id)
            && *cur != status
        {
            let _ = atomic_write_bytes(&path, serialize_card_markdown(card, status).as_bytes());
            self.update_known_stamp(&path);
            next.insert_card_shared(path, card.clone(), status);
            self.replace_table(next);
        }
    }

    /// 清理超过 30 天的 `.trash/` 文件。
    pub fn maintain(&self, now_ms: u64) -> usize {
        let _ = now_ms;
        const TRASH_TTL_MS: u64 = 30 * 24 * 3_600 * 1_000;
        let mut removed = 0usize;
        if let Ok(entries) = std::fs::read_dir(self.library_root.join(".trash")) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata()
                    && let Ok(modified) = meta.modified()
                    && let Ok(elapsed) = modified.elapsed()
                    && elapsed.as_millis() as u64 > TRASH_TTL_MS
                    && std::fs::remove_file(entry.path()).is_ok()
                {
                    removed += 1;
                }
            }
        }
        removed
    }
}
