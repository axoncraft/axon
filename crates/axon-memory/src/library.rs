//! `MemoryLibrary`：单个物理卡片库（Personal 库或某个 Workspace 库）的权威读写与治理入口。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use axon_domain::{AxonError, AxonResult, MemoryKind};
use sha2::{Digest, Sha256};

use crate::card::codec::{read_card_file, serialize_card_markdown};
use crate::card::types::{
    CARD_BODY_MAX_CHARS, CardDiagnostic, CardEmbeddingStatus, CardWriteDraft, CardWriteOutcome,
    MemoryCard, is_personal_kind, origin_for_kind,
};
use crate::library_card_ops::{
    allocate_id_and_uri, apply_optional_fields, normalize_library_root, normalize_tags,
    read_palace_documents, relative_card_path, scan_cards_into, validate_draft,
};
use crate::storage::fs_atomic::{FileWriteLock, atomic_write_bytes, ensure_library_layout};
use crate::storage::watcher::ExternalCardWatcher;

pub use crate::library_query::{CardLineage, LibrarySummary};

/// 卡片表快照（读路径直接克隆 Arc，无锁并发）。
#[derive(Debug, Clone, Default)]
pub struct CardTableSnapshot {
    /// 路径到卡片与向量状态的映射（BTreeMap 保证遍历顺序稳定）。
    pub cards_by_path: BTreeMap<PathBuf, (MemoryCard, CardEmbeddingStatus)>,
    /// 卡片 ID 到路径索引。
    pub id_to_path: HashMap<u64, PathBuf>,
    /// 卡片 URI 到路径索引。
    pub uri_to_path: HashMap<String, PathBuf>,
    /// 被替代旧 URI 到新卡路径索引。
    pub superseded_uri_map: HashMap<String, PathBuf>,
}

impl CardTableSnapshot {
    /// 按 ID 查卡片。
    pub fn find_by_id(&self, card_id: u64) -> Option<&(MemoryCard, CardEmbeddingStatus)> {
        let path = self.id_to_path.get(&card_id)?;
        self.cards_by_path.get(path)
    }

    /// 按 URI 查卡片。
    pub fn find_by_uri(&self, uri: &str) -> Option<&(MemoryCard, CardEmbeddingStatus)> {
        let path = self.uri_to_path.get(uri)?;
        self.cards_by_path.get(path)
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
            .filter(|(_, (card, _))| !card.archived)
            .map(|(p, (c, _))| (p.as_path(), c))
            .collect();
        for (path, card) in active_cards {
            for old_uri in &card.supersedes {
                let should_replace = self
                    .superseded_uri_map
                    .get(old_uri)
                    .and_then(|existing_path| self.cards_by_path.get(existing_path))
                    .is_none_or(|(existing_card, _)| {
                        card.updated_at_ms >= existing_card.updated_at_ms
                    });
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
    pub(crate) index_dirty: std::sync::atomic::AtomicBool,
    pub(crate) diagnostics: RwLock<Vec<CardDiagnostic>>,
    pub(crate) refresh_state: Mutex<crate::library_refresh::RefreshState>,
    pub(crate) cards_dir: PathBuf,
    watcher: Mutex<Option<ExternalCardWatcher>>,
}

impl std::fmt::Debug for LibraryRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibraryRuntime")
            .field("library_root", &self.library_root)
            .field("is_personal", &self.is_personal)
            .finish_non_exhaustive()
    }
}

use std::sync::Mutex;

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
            index_dirty: std::sync::atomic::AtomicBool::new(false),
            diagnostics: RwLock::new(diagnostics),
            refresh_state: Mutex::new(crate::library_refresh::RefreshState {
                last_refresh_ms: crate::library_refresh::now_ms(),
                known: initial_stamps,
            }),
            cards_dir,
            watcher: Mutex::new(None),
        });

        let weak_rt = Arc::downgrade(&runtime);
        if let Ok(watcher) = ExternalCardWatcher::start(&library_root, move |upserts, _, diags| {
            if let Some(rt) = weak_rt.upgrade() {
                rt.apply_watcher_delta(upserts, diags);
            }
        }) && let Ok(mut slot) = runtime.watcher.lock()
        {
            *slot = Some(watcher);
        }
        Ok(runtime)
    }

    /// 当前只读卡片表快照。
    #[must_use]
    pub fn snapshot(&self) -> Arc<CardTableSnapshot> {
        let _ = self.refresh_from_disk(false);
        self.read_snapshot()
    }

    pub(crate) fn read_snapshot(&self) -> Arc<CardTableSnapshot> {
        self.table
            .read()
            .map(|guard| Arc::clone(&guard))
            .unwrap_or_else(|_| Arc::new(CardTableSnapshot::default()))
    }

    pub(crate) fn replace_table(&self, snapshot: CardTableSnapshot) {
        if let Ok(mut guard) = self.table.write() {
            *guard = Arc::new(snapshot);
        }
        self.index_dirty
            .store(true, std::sync::atomic::Ordering::Relaxed);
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
        let _ = self.refresh_from_disk(true);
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
        let mut next = (*self.snapshot()).clone();

        let canonical_summary = draft.summary.trim();
        let duplicate_path = next.cards_by_path.iter().find_map(|(path, (card, _))| {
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
                .cloned()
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

        next.cards_by_path
            .insert(path.clone(), (card.clone(), initial_status));
        next.id_to_path.insert(card.card_id, path.clone());
        next.uri_to_path.insert(card.uri.clone(), path.clone());
        next.rebuild_relations();

        // 附带把旧卡 archived 落盘（幂等优化；即使失败也不影响新卡 supersedes 已保证旧卡退出召回）。
        let mut superseded_ids = Vec::new();
        for old_uri in &card.supersedes {
            if let Some(old_path) = next.uri_to_path.get(old_uri).cloned()
                && let Some((old_card, old_status)) = next.cards_by_path.get(&old_path).cloned()
            {
                let mut old_updated = old_card;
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
                    next.cards_by_path
                        .insert(old_path, (old_updated, old_status));
                }
                superseded_ids.push(old_id);
            }
        }
        next.rebuild_relations();

        self.replace_table(next);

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
        let mut next = (*self.snapshot()).clone();
        let path = next
            .id_to_path
            .get(&card_id)
            .cloned()
            .ok_or_else(|| AxonError::memory_persistence(format!("卡片不存在: {card_id}")))?;
        let (existing, status) = next
            .cards_by_path
            .get(&path)
            .cloned()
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
        next.cards_by_path.insert(path, (updated.clone(), status));
        self.replace_table(next);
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
        let mut next = (*self.snapshot()).clone();
        let path = next
            .id_to_path
            .get(&card_id)
            .cloned()
            .ok_or_else(|| AxonError::memory_persistence(format!("卡片不存在: {card_id}")))?;
        if path.exists() {
            std::fs::remove_file(&path)
                .map_err(|e| AxonError::memory_persistence(format!("删除卡片失败: {e}")))?;
        }
        if let Some((card, _)) = next.cards_by_path.remove(&path) {
            next.id_to_path.remove(&card.card_id);
            next.uri_to_path.remove(&card.uri);
        }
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
        let mut next = (*self.snapshot()).clone();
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
        if let Some((card, _)) = next.cards_by_path.remove(&path) {
            next.id_to_path.remove(&card.card_id);
            next.uri_to_path.remove(&card.uri);
        }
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
        let mut next = (*self.snapshot()).clone();
        let path = next
            .id_to_path
            .get(&card_id)
            .cloned()
            .ok_or_else(|| AxonError::memory_persistence(format!("卡片不存在: {card_id}")))?;
        let (existing, status) = next
            .cards_by_path
            .get(&path)
            .cloned()
            .ok_or_else(|| AxonError::memory_persistence("卡片索引失效"))?;
        let mut updated = existing;
        mutate(&mut updated);
        updated.updated_at_ms = now_ms;
        atomic_write_bytes(&path, serialize_card_markdown(&updated, status).as_bytes())?;
        next.cards_by_path.insert(path, (updated.clone(), status));
        next.rebuild_relations();
        self.replace_table(next);
        Ok(updated)
    }

    pub(crate) fn update_embedding_status(&self, card_id: u64, status: CardEmbeddingStatus) {
        let Ok(_guard) = FileWriteLock::acquire(&self.library_root.join(".index"), "write") else {
            return;
        };
        let _ = self.refresh_from_disk(true);
        let mut next = (*self.snapshot()).clone();
        if let Some(path) = next.id_to_path.get(&card_id).cloned()
            && let Some((card, cur)) = next.cards_by_path.get(&path).cloned()
            && cur != status
        {
            let _ = atomic_write_bytes(&path, serialize_card_markdown(&card, status).as_bytes());
            if let Ok(mut g) = self.refresh_state.lock()
                && let Some(stamp) = crate::library_refresh::file_stamp_of(&path)
            {
                g.known.insert(path.clone(), stamp);
            }
            next.cards_by_path.insert(path, (card, status));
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
