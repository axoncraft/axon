//! 已挂载代际侧车的只读快照视图：加载时全量校验 xxh3_64、文件头与偏移边界，查询期纯内存零磁盘 IO。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axon_domain::AxonResult;
use axon_memory_mmap::MappedBytes;
use axon_memory_mmap::layout::{CardHotMeta, CardStats, CompactEdge, RowPathMeta, cast_slice_at};
use roaring::RoaringBitmap;

use super::sidecar_build::SidecarManifest;
use super::sidecar_snapshot_loader::{open_snapshot, open_snapshot_from_current, pool_str_in};

thread_local! {
    static BM25_SCRATCH: RefCell<Bm25Scratch> = RefCell::new(Bm25Scratch::default());
}

#[derive(Default)]
struct Bm25Scratch {
    scores: Vec<f32>,
    trig: Vec<bool>,
    touched: Vec<u32>,
    out: Vec<(u32, f32, bool)>,
}

/// 预解码倒排 posting 项（row + tf + trtf）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Posting {
    pub(crate) row: u32,
    pub(crate) ttf: f32,
    pub(crate) trtf: f32,
}

/// 已挂载的不可变代际索引快照（mmap 向量矩阵保活，热元数据与倒排预载为连续 Vec，Arc 共享给并发读线程）。
#[derive(Debug)]
pub struct IndexSnapshot {
    pub(crate) gen_name: String,
    /// 当前代际目录路径（`gen-<id>`）。
    pub gen_dir: PathBuf,
    /// 自描述清单（含维度、水位线与各文件偏移）。
    pub manifest: SidecarManifest,
    pub(crate) effective_wal_offset: u64,
    pub(crate) record_count: usize,
    pub(crate) dim: usize,
    pub(crate) stride: usize,
    pub(crate) m_sq8: MappedBytes,
    pub(crate) m_f16: MappedBytes,
    pub(crate) doc_lens: Vec<u32>,
    pub(crate) updated_arr: Vec<u64>,
    pub(crate) postings_cache: HashMap<String, Vec<Posting>>,
    pub(crate) l1_offsets: Vec<u32>,
    pub(crate) l1_pool_cache: Vec<u8>,
    pub(crate) csr_offsets: Vec<u32>,
    pub(crate) csr_edges: Vec<CompactEdge>,
    pub(crate) hot_meta_cache: Vec<CardHotMeta>,
    pub(crate) path_meta_cache: Vec<RowPathMeta>,
    pub(crate) paths_pool_cache: Vec<u8>,
    pub(crate) stats_cache: Vec<CardStats>,
    pub(crate) bitmaps_cache: Vec<(String, RoaringBitmap)>,
    pub(crate) row_by_card_id: HashMap<u64, u32>,
    pub(crate) row_by_uri: HashMap<String, u32>,
    pub(crate) recallable_words: Vec<u64>,
    pub(crate) kind_words: [Vec<u64>; 5],
    pub(crate) ns_words: HashMap<String, Vec<u64>>,
    pub(crate) personal_words: Vec<u64>,
    pub(crate) user_words: HashMap<u32, Vec<u64>>,
    pub(crate) base_doc_len_sum: u64,
    pub(crate) recallable_len_sum: u64,
    /// 预计算 f16 向量范数平方（查询余弦距离时只算一次查询范数 + 一次内积，省掉逐行算范数）。
    pub(crate) f16_norm_sq: Vec<f32>,
    /// 可召回卡片位图（非归档非替代）。
    pub recallable_bits: RoaringBitmap,
    /// 各 MemoryKind 对应的卡片位图（按紧凑 kind 编码 0..5）。
    pub kind_bits: [RoaringBitmap; 5],
    /// Palace 强锚点卡片位图。
    pub anchor_bits: RoaringBitmap,
    /// 全部卡片位图。
    pub all_bits: RoaringBitmap,
}

impl IndexSnapshot {
    /// 从指定库根目录打开 `gen_name` 代际并全量校验完整性。
    pub fn open(library_root: &Path, gen_name: &str) -> AxonResult<Self> {
        open_snapshot(library_root, gen_name)
    }

    /// 按 `.index/CURRENT` 打开当前代际（不存在返回 `Ok(None)`，损坏返回 `Err`）。
    pub fn open_from_current(library_root: &Path) -> AxonResult<Option<Self>> {
        open_snapshot_from_current(library_root)
    }

    /// 代际目录名。
    #[must_use]
    pub fn gen_name(&self) -> &str {
        &self.gen_name
    }

    /// 总行数。
    #[must_use]
    pub fn record_count(&self) -> usize {
        self.record_count
    }

    /// 向量维度。
    #[must_use]
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// SQ8 行字节步长。
    #[must_use]
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// 基线统计对应的 WAL 字节水位。
    #[must_use]
    pub fn wal_offset(&self) -> u64 {
        self.effective_wal_offset
    }

    pub(crate) fn hot_metas(&self) -> &[CardHotMeta] {
        &self.hot_meta_cache
    }

    pub(crate) fn hot_flags(&self, row: u32) -> u8 {
        self.hot_meta_cache
            .get(row as usize)
            .map_or(0, |hm| hm.flags)
    }

    pub(crate) fn path_metas(&self) -> &[RowPathMeta] {
        &self.path_meta_cache
    }

    pub(crate) fn pool_str_slice(&self, off: u32, len: u32) -> &str {
        pool_str_in(&self.paths_pool_cache, off, len)
    }

    /// 更新时间毫秒。
    #[must_use]
    pub fn updated_at(&self, row: u32) -> u64 {
        self.updated_arr.get(row as usize).copied().unwrap_or(0)
    }

    /// 预载的更新时间数组切片。
    #[must_use]
    pub fn updated_ats(&self) -> &[u64] {
        &self.updated_arr
    }

    /// 卡片 ID。
    #[must_use]
    pub fn card_id_of(&self, row: u32) -> u64 {
        self.path_meta_cache
            .get(row as usize)
            .map_or(0, |m| m.card_id)
    }

    /// URI。
    #[must_use]
    pub fn uri_of(&self, row: u32) -> &str {
        self.path_meta_cache
            .get(row as usize)
            .map_or("", |m| self.pool_str_slice(m.uri_off, m.uri_len))
    }

    /// 命名空间引用。
    #[must_use]
    pub fn namespace_of(&self, row: u32) -> &str {
        self.path_meta_cache
            .get(row as usize)
            .map_or("", |m| self.pool_str_slice(m.ns_off, m.ns_len))
    }

    /// L1 摘要文本。
    #[must_use]
    pub fn l1_of(&self, row: u32) -> &str {
        let Some(&start) = self.l1_offsets.get(row as usize) else {
            return "";
        };
        let Some(&end) = self.l1_offsets.get(row as usize + 1) else {
            return "";
        };
        std::str::from_utf8(
            self.l1_pool_cache
                .get(start as usize..end as usize)
                .unwrap_or(&[]),
        )
        .unwrap_or("")
    }

    /// `stats.bin` 统计行。
    #[must_use]
    pub fn stats_row(&self, row: u32) -> CardStats {
        self.stats_cache
            .get(row as usize)
            .copied()
            .unwrap_or_default()
    }

    /// 预载的全表词元总长与可召回词元总长（用于 O(1) 计算平均文档长度）。
    pub(crate) fn doc_len_sums(&self) -> (u64, u64) {
        (self.base_doc_len_sum, self.recallable_len_sum)
    }

    /// 按卡片 ID 查侧车行号（O(1) 内存哈希表）。
    pub fn row_for_card_id(&self, card_id: u64) -> Option<u32> {
        self.row_by_card_id.get(&card_id).copied()
    }

    /// 行 L1 token 估算值。
    pub(crate) fn l1_tokens_of_row(&self, row: u32) -> u32 {
        self.hot_meta_cache
            .get(row as usize)
            .map_or(0, |hm| u32::from(hm.l1_tokens))
    }

    /// 热元数据行。
    #[must_use]
    pub fn hot_meta(&self, row: u32) -> CardHotMeta {
        self.hot_meta_cache
            .get(row as usize)
            .copied()
            .unwrap_or_default()
    }

    /// 按 URI 查行号（O(1) 内存哈希表）。
    pub fn row_for_uri(&self, uri: &str) -> Option<u32> {
        self.row_by_uri.get(uri).copied()
    }

    /// 出边切片（CSR）。
    #[must_use]
    pub fn edges_of(&self, row: u32) -> &[CompactEdge] {
        let Some(&start) = self.csr_offsets.get(row as usize) else {
            return &[];
        };
        let Some(&end) = self.csr_offsets.get(row as usize + 1) else {
            return &[];
        };
        self.csr_edges
            .get(start as usize..end as usize)
            .unwrap_or(&[])
    }

    /// 按标签查询预构建位图（二分查找预解码缓存）。
    #[must_use]
    pub fn tag_bitmap(&self, tag: &str) -> Option<RoaringBitmap> {
        self.bitmaps_cache
            .binary_search_by(|(name, _)| name.as_str().cmp(tag))
            .ok()
            .map(|idx| self.bitmaps_cache[idx].1.clone())
    }

    /// 在预解码的内存倒排 postings 上累计 BM25 分数（位字掩码过滤，quickselect 选出前 `top_k` 后写入 `out`，热路径零扩容）。
    pub(crate) fn score_bm25_topk(
        &self,
        terms: &[String],
        mask_words: &[u64],
        df_out: &mut [usize],
        extra_overlay_df: &[usize],
        total_docs: f32,
        avg_doc_len: f32,
        top_k: usize,
        out: &mut Vec<(u32, f32, bool)>,
    ) {
        out.clear();
        BM25_SCRATCH.with(|cell| {
            let mut buf = cell.borrow_mut();
            buf.touched.clear();
            if buf.scores.len() < self.record_count {
                buf.scores.resize(self.record_count, 0.0);
                buf.trig.resize(self.record_count, false);
            }
            let inv_avg_scale = 2.2 * avg_doc_len;
            let norm_bias = 0.3 * avg_doc_len;
            for (ti, term) in terms.iter().enumerate() {
                let Some(posts) = self.postings_cache.get(term.as_str()) else {
                    if let Some(slot) = df_out.get_mut(ti) {
                        *slot = 0;
                    }
                    continue;
                };
                let mut df = 0_usize;
                for p in posts {
                    let word = mask_words.get((p.row >> 6) as usize).copied().unwrap_or(0);
                    df += usize::from(
                        (word & (1_u64 << (p.row & 63))) != 0 && (p.ttf > 0.0 || p.trtf > 0.0),
                    );
                }
                if let Some(slot) = df_out.get_mut(ti) {
                    *slot = df;
                }
                let total_df = (df + extra_overlay_df.get(ti).copied().unwrap_or(0)).max(1) as f32;
                let idf = ((total_docs - total_df + 0.5) / (total_df + 0.5) + 1.0).ln();
                for p in posts {
                    let word = mask_words.get((p.row >> 6) as usize).copied().unwrap_or(0);
                    if (word & (1_u64 << (p.row & 63))) == 0 || (p.ttf <= 0.0 && p.trtf <= 0.0) {
                        continue;
                    }
                    let row = p.row as usize;
                    if buf.scores[row] == 0.0 && !buf.trig[row] {
                        buf.touched.push(p.row);
                    }
                    if p.trtf > 0.0 {
                        buf.trig[row] = true;
                        buf.scores[row] += 3.0 * p.trtf;
                    }
                    if p.ttf > 0.0 {
                        let doc_len = self.doc_lens[row] as f32;
                        let norm = (p.ttf * inv_avg_scale)
                            / (p.ttf * avg_doc_len + norm_bias + 0.9 * doc_len);
                        buf.scores[row] += idf * norm;
                    }
                }
            }
            let Bm25Scratch {
                scores,
                trig,
                touched,
                out: scratch_out,
            } = &mut *buf;
            scratch_out.clear();
            scratch_out.reserve(touched.len());
            for &r in touched.iter() {
                let idx = r as usize;
                let sc = scores[idx];
                let tg = trig[idx];
                scores[idx] = 0.0;
                trig[idx] = false;
                if sc > 0.0 {
                    scratch_out.push((r, sc, tg));
                }
            }
            touched.clear();
            let cmp_score = |a: &(u32, f32, bool), b: &(u32, f32, bool)| {
                b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0))
            };
            if scratch_out.len() > top_k {
                scratch_out.select_nth_unstable_by(top_k, cmp_score);
                scratch_out.truncate(top_k);
            }
            scratch_out.sort_unstable_by(cmp_score);
            out.extend_from_slice(scratch_out);
        });
    }

    /// SQ8 粗排 Top-K（输入已按 `mask_words` 位字预筛），返回 `(row, dot)` 按 dot 降序。
    #[must_use]
    pub fn vector_topk_sq8_words(
        &self,
        q_sq8: &[i8],
        mask_words: &[u64],
        top_k: usize,
    ) -> Vec<(u32, i32)> {
        if self.dim == 0 || q_sq8.len() != self.dim || self.record_count == 0 {
            return Vec::new();
        }
        let Some(data_bytes) = self.record_count.checked_mul(self.stride) else {
            return Vec::new();
        };
        let Some(raw) = self.m_sq8.as_slice().get(64..64 + data_bytes) else {
            return Vec::new();
        };
        let matrix: &[i8] = bytemuck::cast_slice(raw);
        axon_memory_simd::topk_sq8_words(
            q_sq8,
            matrix,
            self.stride,
            self.record_count,
            mask_words,
            top_k,
        )
    }

    /// SQ8 粗排 Top-K（按 `base_mask` 位图预筛）。
    #[must_use]
    pub fn vector_topk_sq8(
        &self,
        q_sq8: &[i8],
        base_mask: &RoaringBitmap,
        top_k: usize,
    ) -> Vec<(u32, i32)> {
        let mut words = vec![0_u64; self.record_count.div_ceil(64)];
        for r in base_mask.iter() {
            words[r as usize / 64] |= 1_u64 << (r & 63);
        }
        self.vector_topk_sq8_words(q_sq8, &words, top_k)
    }

    /// f16 精排：复用预计算文档范数平方与 SIMD 点积，直接输出余弦距离。
    pub(crate) fn f16_cosine_distance(&self, row: u32, qv: &[f32], q_norm: f32) -> f32 {
        if self.dim != qv.len() || (row as usize) >= self.record_count || q_norm <= f32::EPSILON {
            return 1.0;
        }
        let byte_off = 64 + row as usize * self.stride * 2;
        let Ok(bits) = cast_slice_at::<u16>(self.m_f16.as_slice(), byte_off, self.dim) else {
            return 1.0;
        };
        let dot = axon_memory_simd::dot_f16_f32(bits, qv);
        let d_norm = self.f16_norm_sq[row as usize].sqrt();
        if d_norm <= f32::EPSILON {
            return 1.0;
        }
        (1.0 - dot / (q_norm * d_norm)).clamp(0.0, 2.0)
    }

    /// 把第 `row` 行 f16 向量还原为 f32 写入 `out`（复用调用方缓冲避免重复分配）。
    pub fn fill_f16_row(&self, row: u32, out: &mut Vec<f32>) -> bool {
        if self.dim == 0 || (row as usize) >= self.record_count {
            return false;
        }
        let byte_off = 64 + row as usize * self.stride * 2;
        let Ok(bits) = cast_slice_at::<u16>(self.m_f16.as_slice(), byte_off, self.dim) else {
            return false;
        };
        out.clear();
        out.extend(bits.iter().map(|b| half::f16::from_bits(*b).to_f32()));
        true
    }
}

/// 把 Roaring 位图预展开为定长 `u64` 位字数组（仅快照加载期执行一次，查询期按字并行位运算过滤）。
pub(crate) fn bitmap_to_words(bits: &RoaringBitmap, word_len: usize) -> Vec<u64> {
    let mut words = vec![0_u64; word_len];
    for row in bits.iter() {
        if let Some(w) = words.get_mut((row >> 6) as usize) {
            *w |= 1_u64 << (row & 63);
        }
    }
    words
}
