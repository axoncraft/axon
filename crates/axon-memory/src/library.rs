//! `MemoryLibrary`：单个物理卡片库（Personal 库或某个 Workspace 库）的权威读写与治理入口。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock, Weak};

use axon_domain::{AxonError, AxonResult};

use crate::card::codec::serialize_card_markdown;
use crate::card::types::{
    CARD_BODY_MAX_CHARS, CardDiagnostic, CardEmbeddingStatus, CardWriteDraft, CardWriteOutcome,
    MemoryCard, is_personal_kind, origin_for_kind,
};
use crate::embedding::MemoryVectorStore;
use crate::library_card_ops::{
    allocate_id_and_uri, apply_optional_fields_merge, apply_optional_fields_replace,
    auto_extract_tags, normalize_library_root, normalize_tags, relative_card_path,
    scan_cards_from_paths, validate_draft,
};
use crate::retrieval::pipeline_types::OverlayState;
use crate::retrieval::sidecar_snapshot::IndexSnapshot;
use crate::storage::fs_atomic::{FileWriteLock, atomic_write_bytes, ensure_library_layout};
use crate::storage::watcher::ExternalCardWatcher;
use arc_swap::{ArcSwap, ArcSwapOption};

pub use crate::library_query::{CardLineage, LibrarySummary};
pub use crate::library_table::CardTableSnapshot;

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
    pub(crate) vector_revision: AtomicU64,
    pub(crate) palace_revision: AtomicU64,
    pub(crate) last_write_ms: AtomicU64,
    pub(crate) reconciled_key: AtomicU64,
    pub(crate) model_fingerprint: RwLock<String>,
    pub(crate) personal_snapshot_cache: RwLock<(u64, u64, usize, Arc<Vec<String>>)>,
    pub(crate) palace_routes_cache: RwLock<(u64, Arc<String>)>,
    pub(crate) sync_wake: (Mutex<bool>, Condvar),
    pub(crate) has_watcher: AtomicBool,
    pub(crate) sidecar_check: Mutex<crate::library_refresh::SidecarCheckState>,
    pub(crate) sidecar_check_inflight: AtomicBool,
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
        let initial_paths: Vec<PathBuf> = initial_stamps.keys().cloned().collect();
        scan_cards_from_paths(
            &library_root,
            initial_paths,
            &mut snapshot,
            &mut diagnostics,
        );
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
            vector_revision: AtomicU64::new(1),
            palace_revision: AtomicU64::new(1),
            last_write_ms: AtomicU64::new(0),
            reconciled_key: AtomicU64::new(u64::MAX),
            model_fingerprint: RwLock::new("disabled".to_owned()),
            personal_snapshot_cache: RwLock::new((0, 0, 0, Arc::new(Vec::new()))),
            palace_routes_cache: RwLock::new((0, Arc::new(String::new()))),
            sync_wake: (Mutex::new(false), Condvar::new()),
            has_watcher: AtomicBool::new(false),
            sidecar_check: Mutex::new(crate::library_refresh::SidecarCheckState::default()),
            sidecar_check_inflight: AtomicBool::new(false),
            refresh_in_progress: AtomicBool::new(false),
        });

        let _ = runtime.self_weak.set(Arc::downgrade(&runtime));
        let mut opened_snap = None;
        for attempt in 0..3_u32 {
            match IndexSnapshot::open_from_current(&library_root) {
                Ok(Some(snap)) => {
                    opened_snap = Some(snap);
                    break;
                }
                Ok(None) => break,
                Err(_) if attempt < 2 => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
        if let Some(snap) = opened_snap {
            runtime.sidecar.store(Some(Arc::new(snap)));
            runtime.bump_sidecar_epoch();
        }

        let weak_rt = Arc::downgrade(&runtime);
        if let Ok(watcher) = ExternalCardWatcher::start(&library_root, move |palace_dirty| {
            if let Some(rt) = weak_rt.upgrade() {
                if palace_dirty {
                    rt.bump_palace_revision();
                }
                rt.schedule_disk_refresh();
            }
        }) && let Ok(mut slot) = runtime.watcher.lock()
        {
            *slot = Some(watcher);
            runtime.has_watcher.store(true, Ordering::Release);
        }
        crate::library_refresh::spawn_background_sync(&runtime);
        Ok(runtime)
    }

    pub(crate) fn current_overlay_key(&self) -> u64 {
        let rev = self.table_revision.load(Ordering::Acquire);
        let epoch = self.sidecar_epoch.load(Ordering::Acquire);
        let vrev = self.vector_revision.load(Ordering::Acquire);
        (rev << 32) ^ (vrev.rotate_left(17)) ^ (epoch & 0xFFFF_FFFF)
    }

    pub(crate) fn bump_table_revision(&self) {
        self.table_revision.fetch_add(1, Ordering::AcqRel);
        self.reconciled_key.store(u64::MAX, Ordering::Release);
    }

    pub(crate) fn bump_sidecar_epoch(&self) {
        self.sidecar_epoch.fetch_add(1, Ordering::AcqRel);
        self.reconciled_key.store(u64::MAX, Ordering::Release);
    }

    pub(crate) fn bump_vector_revision(&self) {
        self.vector_revision.fetch_add(1, Ordering::AcqRel);
        self.reconciled_key.store(u64::MAX, Ordering::Release);
    }

    pub(crate) fn bump_palace_revision(&self) {
        self.palace_revision.fetch_add(1, Ordering::AcqRel);
    }

    /// 设置当前库关联的向量模型指纹。
    pub fn set_model_fingerprint(&self, fingerprint: &str) {
        if let Ok(mut guard) = self.model_fingerprint.write() {
            guard.clear();
            guard.push_str(fingerprint);
        }
    }

    /// 读取当前库关联的向量模型指纹。
    #[must_use]
    pub fn model_fingerprint(&self) -> String {
        self.model_fingerprint
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "disabled".to_owned())
    }

    /// 当前挂载侧车代际 ID（若未生成返回 `None`）。
    #[must_use]
    pub fn current_generation_id(&self) -> Option<String> {
        self.sidecar
            .load_full()
            .map(|snap| snap.manifest.generation_id.clone())
    }

    /// 记录一条库级诊断（去重）。
    pub(crate) fn record_diagnostic(&self, relative_path: String, message: String) {
        if let Ok(mut d) = self.diagnostics.write()
            && !d
                .iter()
                .any(|item| item.relative_path == relative_path && item.message == message)
        {
            d.push(CardDiagnostic {
                relative_path,
                message,
            });
        }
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

    /// 零阻塞查找同命名空间/同类型的近似重复活跃卡（仅读取内存缓存与侧车向量）。
    #[must_use]
    pub fn find_similar_existing_card(
        &self,
        new_card: &MemoryCard,
        new_vec: &[f32],
        vector_store: &MemoryVectorStore,
        threshold: f32,
    ) -> Option<crate::card::types::SimilarExistingCard> {
        let table = self.read_snapshot();
        let mut best: Option<(f32, &MemoryCard)> = None;
        for entry in table.cards_by_path.values() {
            let card = &entry.0;
            if card.card_id == new_card.card_id
                || card.namespace_ref != new_card.namespace_ref
                || card.kind != new_card.kind
                || card.archived
                || table.is_superseded(card)
            {
                continue;
            }
            let Some(existing_vec) = self.vector_for_card(card, vector_store) else {
                continue;
            };
            if existing_vec.len() != new_vec.len() {
                continue;
            }
            let sim = axon_memory_simd::cosine_similarity(new_vec, &existing_vec);
            if sim > threshold && best.is_none_or(|(b, _)| sim > b) {
                best = Some((sim, card));
            }
        }
        best.map(|(sim, card)| crate::card::types::SimilarExistingCard {
            card_id: card.card_id,
            uri: card.uri.clone(),
            summary: card.summary.clone(),
            similarity_bp: (sim * 10_000.0).round().clamp(0.0, 10_000.0) as u16,
        })
    }

    pub(crate) fn replace_table(&self, snapshot: CardTableSnapshot) {
        if let Ok(mut guard) = self.table.write() {
            *guard = Arc::new(snapshot);
        }
        self.index_dirty.store(true, Ordering::Relaxed);
        self.last_write_ms
            .store(crate::now_unix_ms(), Ordering::Release);
        self.bump_table_revision();
        self.reconcile_overlay_if_needed_fast();
        self.maybe_spawn_background_compact(16);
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
            apply_optional_fields_merge(&mut updated, &draft);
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
                anti_pattern: crate::card::types::normalize_anti_pattern(
                    draft.anti_pattern.as_deref().unwrap_or(""),
                ),
                kind: draft.kind,
                tags: if draft.tags.is_empty() {
                    auto_extract_tags(draft.title.as_deref().unwrap_or(""), canonical_summary)
                } else {
                    normalize_tags(draft.tags.clone())
                },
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
                palace_loci: draft
                    .palace_loci
                    .iter()
                    .map(|l| l.trim().to_owned())
                    .filter(|l| !l.is_empty())
                    .collect(),
                modality: draft
                    .modality
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_else(|| "text".to_owned()),
                depends_on: draft
                    .depends_on
                    .iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| s.starts_with("mem://"))
                    .collect(),
                derived_from: draft
                    .derived_from
                    .iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| s.starts_with("mem://"))
                    .collect(),
                caused_by: draft
                    .caused_by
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
                crate::library_graph_evolution::cascade_supersedes_in_table(
                    self, &mut next, old_uri, &card.uri, now_ms,
                );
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
            similar_existing: None,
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
        apply_optional_fields_replace(&mut updated, draft);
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

    /// 预测编码强化既有活跃卡：幂等追加证据并刷新 `updated_at_ms`。
    pub fn reinforce_existing_card(
        &self,
        card_id: u64,
        extra_evidence: Option<&str>,
        now_ms: u64,
    ) -> AxonResult<MemoryCard> {
        self.mutate_card(card_id, now_ms, |card| {
            if let Some(ev) = extra_evidence.map(str::trim).filter(|s| !s.is_empty())
                && !card.evidence.lines().any(|line| line.trim() == ev)
            {
                card.evidence = format!("{}\n{ev}", card.evidence.trim()).trim().to_owned();
            }
        })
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
        let removed_uri = next.find_by_id(card_id).map(|(c, _)| c.uri.clone());
        if path.exists() {
            std::fs::remove_file(&path)
                .map_err(|e| AxonError::memory_persistence(format!("删除卡片失败: {e}")))?;
        }
        next.remove_card_shared(&path);
        if let Ok(mut g) = self.refresh_state.lock() {
            g.known.remove(&path);
        }
        if let Some(uri) = removed_uri.as_deref() {
            crate::library_graph_evolution::prune_dangling_refs_in_table(
                self,
                &mut next,
                uri,
                crate::now_unix_ms(),
            );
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
        let removed_uri = next.find_by_id(card_id).map(|(c, _)| c.uri.clone());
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
        if let Some(uri) = removed_uri.as_deref() {
            crate::library_graph_evolution::prune_dangling_refs_in_table(
                self, &mut next, uri, now_ms,
            );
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

    /// 仅在内存中更新 embedding 状态并触发 overlay/压实同步（绝不改写 `.md` 破坏 Prompt Cache）。
    pub(crate) fn update_embedding_status(&self, card_id: u64, status: CardEmbeddingStatus) {
        let changed = if let Ok(mut guard) = self.table.write() {
            let mut next = (**guard).shallow_clone();
            if let Some(path) = next.id_to_path.get(&card_id).cloned()
                && let Some((card, cur)) = next.find_by_id(card_id)
                && *cur != status
            {
                next.insert_card_shared(path, card.clone(), status);
                *guard = Arc::new(next);
                true
            } else {
                false
            }
        } else {
            false
        };
        if changed {
            self.bump_vector_revision();
            self.reconcile_overlay_if_needed_fast();
            self.maybe_spawn_background_compact(16);
        }
    }
}
