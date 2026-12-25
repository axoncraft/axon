use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Cursor;
use std::path::Path;

use axon_domain::{AxonError, AxonResult};
use axon_memory_mmap::MappedBytes;
use axon_memory_mmap::layout::{
    CardHotMeta, CardStats, CompactEdge, InvertedEntry, MAGIC_BITMAPS, MAGIC_CSR_EDGES,
    MAGIC_CSR_OFFSETS, MAGIC_F16, MAGIC_INVERTED, MAGIC_L1_TEXTS, MAGIC_META, MAGIC_PATHS,
    MAGIC_SQ8, MAGIC_STATS, RowPathMeta, SIDECAR_FORMAT_VERSION, SidecarHeader, TagBitmapEntry,
    UriEntry, cast_slice_at,
};
use roaring::RoaringBitmap;

use super::sidecar_build::{SidecarManifest, align_up};
use super::sidecar_snapshot::{IndexSnapshot, Posting, bitmap_to_words};
use crate::storage::stats_wal::parse_current_line;

pub(crate) fn pool_str_in(pool: &[u8], off: u32, len: u32) -> &str {
    let start = off as usize;
    let end = start.saturating_add(len as usize);
    pool.get(start..end)
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("")
}

fn read_fixed_bitmap(bmp_bytes: &[u8], slot: usize) -> AxonResult<RoaringBitmap> {
    let entry_pos = 64 + slot * 16;
    let end = entry_pos + 16;
    let dir = bmp_bytes
        .get(entry_pos..end)
        .ok_or_else(|| AxonError::memory_persistence("bitmaps.bin 固定槽位目录越界"))?;
    let off = u64::from_le_bytes(dir[0..8].try_into().unwrap_or([0; 8])) as usize;
    let len = u64::from_le_bytes(dir[8..16].try_into().unwrap_or([0; 8])) as usize;
    let data_end = off
        .checked_add(len)
        .ok_or_else(|| AxonError::memory_persistence("bitmaps.bin 位图偏移溢出"))?;
    let slice = bmp_bytes
        .get(off..data_end)
        .ok_or_else(|| AxonError::memory_persistence("bitmaps.bin 位图数据越界"))?;
    RoaringBitmap::deserialize_from(&mut Cursor::new(slice))
        .map_err(|e| AxonError::memory_persistence(format!("bitmaps.bin 位图反序列化失败: {e}")))
}

fn map_verified(gen_dir: &Path, name: &str, manifest: &SidecarManifest) -> AxonResult<MappedBytes> {
    let expected = manifest
        .files
        .get(name)
        .ok_or_else(|| AxonError::memory_persistence(format!("manifest 缺少文件条目: {name}")))?;
    let path = gen_dir.join(name);
    let file = File::open(&path)
        .map_err(|e| AxonError::memory_persistence(format!("打开侧车 {name} 失败: {e}")))?;
    let len = file
        .metadata()
        .map_err(|e| AxonError::memory_persistence(format!("读取侧车 {name} 元数据失败: {e}")))?
        .len();
    if len != expected.size || len == 0 {
        return Err(AxonError::memory_persistence(format!(
            "侧车 {name} 尺寸不匹配: 实际 {len} 期望 {}",
            expected.size
        )));
    }
    let mapped = MappedBytes::map_file(&file)
        .map_err(|e| AxonError::memory_persistence(format!("mmap {name} 失败: {e}")))?;
    if xxhash_rust::xxh3::xxh3_64(mapped.as_slice()) != expected.xxh3 {
        return Err(AxonError::memory_persistence(format!(
            "侧车 {name} xxh3_64 校验失败（文件已损坏）"
        )));
    }
    Ok(mapped)
}

fn parse_magic(mapped: &MappedBytes, magic: [u8; 4], name: &str) -> AxonResult<SidecarHeader> {
    SidecarHeader::parse(mapped.as_slice(), magic)
        .map_err(|e| AxonError::memory_persistence(format!("侧车 {name} 文件头非法: {e}")))
}

fn read_u32_le(bytes: &[u8]) -> u32 {
    bytes
        .get(..4)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_le_bytes)
        .unwrap_or(0)
}

pub(crate) fn open_snapshot(library_root: &Path, gen_name: &str) -> AxonResult<IndexSnapshot> {
    if !gen_name.starts_with("gen-") || gen_name.contains('/') || gen_name.contains('\\') {
        return Err(AxonError::memory_persistence(format!(
            "非法代际目录名: {gen_name}"
        )));
    }
    let gen_dir = library_root.join(".index").join(gen_name);
    let manifest_raw = fs::read(gen_dir.join("manifest.json"))
        .map_err(|e| AxonError::memory_persistence(format!("读取 manifest.json 失败: {e}")))?;
    let manifest: SidecarManifest = serde_json::from_slice(&manifest_raw)
        .map_err(|e| AxonError::memory_persistence(format!("解析 manifest.json 失败: {e}")))?;
    if manifest.format_version != SIDECAR_FORMAT_VERSION {
        return Err(AxonError::memory_persistence(format!(
            "manifest 格式版本不支持: {}",
            manifest.format_version
        )));
    }
    if gen_name != format!("gen-{}", manifest.generation_id) {
        return Err(AxonError::memory_persistence(
            "代际目录名与 manifest generation_id 不一致",
        ));
    }
    let record_count = usize::try_from(manifest.record_count)
        .map_err(|_| AxonError::memory_persistence("record_count 超出平台 usize"))?;
    let dim = manifest.dim as usize;
    let stride = manifest.stride as usize;
    if stride == 0 || (dim > 0 && stride < dim) {
        return Err(AxonError::memory_persistence("向量 stride 配置非法"));
    }

    let m_meta = map_verified(&gen_dir, "meta.bin", &manifest)?;
    let m_sq8 = map_verified(&gen_dir, "vectors_sq8.bin", &manifest)?;
    let m_f16 = map_verified(&gen_dir, "vectors_f16.bin", &manifest)?;
    let expected_sq8_len = record_count
        .checked_mul(stride)
        .and_then(|n| n.checked_add(64))
        .ok_or_else(|| AxonError::memory_persistence("vectors_sq8 尺寸溢出"))?;
    let expected_f16_len = record_count
        .checked_mul(stride)
        .and_then(|n| n.checked_mul(2))
        .and_then(|n| n.checked_add(64))
        .ok_or_else(|| AxonError::memory_persistence("vectors_f16 尺寸溢出"))?;
    if m_sq8.len() < expected_sq8_len {
        return Err(AxonError::memory_persistence(
            "vectors_sq8.bin 数据长度越界",
        ));
    }
    if m_f16.len() < expected_f16_len {
        return Err(AxonError::memory_persistence(
            "vectors_f16.bin 数据长度越界",
        ));
    }
    let m_csr_off = map_verified(&gen_dir, "csr_offsets.bin", &manifest)?;
    let m_csr_edges = map_verified(&gen_dir, "csr_edges.bin", &manifest)?;
    let m_inv = map_verified(&gen_dir, "inverted.bin", &manifest)?;
    let m_bmp = map_verified(&gen_dir, "bitmaps.bin", &manifest)?;
    let m_l1 = map_verified(&gen_dir, "l1_texts.bin", &manifest)?;
    let m_paths = map_verified(&gen_dir, "paths.bin", &manifest)?;
    let m_stats = map_verified(&gen_dir, "stats.bin", &manifest)?;

    let checks = [
        (&m_meta, MAGIC_META, "meta.bin"),
        (&m_sq8, MAGIC_SQ8, "vectors_sq8.bin"),
        (&m_f16, MAGIC_F16, "vectors_f16.bin"),
        (&m_csr_off, MAGIC_CSR_OFFSETS, "csr_offsets.bin"),
        (&m_csr_edges, MAGIC_CSR_EDGES, "csr_edges.bin"),
        (&m_inv, MAGIC_INVERTED, "inverted.bin"),
        (&m_bmp, MAGIC_BITMAPS, "bitmaps.bin"),
        (&m_l1, MAGIC_L1_TEXTS, "l1_texts.bin"),
        (&m_paths, MAGIC_PATHS, "paths.bin"),
        (&m_stats, MAGIC_STATS, "stats.bin"),
    ];
    for (m, magic, name) in &checks {
        parse_magic(m, *magic, name)?;
    }

    let recallable_bits = read_fixed_bitmap(m_bmp.as_slice(), 0)?;
    let kind_bits = [
        read_fixed_bitmap(m_bmp.as_slice(), 1)?,
        read_fixed_bitmap(m_bmp.as_slice(), 2)?,
        read_fixed_bitmap(m_bmp.as_slice(), 3)?,
        read_fixed_bitmap(m_bmp.as_slice(), 4)?,
        read_fixed_bitmap(m_bmp.as_slice(), 5)?,
    ];
    let anchor_bits = read_fixed_bitmap(m_bmp.as_slice(), 6)?;
    let all_bits = read_fixed_bitmap(m_bmp.as_slice(), 7)?;

    // 预验证所有定长数组与偏移表边界，确保后续热路径索引绝不越界。
    cast_slice_at::<CardHotMeta>(m_meta.as_slice(), 64, record_count)
        .map_err(AxonError::memory_persistence)?;
    let u64_base = align_up(64 + 16 * record_count, 64);
    cast_slice_at::<u64>(m_meta.as_slice(), u64_base, record_count * 2)
        .map_err(AxonError::memory_persistence)?;
    cast_slice_at::<u32>(
        m_meta.as_slice(),
        u64_base + 16 * record_count,
        record_count,
    )
    .map_err(AxonError::memory_persistence)?;
    cast_slice_at::<RowPathMeta>(m_paths.as_slice(), 64, record_count)
        .map_err(AxonError::memory_persistence)?;
    cast_slice_at::<CardStats>(m_stats.as_slice(), 64, record_count)
        .map_err(AxonError::memory_persistence)?;
    cast_slice_at::<u32>(m_l1.as_slice(), 64, record_count + 1)
        .map_err(AxonError::memory_persistence)?;
    cast_slice_at::<u32>(m_csr_off.as_slice(), 64, record_count + 1)
        .map_err(AxonError::memory_persistence)?;
    cast_slice_at::<UriEntry>(
        m_paths.as_slice(),
        manifest.paths_uri_entries_offset as usize,
        record_count,
    )
    .map_err(AxonError::memory_persistence)?;
    if manifest.inv_payload_offset as usize > m_inv.len()
        || manifest.bitmap_tag_entries_offset as usize > m_bmp.len()
        || manifest.bitmap_tag_payload_offset as usize > m_bmp.len()
    {
        return Err(AxonError::memory_persistence("侧车变长区段偏移越界"));
    }
    cast_slice_at::<TagBitmapEntry>(
        m_bmp.as_slice(),
        manifest.bitmap_tag_entries_offset as usize,
        manifest.bitmap_tag_count as usize,
    )
    .map_err(AxonError::memory_persistence)?;

    let meta_u64s = cast_slice_at::<u64>(m_meta.as_slice(), u64_base, record_count * 2)
        .map_err(AxonError::memory_persistence)?;
    let updated_arr: Vec<u64> = meta_u64s[..record_count].to_vec();
    let doc_lens: Vec<u32> = cast_slice_at::<u32>(
        m_meta.as_slice(),
        u64_base + 16 * record_count,
        record_count,
    )
    .map_err(AxonError::memory_persistence)?
    .to_vec();
    let l1_offsets = cast_slice_at::<u32>(m_l1.as_slice(), 64, record_count + 1)
        .map_err(AxonError::memory_persistence)?
        .to_vec();
    let csr_offsets = cast_slice_at::<u32>(m_csr_off.as_slice(), 64, record_count + 1)
        .map_err(AxonError::memory_persistence)?
        .to_vec();
    let edge_total = csr_offsets.last().copied().unwrap_or(0) as usize;
    let csr_edges = cast_slice_at::<CompactEdge>(m_csr_edges.as_slice(), 64, edge_total)
        .map_err(AxonError::memory_persistence)?
        .to_vec();
    let stats_cache = cast_slice_at::<CardStats>(m_stats.as_slice(), 64, record_count)
        .map_err(AxonError::memory_persistence)?
        .to_vec();
    let hot_meta_cache = cast_slice_at::<CardHotMeta>(m_meta.as_slice(), 64, record_count)
        .map_err(AxonError::memory_persistence)?
        .to_vec();
    let path_meta_cache = cast_slice_at::<RowPathMeta>(m_paths.as_slice(), 64, record_count)
        .map_err(AxonError::memory_persistence)?
        .to_vec();
    let paths_pool_cache = {
        let start = manifest.paths_pool_offset as usize;
        let end = start.saturating_add(manifest.paths_pool_len as usize);
        m_paths
            .as_slice()
            .get(start..end)
            .ok_or_else(|| AxonError::memory_persistence("paths_pool 越界"))?
            .to_vec()
    };

    let l1_pool_start = 64 + 4 * (record_count + 1);
    let l1_total = l1_offsets.last().copied().unwrap_or(0) as usize;
    let l1_pool_cache = m_l1
        .as_slice()
        .get(l1_pool_start..l1_pool_start + l1_total)
        .ok_or_else(|| AxonError::memory_persistence("l1_texts pool 越界"))?
        .to_vec();

    // 倒排目录按 term_hash 排序，同 hash 项连续，按哈希分组预解码到 HashMap。
    let inv_dir_count = (manifest.inv_payload_offset as usize).saturating_sub(64) / 24;
    let inv_dir = cast_slice_at::<InvertedEntry>(m_inv.as_slice(), 64, inv_dir_count)
        .map_err(AxonError::memory_persistence)?;
    let inv_bytes = m_inv.as_slice();
    let payload_base = manifest.inv_payload_offset as usize;
    let mut postings_cache: HashMap<String, Vec<Posting>> = HashMap::with_capacity(inv_dir.len());
    for e in inv_dir {
        let p_start = payload_base + e.payload_offset as usize;
        let p_end = p_start.saturating_add(e.payload_len as usize);
        let Some(p) = inv_bytes.get(p_start..p_end) else {
            return Err(AxonError::memory_persistence("inverted payload 越界"));
        };
        let tl = e.term_len as usize;
        let Some(term_bytes) = p.get(..tl) else {
            return Err(AxonError::memory_persistence("inverted term 越界"));
        };
        let Ok(term) = std::str::from_utf8(term_bytes) else {
            return Err(AxonError::memory_persistence("inverted term 非 UTF-8"));
        };
        let bmp_len = read_u32_le(p.get(tl..tl + 4).unwrap_or(&[])) as usize;
        let posts_start = tl + 4 + bmp_len;
        let Some(post_bytes) = p.get(posts_start..) else {
            return Err(AxonError::memory_persistence("inverted postings 越界"));
        };
        let entry_vec = postings_cache.entry(term.to_owned()).or_default();
        for chunk in post_bytes.as_chunks::<12>().0 {
            let row = u32::from_le_bytes(chunk[0..4].try_into().unwrap_or([0; 4]));
            if (row as usize) < record_count {
                entry_vec.push(Posting {
                    row,
                    ttf: f32::from_bits(u32::from_le_bytes(
                        chunk[4..8].try_into().unwrap_or([0; 4]),
                    )),
                    trtf: f32::from_bits(u32::from_le_bytes(
                        chunk[8..12].try_into().unwrap_or([0; 4]),
                    )),
                });
            }
        }
    }
    for vec in postings_cache.values_mut() {
        vec.sort_by_key(|p| p.row);
    }

    let tag_entries = cast_slice_at::<TagBitmapEntry>(
        m_bmp.as_slice(),
        manifest.bitmap_tag_entries_offset as usize,
        manifest.bitmap_tag_count as usize,
    )
    .map_err(AxonError::memory_persistence)?;
    let mut bitmaps_cache: Vec<(String, RoaringBitmap)> = Vec::with_capacity(tag_entries.len());
    for te in tag_entries {
        let p_start = manifest.bitmap_tag_payload_offset as usize + te.payload_offset as usize;
        let p_end = p_start + te.payload_len as usize;
        if let Some(p) = m_bmp.as_slice().get(p_start..p_end) {
            let tl = te.tag_len as usize;
            if let Some(tag_bytes) = p.get(..tl)
                && let Ok(tag) = std::str::from_utf8(tag_bytes)
            {
                let bmp_len = read_u32_le(p.get(tl..tl + 4).unwrap_or(&[])) as usize;
                let b_start = tl + 4;
                if let Some(bytes) = p.get(b_start..b_start + bmp_len)
                    && let Ok(bm) = RoaringBitmap::deserialize_from(&mut Cursor::new(bytes))
                {
                    bitmaps_cache.push((tag.to_owned(), bm));
                }
            }
        }
    }
    bitmaps_cache.sort_by(|a, b| a.0.cmp(&b.0));

    let mut row_by_card_id = HashMap::with_capacity(record_count);
    let mut row_by_uri = HashMap::with_capacity(record_count);
    let word_len = record_count.div_ceil(64);
    let mut ns_words: HashMap<String, Vec<u64>> = HashMap::new();
    let mut user_words: HashMap<u32, Vec<u64>> = HashMap::new();
    let mut personal_words = vec![0_u64; word_len];
    let mut base_doc_len_sum = 0_u64;
    let mut recallable_len_sum = 0_u64;
    let mut f16_norm_sq = Vec::with_capacity(record_count);
    for row in 0..record_count {
        let pm = &path_meta_cache[row];
        row_by_card_id.insert(pm.card_id, row as u32);
        let row_u32 = row as u32;
        row_by_uri.insert(
            pool_str_in(&paths_pool_cache, pm.uri_off, pm.uri_len).to_owned(),
            row_u32,
        );
        ns_words
            .entry(pool_str_in(&paths_pool_cache, pm.ns_off, pm.ns_len).to_owned())
            .or_insert_with(|| vec![0_u64; word_len])[row >> 6] |= 1_u64 << (row & 63);
        user_words
            .entry(pm.user_hash)
            .or_insert_with(|| vec![0_u64; word_len])[row >> 6] |= 1_u64 << (row & 63);
        if hot_meta_cache[row].kind <= 1 {
            personal_words[row >> 6] |= 1_u64 << (row & 63);
        }
        base_doc_len_sum += u64::from(doc_lens[row]);
        if recallable_bits.contains(row as u32) {
            recallable_len_sum += u64::from(doc_lens[row]);
        }
        let byte_off = 64 + row * stride * 2;
        let norm_sq = if dim > 0 && byte_off + dim * 2 <= m_f16.len() {
            let mut s = 0.0_f32;
            for b in m_f16.as_slice()[byte_off..byte_off + dim * 2]
                .as_chunks::<2>()
                .0
            {
                let bits = u16::from_le_bytes(*b);
                let v = half::f16::from_bits(bits).to_f32();
                s += v * v;
            }
            s
        } else {
            0.0
        };
        f16_norm_sq.push(norm_sq);
    }

    let recallable_words = bitmap_to_words(&recallable_bits, word_len);
    let kind_words: [Vec<u64>; 5] =
        std::array::from_fn(|i| bitmap_to_words(&kind_bits[i], word_len));
    let effective_wal_offset = manifest.wal_offset;
    Ok(IndexSnapshot {
        gen_name: gen_name.to_owned(),
        gen_dir: gen_dir.clone(),
        manifest,
        effective_wal_offset,
        record_count,
        dim,
        stride,
        m_sq8,
        m_f16,
        doc_lens,
        updated_arr,
        postings_cache,
        l1_offsets,
        l1_pool_cache,
        csr_offsets,
        csr_edges,
        hot_meta_cache,
        path_meta_cache,
        paths_pool_cache,
        stats_cache,
        bitmaps_cache,
        row_by_card_id,
        row_by_uri,
        recallable_words,
        kind_words,
        ns_words,
        personal_words,
        user_words,
        base_doc_len_sum,
        recallable_len_sum,
        f16_norm_sq,
        recallable_bits,
        kind_bits,
        anchor_bits,
        all_bits,
    })
}

pub(crate) fn open_snapshot_from_current(library_root: &Path) -> AxonResult<Option<IndexSnapshot>> {
    let path = library_root.join(".index").join("CURRENT");
    let raw = match fs::read_to_string(&path) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(AxonError::memory_persistence(format!(
                "读取 CURRENT 失败: {e}"
            )));
        }
    };
    let Some((gen_name, current_offset)) = parse_current_line(&raw) else {
        return Err(AxonError::memory_persistence("CURRENT 文件格式非法"));
    };
    let mut snap = open_snapshot(library_root, &gen_name)?;
    snap.effective_wal_offset = current_offset;
    Ok(Some(snap))
}
