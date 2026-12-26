//! 侧车零拷贝二分查找与按需延迟构建位字掩码（冷启动零 O(N) 预解码）。

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, RwLock};

use axon_memory_mmap::layout::{InvertedEntry, TagBitmapEntry, UriEntry, cast_slice_at};
use roaring::RoaringBitmap;

use super::sidecar_snapshot::{IndexSnapshot, bitmap_to_words};

/// 惰性缓存的定长 `u64` 位字掩码（首次查询时才构建，冷启动期零分配）。
#[derive(Debug)]
pub(crate) struct HotWordMasks {
    pub(crate) recallable_words: Vec<u64>,
    pub(crate) kind_words: [Vec<u64>; 5],
    pub(crate) personal_words: Vec<u64>,
    pub(crate) dynamic_words: RwLock<HashMap<String, Option<Arc<Vec<u64>>>>>,
}

impl HotWordMasks {
    pub(crate) fn from_snapshot(snap: &IndexSnapshot) -> Self {
        let word_len = snap.record_count.div_ceil(64);
        let recallable_words = bitmap_to_words(&snap.recallable_bits, word_len);
        let kind_words: [Vec<u64>; 5] =
            std::array::from_fn(|i| bitmap_to_words(&snap.kind_bits[i], word_len));
        let personal_words = bitmap_to_words(&snap.personal_bits, word_len);
        Self {
            recallable_words,
            kind_words,
            personal_words,
            dynamic_words: RwLock::new(HashMap::new()),
        }
    }
}

fn read_u32_le(bytes: &[u8]) -> u32 {
    bytes
        .get(..4)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_le_bytes)
        .unwrap_or(0)
}

impl IndexSnapshot {
    pub(crate) fn hot_word_masks(&self) -> &HotWordMasks {
        self.word_cache
            .get_or_init(|| HotWordMasks::from_snapshot(self))
    }

    pub(crate) fn dynamic_mask_words(&self, key: &str) -> Option<Arc<Vec<u64>>> {
        let cache = self.hot_word_masks();
        if let Ok(guard) = cache.dynamic_words.read()
            && let Some(hit) = guard.get(key)
        {
            return hit.clone();
        }
        let words = self.tag_bitmap(key).map(|bm| {
            let word_len = self.record_count.div_ceil(64);
            Arc::new(bitmap_to_words(&bm, word_len))
        });
        if let Ok(mut guard) = cache.dynamic_words.write() {
            guard.insert(key.to_owned(), words.clone());
        }
        words
    }

    /// 命名空间位字掩码（从 `bitmaps.bin` 按需读取并缓存）。
    #[must_use]
    pub fn ns_words(&self, ns: &str) -> Option<Arc<Vec<u64>>> {
        self.dynamic_mask_words(&format!("\x1fns:{ns}"))
    }

    /// owner 哈希位字掩码（从 `bitmaps.bin` 按需读取并缓存）。
    #[must_use]
    pub fn user_words(&self, user_hash: u32) -> Option<Arc<Vec<u64>>> {
        self.dynamic_mask_words(&format!("\x1fuser:{user_hash:08x}"))
    }

    /// 模态位字掩码（从 `bitmaps.bin` 按需读取并缓存）。
    #[must_use]
    pub fn modality_words(&self, modality: &str) -> Option<Arc<Vec<u64>>> {
        self.dynamic_mask_words(&format!("\x1fmod:{}", modality.trim().to_ascii_lowercase()))
    }

    /// 按卡片 ID 二分查找侧车行号（`path_metas` 已按 `card_id` 升序排列，零拷贝 O(log N)）。
    #[must_use]
    pub fn row_for_card_id(&self, card_id: u64) -> Option<u32> {
        let metas = self.path_metas();
        metas
            .binary_search_by_key(&card_id, |m| m.card_id)
            .ok()
            .map(|idx| idx as u32)
    }

    /// 按 URI 在 `paths.bin` 的 `UriEntry` 目录上二分查找行号（零拷贝 O(log N)）。
    #[must_use]
    pub fn row_for_uri(&self, uri: &str) -> Option<u32> {
        let entries = cast_slice_at::<UriEntry>(
            self.m_paths.as_slice(),
            self.paths_uri_entries_offset,
            self.record_count,
        )
        .ok()?;
        let hash = xxhash_rust::xxh3::xxh3_64(uri.as_bytes());
        let target_bytes = uri.as_bytes();
        let pos = entries.partition_point(|e| e.uri_hash < hash);
        for e in entries.get(pos..)? {
            if e.uri_hash != hash {
                break;
            }
            if self.pool_str_slice(e.uri_offset, e.uri_len).as_bytes() == target_bytes {
                return Some(e.card_row);
            }
        }
        None
    }

    /// 按标签或保留前缀键在 `bitmaps.bin` 上二分查找并仅反序列化命中的单个位图。
    #[must_use]
    pub fn tag_bitmap(&self, tag: &str) -> Option<RoaringBitmap> {
        let entries = cast_slice_at::<TagBitmapEntry>(
            self.m_bmp.as_slice(),
            self.bmp_tag_entries_offset,
            self.bmp_tag_count,
        )
        .ok()?;
        let hash = xxhash_rust::xxh3::xxh3_64(tag.as_bytes());
        let tag_bytes = tag.as_bytes();
        let pos = entries.partition_point(|e| e.tag_hash < hash);
        let bmp_bytes = self.m_bmp.as_slice();
        for te in entries.get(pos..)? {
            if te.tag_hash != hash {
                break;
            }
            let p_start = self
                .bmp_tag_payload_offset
                .checked_add(te.payload_offset as usize)?;
            let p_end = p_start.checked_add(te.payload_len as usize)?;
            let p = bmp_bytes.get(p_start..p_end)?;
            let tl = te.tag_len as usize;
            if p.get(..tl)? != tag_bytes {
                continue;
            }
            let bmp_len = read_u32_le(p.get(tl..tl + 4)?) as usize;
            let raw = p.get(tl + 4..tl + 4 + bmp_len)?;
            return RoaringBitmap::deserialize_from(&mut Cursor::new(raw)).ok();
        }
        None
    }

    /// 在 `inverted.bin` 上按词元哈希二分查找并返回 12B posting 切片（零拷贝 O(log V)）。
    pub(crate) fn inverted_postings_bytes(&self, term: &str) -> Option<&[u8]> {
        let dir =
            cast_slice_at::<InvertedEntry>(self.m_inv.as_slice(), 64, self.inv_dir_count).ok()?;
        let hash = xxhash_rust::xxh3::xxh3_64(term.as_bytes());
        let term_bytes = term.as_bytes();
        let pos = dir.partition_point(|e| e.term_hash < hash);
        let inv_bytes = self.m_inv.as_slice();
        for e in dir.get(pos..)? {
            if e.term_hash != hash {
                break;
            }
            let p_start = self
                .inv_payload_offset
                .checked_add(e.payload_offset as usize)?;
            let p_end = p_start.checked_add(e.payload_len as usize)?;
            let p = inv_bytes.get(p_start..p_end)?;
            let tl = e.term_len as usize;
            if p.get(..tl)? != term_bytes {
                continue;
            }
            let bmp_len = read_u32_le(p.get(tl..tl + 4)?) as usize;
            return p.get(tl + 4 + bmp_len..);
        }
        None
    }
}
