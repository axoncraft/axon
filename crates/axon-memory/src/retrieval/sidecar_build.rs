//! 不可变代际侧车构建器：在 staging 目录生成全部 `.bin` 与 `manifest.json`，fsync 后原子发布。

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use axon_domain::{AxonError, AxonResult};
use axon_memory_mmap::layout::{
    CardHotMeta, CardStats, CompactEdge, FLAG_ARCHIVED, FLAG_DISPUTED, FLAG_HAS_MEDIA,
    FLAG_HAS_VECTOR, FLAG_PALACE_ANCHOR, FLAG_SUPERSEDED, InvertedEntry, RowPathMeta,
    SIDECAR_FORMAT_VERSION, TagBitmapEntry, UriEntry, push_header, push_pod_slice,
};
use axon_memory_mmap::layout::{
    MAGIC_BITMAPS, MAGIC_CSR_EDGES, MAGIC_CSR_IN_EDGES, MAGIC_CSR_IN_OFFSETS, MAGIC_CSR_OFFSETS,
    MAGIC_F16, MAGIC_F16_NORMS, MAGIC_INVERTED, MAGIC_L1_TEXTS, MAGIC_META, MAGIC_PATHS, MAGIC_SQ8,
    MAGIC_STATS,
};
use axon_memory_simd::quantize_sym_i8;
use roaring::RoaringBitmap;
use serde::{Deserialize, Serialize};

use crate::card::types::{CardLiveStats, MemoryCard, card_content_hash, estimate_l1_tokens};
use crate::library::CardTableSnapshot;
use crate::retrieval::knapsack::render_card_l1_text;
pub(crate) use crate::retrieval::sidecar_build_parts::card_token_maps;
use crate::retrieval::sidecar_build_parts::{
    build_reverse_csr, card_doc_token_len, load_prev_snapshot, load_stats_bases, modality_to_u8,
    persist_stats_snapshot, to_mmap_stats,
};
pub use crate::retrieval::sidecar_build_parts::{kind_to_u8, u8_to_kind};
use crate::storage::stats_wal::merge_card_stats;

/// 单个侧车文件的字节长度与 xxh3_64 校验和。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarFileMeta {
    /// 文件字节数。
    pub size: u64,
    /// 整文件 xxh3_64。
    pub xxh3: u64,
}

/// 代际清单（自描述所有变长段偏移，加载时逐文件校验尺寸与哈希）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SidecarManifest {
    /// 侧车格式版本。
    pub format_version: u32,
    /// 代际标识（目录名 `gen-<generation_id>`）。
    pub generation_id: String,
    /// 收录的卡片总行数（含归档/替代，检索用位图屏蔽）。
    pub record_count: u64,
    /// 向量维度（无向量为 0）。
    pub dim: u32,
    /// SQ8 行字节步长（64 的倍数）。
    pub stride: u32,
    /// 向量模型指纹。
    pub model_fingerprint: String,
    /// 全表平均正文词元长度。
    pub avg_doc_len: f64,
    /// `stats.bin` 已合并到的 `stats-wal.jsonl` 字节水位。
    pub wal_offset: u64,
    /// `paths.bin` 字符串池偏移。
    pub paths_pool_offset: u64,
    /// `paths.bin` 字符串池字节数。
    pub paths_pool_len: u64,
    /// `paths.bin` URI 二分目录偏移。
    pub paths_uri_entries_offset: u64,
    /// `inverted.bin` payload 区起点。
    pub inv_payload_offset: u64,
    /// `bitmaps.bin` 标签目录偏移。
    pub bitmap_tag_entries_offset: u64,
    /// `bitmaps.bin` 标签目录项数。
    pub bitmap_tag_count: u64,
    /// `bitmaps.bin` 标签 payload 区起点。
    pub bitmap_tag_payload_offset: u64,
    /// 全表文档词元总长（用于 O(1) 冷启）。
    #[serde(default)]
    pub base_doc_len_sum: u64,
    /// 可召回文档词元总长（用于 O(1) 冷启）。
    #[serde(default)]
    pub recallable_len_sum: u64,
    /// 除 `manifest.json` 外全部 `.bin` 的元信息。
    pub files: BTreeMap<String, SidecarFileMeta>,
}

/// `user_ref` 过滤用的 32 位折叠哈希（0 表示空）。
#[must_use]
pub fn user_ref_hash(user_ref: Option<&str>) -> u32 {
    let Some(u) = user_ref.map(str::trim).filter(|u| !u.is_empty()) else {
        return 0;
    };
    let h = xxhash_rust::xxh3::xxh3_64(u.as_bytes());
    ((h >> 32) as u32) ^ (h as u32) ^ 1
}

pub(crate) fn align_up(value: usize, align: usize) -> usize {
    (value + (align - 1)) & !(align - 1)
}

fn serialize_bitmap(bitmap: &RoaringBitmap) -> AxonResult<Vec<u8>> {
    let mut out = Vec::with_capacity(bitmap.serialized_size());
    bitmap
        .serialize_into(&mut out)
        .map_err(|e| AxonError::memory_persistence(format!("位图序列化失败: {e}")))?;
    Ok(out)
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

type PostingTfMap = HashMap<u32, f32>;
type TermPostingPair = (PostingTfMap, PostingTfMap);

pub(crate) struct BuiltFiles {
    pub(crate) manifest: SidecarManifest,
    pub(crate) blobs: Vec<(&'static str, Vec<u8>)>,
}

pub(crate) fn build_blobs(
    table: &CardTableSnapshot,
    library_root: &Path,
    generation_id: &str,
    wal_offset: u64,
    vectors: &dyn Fn(&MemoryCard) -> Option<Arc<Vec<f32>>>,
    model_fingerprint: String,
) -> AxonResult<BuiltFiles> {
    let mut cards: Vec<&MemoryCard> = table.cards_by_path.values().map(|entry| &entry.0).collect();
    cards.sort_by_key(|c| (c.card_id, c.uri.as_str()));
    let n = cards.len();
    let row_of_uri: HashMap<&str, u32> = cards
        .iter()
        .enumerate()
        .map(|(i, c)| (c.uri.as_str(), i as u32))
        .collect();

    // 统计基线与历史向量：优先读上一代 CURRENT 快照，缺失时从 telemetry/stats-snapshot.json 无损还原。
    let prev_snap = load_prev_snapshot(library_root);
    let (prev_offset, prev_bases) = load_stats_bases(library_root, prev_snap.as_ref());
    let prev_deltas =
        crate::storage::stats_wal::replay_wal_range(library_root, prev_offset, wal_offset);
    let inherit_vectors = prev_snap.as_ref().filter(|snap| {
        model_fingerprint != "disabled"
            && snap.dim() > 0
            && snap.manifest.model_fingerprint == model_fingerprint
    });

    let mut inherited_buf = Vec::new();
    let card_vecs: Vec<Option<Arc<Vec<f32>>>> = cards
        .iter()
        .map(|c| {
            if let Some(v) = vectors(c) {
                return Some(v);
            }
            let snap = inherit_vectors?;
            let row = snap.row_for_uri(&c.uri)?;
            if snap.hot_flags(row) & FLAG_HAS_VECTOR == 0 {
                return None;
            }
            if snap.stats_row(row).content_xxh3 != card_content_hash(c) {
                return None;
            }
            snap.fill_f16_row(row, &mut inherited_buf)
                .then(|| Arc::new(inherited_buf.clone()))
        })
        .collect();
    let dim = card_vecs
        .iter()
        .flatten()
        .map(|v| v.len())
        .find(|d| *d > 0)
        .unwrap_or(0);
    let stride = align_up(dim.max(1), 64);

    let mut hot_metas = Vec::with_capacity(n);
    let mut updated_arr = Vec::with_capacity(n);
    let mut last_active_arr = Vec::with_capacity(n);
    let mut doc_len_arr = Vec::with_capacity(n);
    let mut sq8_rows = vec![0_u8; n * stride];
    let mut f16_rows = vec![0_u16; n * stride];
    let mut f16_norm_sq = vec![0.0_f32; n];
    let mut l1_texts = Vec::with_capacity(n);
    let mut stats_rows = Vec::with_capacity(n);
    let mut row_path_meta = Vec::with_capacity(n);
    let mut paths_pool: Vec<u8> = Vec::new();
    let mut uri_entries: Vec<(UriEntry, String)> = Vec::with_capacity(n);

    let mut recallable = RoaringBitmap::new();
    let mut all_bits = RoaringBitmap::new();
    let mut kind_bits: [RoaringBitmap; 5] = Default::default();
    let mut anchor_bits = RoaringBitmap::new();
    let mut disputed_bits = RoaringBitmap::new();
    let mut personal_bits = RoaringBitmap::new();
    let mut tag_sets: HashMap<String, RoaringBitmap> = HashMap::new();

    // 倒排收集：term -> (token postings map row->tf, trigger postings map row->tf)
    let mut inv_terms: HashMap<String, TermPostingPair> = HashMap::new();
    let mut total_doc_len = 0_u64;
    let mut recallable_len_sum = 0_u64;

    for (i, card) in cards.iter().enumerate() {
        let row = i as u32;
        all_bits.insert(row);
        let superseded = table.is_superseded(card);
        let is_arch = card.archived || superseded;
        if !is_arch {
            recallable.insert(row);
        }
        let kc = kind_to_u8(card.kind);
        kind_bits[usize::from(kc)].insert(row);
        if kc <= 1 {
            personal_bits.insert(row);
        }
        if card.palace_anchor {
            anchor_bits.insert(row);
        }
        for tag in &card.tags {
            tag_sets.entry(tag.clone()).or_default().insert(row);
        }
        tag_sets
            .entry(format!("\x1fns:{}", card.namespace_ref))
            .or_default()
            .insert(row);
        let uhash = user_ref_hash(card.user_ref.as_deref());
        tag_sets
            .entry(format!("\x1fuser:{uhash:08x}"))
            .or_default()
            .insert(row);
        let mod_str = card.modality.trim().to_ascii_lowercase();
        let mod_key = if mod_str.is_empty() {
            "text"
        } else {
            mod_str.as_str()
        };
        tag_sets
            .entry(format!("\x1fmod:{mod_key}"))
            .or_default()
            .insert(row);

        let vec_opt = card_vecs[i].as_ref().filter(|v| !v.is_empty());
        let has_vec = vec_opt.is_some_and(|v| dim > 0 && v.len() == dim);
        if let Some(v) = vec_opt.filter(|v| !v.is_empty() && v.len() == dim) {
            let q = quantize_sym_i8(v);
            for (j, qv) in q.iter().enumerate() {
                sq8_rows[i * stride + j] = *qv as u8;
            }
            let mut norm_sq = 0.0_f32;
            for (j, fv) in v.iter().enumerate() {
                let h = half::f16::from_f32(*fv);
                f16_rows[i * stride + j] = h.to_bits();
                let hf = h.to_f32();
                norm_sq += hf * hf;
            }
            f16_norm_sq[i] = norm_sq;
        }

        let mut flags = 0_u8;
        if card.archived {
            flags |= FLAG_ARCHIVED;
        }
        if superseded {
            flags |= FLAG_SUPERSEDED | FLAG_ARCHIVED;
        }
        if card.palace_anchor {
            flags |= FLAG_PALACE_ANCHOR;
        }
        if has_vec {
            flags |= FLAG_HAS_VECTOR;
        }
        if card.body.contains("media/") {
            flags |= FLAG_HAS_MEDIA;
        }
        let l1 = render_card_l1_text(card.kind.as_str(), &card.title, &card.summary);
        let l1_tokens = estimate_l1_tokens(&l1).min(u32::from(u16::MAX)) as u16;
        let doc_len = card_doc_token_len(card);
        total_doc_len = total_doc_len.saturating_add(u64::from(doc_len));
        if !is_arch {
            recallable_len_sum = recallable_len_sum.saturating_add(u64::from(doc_len));
        }

        let current_hash = card_content_hash(card);
        let merged = prev_bases
            .get(&card.card_id)
            .filter(|(old_hash, _)| *old_hash == current_hash)
            .map(|(_, s)| *s);
        let base_stats = CardLiveStats {
            last_active_ms: merged.map_or(card.updated_at_ms, |m| {
                m.last_active_ms.max(card.updated_at_ms)
            }),
            recall_count: merged.map_or(0, |m| m.recall_count),
            success_count: merged.map_or(0, |m| m.success_count),
            fail_count: merged.map_or(0, |m| m.fail_count),
            cited_count: merged.map_or(0, |m| m.cited_count),
            confidence_offset_bp: merged.map_or(0, |m| m.confidence_offset_bp),
            importance_offset_bp: merged.map_or(0, |m| m.importance_offset_bp),
            unreferenced_streak: merged.map_or(0, |m| m.unreferenced_streak),
        };
        let delta = prev_deltas.get(&card.card_id).copied().unwrap_or_default();
        let combined = merge_card_stats(Some(to_mmap_stats(base_stats)), delta, card.updated_at_ms);
        let eff_conf = (i32::from(card.confidence_bp) + i32::from(combined.confidence_offset_bp))
            .clamp(1_000, 10_000) as u16;
        if !card.palace_anchor && eff_conf < 4_000 {
            flags |= FLAG_DISPUTED;
            disputed_bits.insert(row);
        }

        hot_metas.push(CardHotMeta {
            l1_tokens,
            strength_days: crate::aging::effective_strength_days(
                card.kind,
                combined.success_count,
                combined.fail_count,
            ) as u16,
            confidence_q8: ((u32::from(eff_conf) * 255) / 10_000) as u8,
            flags,
            kind: kc,
            access_hint: combined.recall_count.min(255) as u8,
            modality: modality_to_u8(&card.modality),
            _pad: [0; 7],
        });
        updated_arr.push(card.updated_at_ms);
        last_active_arr.push(combined.last_active_ms);
        doc_len_arr.push(doc_len);
        l1_texts.push(l1);
        stats_rows.push(CardStats {
            last_active_ms: combined.last_active_ms,
            content_xxh3: card_content_hash(card),
            access_count: combined.recall_count,
            cited_count: combined.cited_count,
            useful_count: combined.success_count,
            fail_count: combined.fail_count,
            confidence_offset_bp: combined.confidence_offset_bp,
            importance_offset_bp: combined.importance_offset_bp,
            unreferenced_streak: combined.unreferenced_streak,
            _pad: 0,
        });

        let uri_off = paths_pool.len() as u32;
        paths_pool.extend_from_slice(card.uri.as_bytes());
        let rel_off = paths_pool.len() as u32;
        paths_pool.extend_from_slice(card.relative_path.as_bytes());
        let ns_off = paths_pool.len() as u32;
        paths_pool.extend_from_slice(card.namespace_ref.as_bytes());
        row_path_meta.push(RowPathMeta {
            card_id: card.card_id,
            uri_off,
            uri_len: card.uri.len() as u32,
            rel_off,
            rel_len: card.relative_path.len() as u32,
            ns_off,
            ns_len: card.namespace_ref.len() as u32,
            user_hash: user_ref_hash(card.user_ref.as_deref()),
            _pad: 0,
        });
        uri_entries.push((
            UriEntry {
                uri_hash: xxhash_rust::xxh3::xxh3_64(card.uri.as_bytes()),
                uri_offset: uri_off,
                uri_len: card.uri.len() as u32,
                card_row: row,
                _pad: 0,
            },
            card.uri.clone(),
        ));

        let (token_tf, trig_tf, _) = card_token_maps(card);
        let all_keys: std::collections::HashSet<String> =
            token_tf.keys().chain(trig_tf.keys()).cloned().collect();
        for term in all_keys {
            let entry = inv_terms.entry(term.clone()).or_default();
            if let Some(&tf) = token_tf.get(&term) {
                entry.0.insert(row, tf);
            }
            if let Some(&tf) = trig_tf.get(&term) {
                entry.1.insert(row, tf);
            }
        }
    }

    // 1. meta.bin
    let mut meta_bin = Vec::new();
    push_header(&mut meta_bin, MAGIC_META, n as u64, 16);
    push_pod_slice(&mut meta_bin, &hot_metas);
    meta_bin.resize(align_up(meta_bin.len(), 64), 0);
    push_pod_slice(&mut meta_bin, &updated_arr);
    push_pod_slice(&mut meta_bin, &last_active_arr);
    push_pod_slice(&mut meta_bin, &doc_len_arr);

    // 2. vectors_sq8.bin / 3. vectors_f16.bin
    let mut sq8_bin = Vec::with_capacity(64 + sq8_rows.len());
    push_header(&mut sq8_bin, MAGIC_SQ8, n as u64, stride as u32);
    sq8_bin.extend_from_slice(&sq8_rows);
    let mut f16_bin = Vec::with_capacity(64 + f16_rows.len() * 2);
    push_header(&mut f16_bin, MAGIC_F16, n as u64, (stride * 2) as u32);
    push_pod_slice(&mut f16_bin, &f16_rows);

    // 4. csr_offsets.bin / 5. csr_edges.bin（含 Hebbian 共现边 edge_type=5）
    let mut coact_map: HashMap<u64, Vec<(u32, u8)>> = HashMap::new();
    let row_of_card_id: HashMap<u64, u32> = cards
        .iter()
        .enumerate()
        .map(|(i, c)| (c.card_id, i as u32))
        .collect();
    for (id_a, id_b, cnt) in crate::storage::coactivation::load_coactivation_edges(library_root, 2)
    {
        if let (Some(&ra), Some(&rb)) = (row_of_card_id.get(&id_a), row_of_card_id.get(&id_b)) {
            let w = (160_u32 + cnt.min(10) * 9).min(250) as u8;
            coact_map.entry(id_a).or_default().push((rb, w));
            coact_map.entry(id_b).or_default().push((ra, w));
        }
    }
    let mut csr_offsets = Vec::with_capacity(n + 1);
    let mut edges: Vec<CompactEdge> = Vec::new();
    for (i, card) in cards.iter().enumerate() {
        csr_offsets.push(edges.len() as u32);
        let mut push_edge = |target: u32, edge_type: u8, weight_q8: u8| {
            if target as usize != i {
                edges.push(CompactEdge {
                    target,
                    edge_type,
                    weight_q8,
                    _pad: 0,
                });
            }
        };
        for dep in &card.depends_on {
            if let Some(&t) = row_of_uri.get(dep.as_str()) {
                push_edge(t, 0, 220);
            }
        }
        for old_uri in &card.supersedes {
            if let Some(&t) = row_of_uri.get(old_uri.as_str()) {
                push_edge(t, 1, 255);
            }
        }
        for src_uri in &card.derived_from {
            if let Some(&t) = row_of_uri.get(src_uri.as_str()) {
                push_edge(t, 2, 210);
            }
        }
        for cause_uri in &card.caused_by {
            if let Some(&t) = row_of_uri.get(cause_uri.as_str()) {
                push_edge(t, 3, 210);
            }
        }
        for tag in &card.tags {
            if let Some(set) = tag_sets.get(tag) {
                for other in set.iter().take(4) {
                    if other != i as u32 {
                        push_edge(other, 4, 128);
                    }
                }
            }
        }
        if let Some(co_targets) = coact_map.get(&card.card_id) {
            for &(other_row, weight_q8) in co_targets {
                push_edge(other_row, 5, weight_q8);
            }
        }
    }
    csr_offsets.push(edges.len() as u32);
    let mut csr_off_bin = Vec::new();
    push_header(
        &mut csr_off_bin,
        MAGIC_CSR_OFFSETS,
        csr_offsets.len() as u64,
        4,
    );
    push_pod_slice(&mut csr_off_bin, &csr_offsets);
    let mut csr_edge_bin = Vec::new();
    push_header(&mut csr_edge_bin, MAGIC_CSR_EDGES, edges.len() as u64, 8);
    push_pod_slice(&mut csr_edge_bin, &edges);

    let (csr_in_offsets, csr_in_edges) = build_reverse_csr(n, &csr_offsets, &edges);
    let mut csr_in_off_bin = Vec::new();
    push_header(
        &mut csr_in_off_bin,
        MAGIC_CSR_IN_OFFSETS,
        csr_in_offsets.len() as u64,
        4,
    );
    push_pod_slice(&mut csr_in_off_bin, &csr_in_offsets);
    let mut csr_in_edge_bin = Vec::new();
    push_header(
        &mut csr_in_edge_bin,
        MAGIC_CSR_IN_EDGES,
        csr_in_edges.len() as u64,
        8,
    );
    push_pod_slice(&mut csr_in_edge_bin, &csr_in_edges);

    let mut f16_norms_bin = Vec::with_capacity(64 + n * 4);
    push_header(&mut f16_norms_bin, MAGIC_F16_NORMS, n as u64, 4);
    push_pod_slice(&mut f16_norms_bin, &f16_norm_sq);

    // 6. inverted.bin
    let mut inv_sorted: Vec<(String, PostingTfMap, PostingTfMap)> = inv_terms
        .into_iter()
        .map(|(term, (tf, ttf))| (term, tf, ttf))
        .collect();
    inv_sorted.sort_by(|a, b| {
        xxhash_rust::xxh3::xxh3_64(a.0.as_bytes())
            .cmp(&xxhash_rust::xxh3::xxh3_64(b.0.as_bytes()))
            .then_with(|| a.0.cmp(&b.0))
    });
    let inv_payload_offset = align_up(64 + inv_sorted.len() * 24, 8);
    let mut inv_entries: Vec<InvertedEntry> = Vec::with_capacity(inv_sorted.len());
    let mut inv_payloads: Vec<u8> = Vec::new();
    for (term, tf_map, ttf_map) in &inv_sorted {
        let mut all_rows: Vec<u32> = tf_map.keys().chain(ttf_map.keys()).copied().collect();
        all_rows.sort_unstable();
        all_rows.dedup();
        let bitmap: RoaringBitmap = all_rows.iter().copied().collect();
        let bmp_bytes = serialize_bitmap(&bitmap)?;
        let mut p = Vec::with_capacity(term.len() + 4 + bmp_bytes.len() + all_rows.len() * 12);
        p.extend_from_slice(term.as_bytes());
        push_u32(&mut p, bmp_bytes.len() as u32);
        p.extend_from_slice(&bmp_bytes);
        for r in &all_rows {
            push_u32(&mut p, *r);
            push_u32(&mut p, tf_map.get(r).copied().unwrap_or(0.0).to_bits());
            push_u32(&mut p, ttf_map.get(r).copied().unwrap_or(0.0).to_bits());
        }
        inv_entries.push(InvertedEntry {
            term_hash: xxhash_rust::xxh3::xxh3_64(term.as_bytes()),
            payload_offset: inv_payloads.len() as u64,
            payload_len: p.len() as u32,
            term_len: term.len() as u16,
            _pad: 0,
        });
        inv_payloads.extend_from_slice(&p);
    }
    let mut inv_bin = Vec::with_capacity(inv_payload_offset + inv_payloads.len());
    push_header(&mut inv_bin, MAGIC_INVERTED, inv_entries.len() as u64, 24);
    push_pod_slice(&mut inv_bin, &inv_entries);
    inv_bin.resize(inv_payload_offset, 0);
    inv_bin.extend_from_slice(&inv_payloads);

    // 7. bitmaps.bin
    let fixed_masks = [
        recallable.clone(),
        kind_bits[0].clone(),
        kind_bits[1].clone(),
        kind_bits[2].clone(),
        kind_bits[3].clone(),
        kind_bits[4].clone(),
        anchor_bits,
        all_bits,
        disputed_bits,
        personal_bits,
    ];
    let mut bmp_bin = vec![0_u8; 64 + 10 * 16];
    for (slot, bm) in fixed_masks.iter().enumerate() {
        let pos = align_up(bmp_bin.len(), 8);
        bmp_bin.resize(pos, 0);
        let bytes = serialize_bitmap(bm)?;
        let off = bmp_bin.len() as u64;
        bmp_bin.extend_from_slice(&bytes);
        let entry_pos = 64 + slot * 16;
        bmp_bin[entry_pos..entry_pos + 8].copy_from_slice(&off.to_le_bytes());
        bmp_bin[entry_pos + 8..entry_pos + 16].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
    }
    push_u32(&mut bmp_bin, tag_sets.len() as u32);
    push_u32(&mut bmp_bin, 0);
    let bitmap_tag_entries_offset = align_up(bmp_bin.len(), 8) as u64;
    bmp_bin.resize(bitmap_tag_entries_offset as usize, 0);
    let mut tag_sorted: Vec<(String, RoaringBitmap)> = tag_sets.into_iter().collect();
    tag_sorted.sort_by(|a, b| {
        xxhash_rust::xxh3::xxh3_64(a.0.as_bytes())
            .cmp(&xxhash_rust::xxh3::xxh3_64(b.0.as_bytes()))
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut tag_entries: Vec<TagBitmapEntry> = Vec::with_capacity(tag_sorted.len());
    let mut tag_payloads = Vec::new();
    for (tag, set) in &tag_sorted {
        let bmp_bytes = serialize_bitmap(set)?;
        let mut p = Vec::with_capacity(tag.len() + 4 + bmp_bytes.len());
        p.extend_from_slice(tag.as_bytes());
        push_u32(&mut p, bmp_bytes.len() as u32);
        p.extend_from_slice(&bmp_bytes);
        tag_entries.push(TagBitmapEntry {
            tag_hash: xxhash_rust::xxh3::xxh3_64(tag.as_bytes()),
            payload_offset: tag_payloads.len() as u64,
            payload_len: p.len() as u32,
            tag_len: tag.len() as u16,
            _pad: 0,
        });
        tag_payloads.extend_from_slice(&p);
    }
    push_pod_slice(&mut bmp_bin, &tag_entries);
    let bitmap_tag_payload_offset = align_up(bmp_bin.len(), 8) as u64;
    bmp_bin.resize(bitmap_tag_payload_offset as usize, 0);
    bmp_bin.extend_from_slice(&tag_payloads);
    bmp_bin[..64].copy_from_slice(
        &axon_memory_mmap::layout::SidecarHeader::new(MAGIC_BITMAPS, fixed_masks.len() as u64, 0)
            .to_le_bytes(),
    );

    // 8. l1_texts.bin
    let mut l1_offsets = Vec::with_capacity(n + 1);
    let mut l1_pool = Vec::new();
    for text in &l1_texts {
        l1_offsets.push(l1_pool.len() as u32);
        l1_pool.extend_from_slice(text.as_bytes());
    }
    l1_offsets.push(l1_pool.len() as u32);
    let mut l1_bin = Vec::new();
    push_header(&mut l1_bin, MAGIC_L1_TEXTS, n as u64, 0);
    push_pod_slice(&mut l1_bin, &l1_offsets);
    l1_bin.extend_from_slice(&l1_pool);

    // 9. paths.bin
    uri_entries.sort_by(|a, b| a.0.uri_hash.cmp(&b.0.uri_hash).then_with(|| a.1.cmp(&b.1)));
    let path_metas: Vec<RowPathMeta> = row_path_meta;
    let paths_pool_offset = align_up(64 + path_metas.len() * 40, 64) as u64;
    let paths_pool_len = paths_pool.len() as u64;
    let paths_uri_entries_offset =
        align_up(paths_pool_offset as usize + paths_pool.len(), 8) as u64;
    let mut paths_bin = Vec::new();
    push_header(&mut paths_bin, MAGIC_PATHS, n as u64, 40);
    push_pod_slice(&mut paths_bin, &path_metas);
    paths_bin.resize(paths_pool_offset as usize, 0);
    paths_bin.extend_from_slice(&paths_pool);
    paths_bin.resize(paths_uri_entries_offset as usize, 0);
    let uri_only: Vec<UriEntry> = uri_entries.into_iter().map(|(u, _)| u).collect();
    push_pod_slice(&mut paths_bin, &uri_only);

    // 10. stats.bin + 持久化 telemetry/stats-snapshot.json（rm -rf .index/ 后可无损还原代谢统计）
    let mut stats_bin = Vec::new();
    push_header(&mut stats_bin, MAGIC_STATS, n as u64, 40);
    push_pod_slice(&mut stats_bin, &stats_rows);
    persist_stats_snapshot(library_root, wal_offset, &cards, &stats_rows);

    let blobs = vec![
        ("meta.bin", meta_bin),
        ("vectors_sq8.bin", sq8_bin),
        ("vectors_f16.bin", f16_bin),
        ("f16_norms.bin", f16_norms_bin),
        ("csr_offsets.bin", csr_off_bin),
        ("csr_edges.bin", csr_edge_bin),
        ("csr_in_offsets.bin", csr_in_off_bin),
        ("csr_in_edges.bin", csr_in_edge_bin),
        ("inverted.bin", inv_bin),
        ("bitmaps.bin", bmp_bin),
        ("l1_texts.bin", l1_bin),
        ("paths.bin", paths_bin),
        ("stats.bin", stats_bin),
    ];
    let mut files = BTreeMap::new();
    for (name, data) in &blobs {
        files.insert(
            (*name).to_owned(),
            SidecarFileMeta {
                size: data.len() as u64,
                xxh3: xxhash_rust::xxh3::xxh3_64(data),
            },
        );
    }
    let avg_doc_len = if n == 0 {
        1.0
    } else {
        (total_doc_len as f64 / n as f64).max(1.0)
    };
    Ok(BuiltFiles {
        manifest: SidecarManifest {
            format_version: SIDECAR_FORMAT_VERSION,
            generation_id: generation_id.to_owned(),
            record_count: n as u64,
            dim: dim as u32,
            stride: stride as u32,
            model_fingerprint,
            avg_doc_len,
            wal_offset,
            paths_pool_offset,
            paths_pool_len,
            paths_uri_entries_offset,
            inv_payload_offset: inv_payload_offset as u64,
            bitmap_tag_entries_offset,
            bitmap_tag_count: tag_sorted.len() as u64,
            bitmap_tag_payload_offset,
            base_doc_len_sum: total_doc_len,
            recallable_len_sum,
            files,
        },
        blobs,
    })
}
