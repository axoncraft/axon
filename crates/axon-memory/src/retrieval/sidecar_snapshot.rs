//! 已挂载代际侧车的只读快照视图：加载时全量校验 xxh3_64、文件头与偏移边界，查询期纯内存零磁盘 IO。

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use axon_domain::AxonResult;
use axon_memory_mmap::MappedBytes;
use axon_memory_mmap::layout::{CardHotMeta, CardStats, CompactEdge, RowPathMeta, cast_slice_at};
use roaring::RoaringBitmap;

use super::sidecar_build::SidecarManifest;
use super::sidecar_snapshot_loader::{
    open_snapshot, open_snapshot_from_current, open_snapshot_from_current_verified,
    open_snapshot_verified, pool_str_in,
};
use super::sidecar_snapshot_lookup::HotWordMasks;
use std::sync::OnceLock;

thread_local! {
    static BM25_SCRATCH: RefCell<Bm25Scratch> = RefCell::new(Bm25Scratch::default());
}

#[derive(Default)]
struct Bm25Scratch {
    scores: Vec<f32>,
    trig: Vec<bool>,
    info_hits: Vec<u16>,
    matched_idf: Vec<f32>,
    touched: Vec<u32>,
    out: Vec<(u32, f32, bool, u16, f32)>,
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
    pub(crate) m_f16_norms: MappedBytes,
    pub(crate) m_meta: MappedBytes,
    pub(crate) meta_u64_base: usize,
    pub(crate) m_l1: MappedBytes,
    pub(crate) m_csr_off: MappedBytes,
    pub(crate) m_csr_edges: MappedBytes,
    pub(crate) edge_total: usize,
    pub(crate) m_csr_in_off: MappedBytes,
    pub(crate) m_csr_in_edges: MappedBytes,
    pub(crate) in_edge_total: usize,
    pub(crate) m_paths: MappedBytes,
    pub(crate) paths_pool_offset: usize,
    pub(crate) paths_pool_len: usize,
    pub(crate) m_stats: MappedBytes,
    pub(crate) m_inv: MappedBytes,
    pub(crate) inv_dir_count: usize,
    pub(crate) inv_payload_offset: usize,
    pub(crate) m_bmp: MappedBytes,
    pub(crate) bmp_tag_entries_offset: usize,
    pub(crate) bmp_tag_count: usize,
    pub(crate) bmp_tag_payload_offset: usize,
    pub(crate) paths_uri_entries_offset: usize,
    pub(crate) base_doc_len_sum: u64,
    pub(crate) recallable_len_sum: u64,
    /// 可召回卡片位图（非归档非替代）。
    pub recallable_bits: RoaringBitmap,
    /// 各 MemoryKind 对应的卡片位图（按紧凑 kind 编码 0..5）。
    pub kind_bits: [RoaringBitmap; 5],
    /// Palace 强锚点卡片位图。
    pub anchor_bits: RoaringBitmap,
    /// 全部卡片位图。
    pub all_bits: RoaringBitmap,
    /// 争议/待复核卡片位图（非锚点且有效置信度低于 0.4）。
    pub disputed_bits: RoaringBitmap,
    /// Personal（profile/preference）卡片位图。
    pub personal_bits: RoaringBitmap,
    pub(crate) word_cache: OnceLock<HotWordMasks>,
}

impl IndexSnapshot {
    /// 从指定库根目录打开 `gen_name` 代际（校验魔数、版本、尺寸与切片边界，跳过全量 xxh3 以便冷启动直映）。
    pub fn open(library_root: &Path, gen_name: &str) -> AxonResult<Self> {
        open_snapshot(library_root, gen_name)
    }

    /// 从指定库根目录打开 `gen_name` 代际并执行全量 `xxh3_64` 完整性校验。
    pub fn open_verified(library_root: &Path, gen_name: &str) -> AxonResult<Self> {
        open_snapshot_verified(library_root, gen_name)
    }

    /// 按 `.index/CURRENT` 打开当前代际（不存在返回 `Ok(None)`，损坏返回 `Err`）。
    pub fn open_from_current(library_root: &Path) -> AxonResult<Option<Self>> {
        open_snapshot_from_current(library_root)
    }

    /// 按 `.index/CURRENT` 打开当前代际并执行全量 `xxh3_64` 完整性校验。
    pub fn open_from_current_verified(library_root: &Path) -> AxonResult<Option<Self>> {
        open_snapshot_from_current_verified(library_root)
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
        cast_slice_at::<CardHotMeta>(self.m_meta.as_slice(), 64, self.record_count).unwrap_or(&[])
    }

    pub(crate) fn hot_flags(&self, row: u32) -> u8 {
        self.hot_metas().get(row as usize).map_or(0, |hm| hm.flags)
    }

    pub(crate) fn path_metas(&self) -> &[RowPathMeta] {
        cast_slice_at::<RowPathMeta>(self.m_paths.as_slice(), 64, self.record_count).unwrap_or(&[])
    }

    pub(crate) fn doc_lens(&self) -> &[u32] {
        cast_slice_at::<u32>(
            self.m_meta.as_slice(),
            self.meta_u64_base + 16 * self.record_count,
            self.record_count,
        )
        .unwrap_or(&[])
    }

    pub(crate) fn pool_str_slice(&self, off: u32, len: u32) -> &str {
        let pool = self
            .m_paths
            .as_slice()
            .get(self.paths_pool_offset..self.paths_pool_offset + self.paths_pool_len)
            .unwrap_or(&[]);
        pool_str_in(pool, off, len)
    }

    /// 更新时间毫秒。
    #[must_use]
    pub fn updated_at(&self, row: u32) -> u64 {
        self.updated_ats().get(row as usize).copied().unwrap_or(0)
    }

    /// 预载的更新时间数组切片。
    #[must_use]
    pub fn updated_ats(&self) -> &[u64] {
        let all = cast_slice_at::<u64>(
            self.m_meta.as_slice(),
            self.meta_u64_base,
            self.record_count * 2,
        )
        .unwrap_or(&[]);
        all.get(..self.record_count).unwrap_or(&[])
    }

    /// 卡片 ID。
    #[must_use]
    pub fn card_id_of(&self, row: u32) -> u64 {
        self.path_metas().get(row as usize).map_or(0, |m| m.card_id)
    }

    /// URI。
    #[must_use]
    pub fn uri_of(&self, row: u32) -> &str {
        self.path_metas()
            .get(row as usize)
            .map_or("", |m| self.pool_str_slice(m.uri_off, m.uri_len))
    }

    /// 命名空间引用。
    #[must_use]
    pub fn namespace_of(&self, row: u32) -> &str {
        self.path_metas()
            .get(row as usize)
            .map_or("", |m| self.pool_str_slice(m.ns_off, m.ns_len))
    }

    /// L1 摘要文本。
    #[must_use]
    pub fn l1_of(&self, row: u32) -> &str {
        let offsets =
            cast_slice_at::<u32>(self.m_l1.as_slice(), 64, self.record_count + 1).unwrap_or(&[]);
        let Some(&start) = offsets.get(row as usize) else {
            return "";
        };
        let Some(&end) = offsets.get(row as usize + 1) else {
            return "";
        };
        let pool_base = 64 + 4 * (self.record_count + 1);
        std::str::from_utf8(
            self.m_l1
                .as_slice()
                .get(pool_base + start as usize..pool_base + end as usize)
                .unwrap_or(&[]),
        )
        .unwrap_or("")
    }

    /// `stats.bin` 统计行。
    #[must_use]
    pub fn stats_row(&self, row: u32) -> CardStats {
        cast_slice_at::<CardStats>(self.m_stats.as_slice(), 64, self.record_count)
            .unwrap_or(&[])
            .get(row as usize)
            .copied()
            .unwrap_or_default()
    }

    /// 预载的全表词元总长与可召回词元总长（用于 O(1) 计算平均文档长度）。
    pub(crate) fn doc_len_sums(&self) -> (u64, u64) {
        (self.base_doc_len_sum, self.recallable_len_sum)
    }

    /// 行 L1 token 估算值。
    pub(crate) fn l1_tokens_of_row(&self, row: u32) -> u32 {
        self.hot_metas()
            .get(row as usize)
            .map_or(0, |hm| u32::from(hm.l1_tokens))
    }

    /// 热元数据行。
    #[must_use]
    pub fn hot_meta(&self, row: u32) -> CardHotMeta {
        self.hot_metas()
            .get(row as usize)
            .copied()
            .unwrap_or_default()
    }

    /// 出边切片（前向 CSR，零拷贝）。
    #[must_use]
    pub fn edges_of(&self, row: u32) -> &[CompactEdge] {
        let offsets = cast_slice_at::<u32>(self.m_csr_off.as_slice(), 64, self.record_count + 1)
            .unwrap_or(&[]);
        let Some(&start) = offsets.get(row as usize) else {
            return &[];
        };
        let Some(&end) = offsets.get(row as usize + 1) else {
            return &[];
        };
        let edges = cast_slice_at::<CompactEdge>(self.m_csr_edges.as_slice(), 64, self.edge_total)
            .unwrap_or(&[]);
        edges.get(start as usize..end as usize).unwrap_or(&[])
    }

    /// 入边切片（反向 CSR，零拷贝）。
    #[must_use]
    pub fn in_edges_of(&self, row: u32) -> &[CompactEdge] {
        let offsets = cast_slice_at::<u32>(self.m_csr_in_off.as_slice(), 64, self.record_count + 1)
            .unwrap_or(&[]);
        let Some(&start) = offsets.get(row as usize) else {
            return &[];
        };
        let Some(&end) = offsets.get(row as usize + 1) else {
            return &[];
        };
        let edges =
            cast_slice_at::<CompactEdge>(self.m_csr_in_edges.as_slice(), 64, self.in_edge_total)
                .unwrap_or(&[]);
        edges.get(start as usize..end as usize).unwrap_or(&[])
    }

    /// 预计算 f16 向量 L2 范数平方（零拷贝读 `f16_norms.bin`）。
    #[must_use]
    pub(crate) fn f16_norm_sq(&self, row: u32) -> f32 {
        cast_slice_at::<f32>(self.m_f16_norms.as_slice(), 64, self.record_count)
            .unwrap_or(&[])
            .get(row as usize)
            .copied()
            .unwrap_or(0.0)
    }

    /// 在 `inverted.bin` 零拷贝 postings 上累计 BM25 分数（位字掩码过滤，quickselect 选出前 `top_k` 后写入 `out`，冷启动零预解码）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn score_bm25_topk(
        &self,
        terms: &[String],
        mask_words: &[u64],
        all_rows_active: bool,
        df_out: &mut [usize],
        extra_overlay_df: &[usize],
        total_docs: f32,
        avg_doc_len: f32,
        top_k: usize,
        query_idf_total_out: &mut f32,
        out: &mut Vec<(u32, f32, bool, u16, f32)>,
    ) {
        out.clear();
        *query_idf_total_out = 0.0;
        BM25_SCRATCH.with(|cell| {
            let mut buf = cell.borrow_mut();
            buf.touched.clear();
            if buf.scores.len() < self.record_count {
                buf.scores.resize(self.record_count, 0.0);
                buf.trig.resize(self.record_count, false);
                buf.info_hits.resize(self.record_count, 0);
                buf.matched_idf.resize(self.record_count, 0.0);
            }
            let doc_lens = self.doc_lens();
            let inv_avg_scale = 2.2 * avg_doc_len;
            let norm_bias = 0.3 * avg_doc_len;
            for (ti, term) in terms.iter().enumerate() {
                let is_info_term = term.chars().count() >= 2;
                let Some(post_bytes) = self.inverted_postings_bytes(term.as_str()) else {
                    if let Some(slot) = df_out.get_mut(ti) {
                        *slot = 0;
                    }
                    continue;
                };
                let chunks = post_bytes.as_chunks::<12>().0;
                let df = if all_rows_active {
                    chunks.len()
                } else {
                    let mut count = 0_usize;
                    for chunk in chunks {
                        let row = u32::from_le_bytes(chunk[0..4].try_into().unwrap_or([0; 4]));
                        if (row as usize) >= self.record_count {
                            continue;
                        }
                        let word = mask_words.get((row >> 6) as usize).copied().unwrap_or(0);
                        count += usize::from((word & (1_u64 << (row & 63))) != 0);
                    }
                    count
                };
                if let Some(slot) = df_out.get_mut(ti) {
                    *slot = df;
                }
                let total_df = (df + extra_overlay_df.get(ti).copied().unwrap_or(0)).max(1) as f32;
                let idf = ((total_docs - total_df + 0.5) / (total_df + 0.5) + 1.0)
                    .ln()
                    .max(0.0);
                if is_info_term && (df > 0 || extra_overlay_df.get(ti).copied().unwrap_or(0) > 0) {
                    *query_idf_total_out += idf;
                }
                for chunk in chunks {
                    let row = u32::from_le_bytes(chunk[0..4].try_into().unwrap_or([0; 4]));
                    if (row as usize) >= self.record_count {
                        continue;
                    }
                    if !all_rows_active {
                        let word = mask_words.get((row >> 6) as usize).copied().unwrap_or(0);
                        if (word & (1_u64 << (row & 63))) == 0 {
                            continue;
                        }
                    }
                    let ttf = f32::from_bits(u32::from_le_bytes(
                        chunk[4..8].try_into().unwrap_or([0; 4]),
                    ));
                    let trtf = f32::from_bits(u32::from_le_bytes(
                        chunk[8..12].try_into().unwrap_or([0; 4]),
                    ));
                    if ttf <= 0.0 && trtf <= 0.0 {
                        continue;
                    }
                    let idx = row as usize;
                    if buf.scores[idx] == 0.0 && !buf.trig[idx] {
                        buf.touched.push(row);
                    }
                    if trtf > 0.0 {
                        buf.trig[idx] = true;
                    }
                    if ttf > 0.0 {
                        let doc_len = doc_lens[idx] as f32;
                        let norm =
                            (ttf * inv_avg_scale) / (ttf * avg_doc_len + norm_bias + 0.9 * doc_len);
                        buf.scores[idx] += idf * norm;
                        if is_info_term {
                            buf.info_hits[idx] = buf.info_hits[idx].saturating_add(1);
                            buf.matched_idf[idx] += idf;
                        }
                    }
                }
            }
            let Bm25Scratch {
                scores,
                trig,
                info_hits,
                matched_idf,
                touched,
                out: scratch_out,
            } = &mut *buf;
            scratch_out.clear();
            let cmp_score = |a: &(u32, f32, bool, u16, f32), b: &(u32, f32, bool, u16, f32)| {
                b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0))
            };
            if top_k > 0 && touched.len() > top_k * 4 {
                scratch_out.reserve(top_k * 2);
                let mut min_kept: Option<(u32, f32)> = None;
                for &r in touched.iter() {
                    let idx = r as usize;
                    let sc = scores[idx];
                    let tg = trig[idx];
                    let ih = info_hits[idx];
                    let mi = matched_idf[idx];
                    scores[idx] = 0.0;
                    trig[idx] = false;
                    info_hits[idx] = 0;
                    matched_idf[idx] = 0.0;
                    if sc <= 0.0 {
                        continue;
                    }
                    if let Some((min_row, min_sc)) = min_kept
                        && (sc < min_sc || (sc == min_sc && r > min_row))
                    {
                        continue;
                    }
                    scratch_out.push((r, sc, tg, ih, mi));
                    if scratch_out.len() >= top_k * 2 {
                        scratch_out.select_nth_unstable_by(top_k - 1, cmp_score);
                        scratch_out.truncate(top_k);
                        min_kept = Some((scratch_out[top_k - 1].0, scratch_out[top_k - 1].1));
                    }
                }
            } else {
                scratch_out.reserve(touched.len());
                for &r in touched.iter() {
                    let idx = r as usize;
                    let sc = scores[idx];
                    let tg = trig[idx];
                    let ih = info_hits[idx];
                    let mi = matched_idf[idx];
                    scores[idx] = 0.0;
                    trig[idx] = false;
                    info_hits[idx] = 0;
                    matched_idf[idx] = 0.0;
                    if sc > 0.0 {
                        scratch_out.push((r, sc, tg, ih, mi));
                    }
                }
            }
            touched.clear();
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
        if self.dim == 0 || q_sq8.len() != self.dim || self.record_count == 0 || top_k == 0 {
            return Vec::new();
        }
        let Some(data_bytes) = self.record_count.checked_mul(self.stride) else {
            return Vec::new();
        };
        let Some(raw) = self.m_sq8.as_slice().get(64..64 + data_bytes) else {
            return Vec::new();
        };
        let matrix: &[i8] = bytemuck::cast_slice(raw);
        if self.record_count >= 8_192 {
            use rayon::prelude::*;
            const CHUNK_ROWS: usize = 4_096;
            const CHUNK_WORDS: usize = CHUNK_ROWS / 64;
            let num_chunks = self.record_count.div_ceil(CHUNK_ROWS);
            let mut merged: Vec<(u32, i32)> = (0..num_chunks)
                .into_par_iter()
                .flat_map_iter(|ci| {
                    let row_start = ci * CHUNK_ROWS;
                    let row_end = (row_start + CHUNK_ROWS).min(self.record_count);
                    let chunk_len = row_end - row_start;
                    let w_start = ci * CHUNK_WORDS;
                    let w_end = (w_start + chunk_len.div_ceil(64)).min(mask_words.len());
                    let chunk_mask = mask_words.get(w_start..w_end).unwrap_or(&[]);
                    let chunk_mat = &matrix[row_start * self.stride..row_end * self.stride];
                    let base = row_start as u32;
                    axon_memory_simd::topk_sq8_words(
                        q_sq8,
                        chunk_mat,
                        self.stride,
                        chunk_len,
                        chunk_mask,
                        top_k,
                    )
                    .into_iter()
                    .map(move |(local_row, dot)| (base + local_row, dot))
                })
                .collect();
            merged.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            merged.truncate(top_k);
            return merged;
        }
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
        let d_norm = self.f16_norm_sq(row).sqrt();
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
