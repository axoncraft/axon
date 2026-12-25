//! `CardTableSnapshot`：单个记忆库的不可变卡片索引表快照。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::card::types::{CardEmbeddingStatus, MemoryCard};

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
