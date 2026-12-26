//! `LibraryRuntime` 的 Overlay 增量对齐、后台压实与 `palace/routes.md` 匹配辅助。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axon_memory_mmap::layout::{
    FLAG_ARCHIVED, FLAG_HAS_VECTOR, FLAG_PALACE_ANCHOR, FLAG_SUPERSEDED,
};

use crate::card::types::{CardLiveStats, MemoryCard, card_content_hash};
use crate::library::LibraryRuntime;
use crate::retrieval::palace_routes::{MatchedPalaceRoute, match_palace_routes};
use crate::retrieval::pipeline_types::{OverlayCard, OverlayState, active_now};
use crate::retrieval::sidecar_snapshot::IndexSnapshot;
use crate::storage::stats_wal::{global_stats, merge_card_stats};

impl LibraryRuntime {
    /// 根据当前库 `palace/routes.md` 匹配查询命中的巡检路线（按 `palace_revision` 缓存，热路径零系统调用）。
    #[must_use]
    pub fn matched_palace_routes(&self, query: &str) -> Vec<MatchedPalaceRoute> {
        let rev = self.palace_revision.load(Ordering::Acquire);
        if let Ok(guard) = self.palace_routes_cache.read()
            && guard.0 == rev
        {
            if guard.1.is_empty() {
                return Vec::new();
            }
            return match_palace_routes(&guard.1, query);
        }
        let routes_path = self.library_root.join("palace").join("routes.md");
        let content = std::fs::read_to_string(routes_path).unwrap_or_default();
        let arc = Arc::new(content);
        if let Ok(mut guard) = self.palace_routes_cache.write() {
            *guard = (rev, Arc::clone(&arc));
        }
        if arc.is_empty() {
            return Vec::new();
        }
        match_palace_routes(&arc, query)
    }

    /// 幂等对齐内存 Overlay 与当前挂载代际 + 磁盘卡片表。
    ///
    /// 通过 `(table_revision, sidecar_epoch)` 组合键原子判重：组合键未变时零成本直接返回（一次原子读）。
    pub fn reconcile_overlay_if_needed_fast(&self) {
        let key = self.current_overlay_key();
        if self.reconciled_key.load(Ordering::Acquire) == key {
            return;
        }
        let Ok(_serial) = self.overlay_lock.lock() else {
            return;
        };
        if self.reconciled_key.load(Ordering::Acquire) == key {
            return;
        }
        self.reconcile_overlay_locked();
        self.reconciled_key.store(key, Ordering::Release);
    }

    fn reconcile_overlay_locked(&self) {
        let table = self.read_snapshot();
        let sidecar = self.sidecar.load_full();
        let prev = self.overlay.load_full();
        let mut next_upserts: HashMap<String, OverlayCard> = HashMap::new();
        let mut next_removed: HashSet<String> = HashSet::new();

        let Some(snap) = sidecar else {
            let dirty_seq = prev.dirty_seq.wrapping_add(1);
            self.overlay.store(Arc::new(OverlayState {
                upserts: next_upserts,
                removed_uris: next_removed,
                dirty_seq,
            }));
            return;
        };

        let vector_store = self.vector_store_ref.read().ok().and_then(|g| g.clone());
        let hot_metas = snap.hot_metas();
        let path_metas = snap.path_metas();
        for (row, pm) in path_metas.iter().enumerate() {
            let uri = snap.pool_str_slice(pm.uri_off, pm.uri_len);
            let hm = &hot_metas[row];
            let was_active = hm.flags & (FLAG_ARCHIVED | FLAG_SUPERSEDED) == 0;
            match table.find_by_uri(uri) {
                Some((card, _)) if active_now(card, &table) => {
                    let q8_now = ((u32::from(card.confidence_bp) * 255) / 10_000) as u8;
                    let current_hash = card_content_hash(card);
                    let vec_in_store = vector_store
                        .as_ref()
                        .is_some_and(|vs| vs.get(uri).is_some());
                    let vec_synced = (hm.flags & FLAG_HAS_VECTOR != 0) || !vec_in_store;
                    let unchanged = card.updated_at_ms == snap.updated_at(row as u32)
                        && snap.stats_row(row as u32).content_xxh3 == current_hash
                        && was_active
                        && vec_synced
                        && q8_now == hm.confidence_q8
                        && (hm.flags & FLAG_PALACE_ANCHOR != 0) == card.palace_anchor
                        && snap.namespace_of(row as u32) == card.namespace_ref;
                    if !unchanged {
                        let reused = prev
                            .upserts
                            .get(uri)
                            .filter(|p| {
                                p.card.updated_at_ms == card.updated_at_ms
                                    && card_content_hash(p.card.as_ref()) == current_hash
                            })
                            .cloned();
                        let oc =
                            reused.unwrap_or_else(|| OverlayCard::from_arc(Arc::new(card.clone())));
                        next_upserts.insert(uri.to_owned(), oc);
                    }
                }
                _ => {
                    if was_active {
                        next_removed.insert(uri.to_owned());
                    }
                }
            }
        }
        for (path, entry) in &table.cards_by_path {
            let card = &entry.0;
            let _ = path;
            if snap.row_for_uri(&card.uri).is_none()
                && !next_upserts.contains_key(&card.uri)
                && active_now(card, &table)
            {
                let current_hash = card_content_hash(card);
                let reused = prev
                    .upserts
                    .get(&card.uri)
                    .filter(|p| {
                        p.card.updated_at_ms == card.updated_at_ms
                            && card_content_hash(p.card.as_ref()) == current_hash
                    })
                    .cloned();
                let oc = reused.unwrap_or_else(|| OverlayCard::from_arc(Arc::new(card.clone())));
                next_upserts.insert(card.uri.clone(), oc);
            }
        }
        let upserts_changed = prev.upserts.len() != next_upserts.len()
            || next_upserts.iter().any(|(uri, oc)| {
                prev.upserts.get(uri).is_none_or(|old| {
                    card_content_hash(old.card.as_ref()) != card_content_hash(oc.card.as_ref())
                })
            });
        let changed = upserts_changed || prev.removed_uris != next_removed;
        self.overlay.store(Arc::new(OverlayState {
            upserts: next_upserts,
            removed_uris: next_removed,
            dirty_seq: if changed {
                prev.dirty_seq.wrapping_add(1)
            } else {
                prev.dirty_seq
            },
        }));
    }

    pub(crate) fn maybe_spawn_background_compact(&self, threshold: usize) {
        let pending = {
            let ov = self.overlay.load();
            ov.upserts.len() + ov.removed_uris.len()
        };
        if pending < threshold || self.compact_inflight.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = self.self_weak.get().cloned();
        std::thread::spawn(move || {
            if let Some(rt) = weak.and_then(|w| w.upgrade()) {
                let _ = rt.compact_now(false);
                rt.compact_inflight.store(false, Ordering::Release);
            }
        });
    }

    pub(crate) fn card_stats_with_snapshot(
        &self,
        card: &MemoryCard,
        snap: Option<&IndexSnapshot>,
    ) -> CardLiveStats {
        let base = snap
            .and_then(|cur| cur.row_for_uri(&card.uri))
            .zip(snap)
            .map(|(r, cur)| cur.stats_row(r))
            .filter(|s| s.content_xxh3 == card_content_hash(card));
        match snap {
            Some(cur) => {
                global_stats().with_live_deltas(&self.library_root, cur.wal_offset(), |m| {
                    merge_card_stats(
                        base,
                        m.get(&card.card_id).copied().unwrap_or_default(),
                        card.updated_at_ms,
                    )
                })
            }
            None => global_stats().with_live_deltas(
                &self.library_root,
                crate::storage::stats_wal::current_wal_offset(&self.library_root),
                |m| {
                    merge_card_stats(
                        base,
                        m.get(&card.card_id).copied().unwrap_or_default(),
                        card.updated_at_ms,
                    )
                },
            ),
        }
    }
}
