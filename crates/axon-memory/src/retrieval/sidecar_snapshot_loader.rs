use std::fs::{self, File};
use std::io::Cursor;
use std::path::Path;

use axon_domain::{AxonError, AxonResult};
use axon_memory_mmap::MappedBytes;
use axon_memory_mmap::layout::{
    CardHotMeta, CardStats, CompactEdge, InvertedEntry, MAGIC_BITMAPS, MAGIC_CSR_EDGES,
    MAGIC_CSR_IN_EDGES, MAGIC_CSR_IN_OFFSETS, MAGIC_CSR_OFFSETS, MAGIC_F16, MAGIC_F16_NORMS,
    MAGIC_INVERTED, MAGIC_L1_TEXTS, MAGIC_META, MAGIC_PATHS, MAGIC_SQ8, MAGIC_STATS, RowPathMeta,
    SIDECAR_FORMAT_VERSION, SidecarHeader, TagBitmapEntry, UriEntry, cast_slice_at,
};
use roaring::RoaringBitmap;

use super::sidecar_build::{SidecarManifest, align_up};
use super::sidecar_snapshot::IndexSnapshot;
use crate::storage::stats_wal::parse_current_line;
use std::sync::OnceLock;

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

fn map_verified(
    gen_dir: &Path,
    name: &str,
    manifest: &SidecarManifest,
    verify_xxh3: bool,
) -> AxonResult<MappedBytes> {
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
    if verify_xxh3 && xxhash_rust::xxh3::xxh3_64(mapped.as_slice()) != expected.xxh3 {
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

pub(crate) fn open_snapshot(library_root: &Path, gen_name: &str) -> AxonResult<IndexSnapshot> {
    open_snapshot_with_verify(library_root, gen_name, false)
}

pub(crate) fn open_snapshot_verified(
    library_root: &Path,
    gen_name: &str,
) -> AxonResult<IndexSnapshot> {
    open_snapshot_with_verify(library_root, gen_name, true)
}

fn open_snapshot_with_verify(
    library_root: &Path,
    gen_name: &str,
    verify_xxh3: bool,
) -> AxonResult<IndexSnapshot> {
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

    let m_meta = map_verified(&gen_dir, "meta.bin", &manifest, verify_xxh3)?;
    let m_sq8 = map_verified(&gen_dir, "vectors_sq8.bin", &manifest, verify_xxh3)?;
    let m_f16 = map_verified(&gen_dir, "vectors_f16.bin", &manifest, verify_xxh3)?;
    let m_f16_norms = map_verified(&gen_dir, "f16_norms.bin", &manifest, verify_xxh3)?;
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
    let m_csr_off = map_verified(&gen_dir, "csr_offsets.bin", &manifest, verify_xxh3)?;
    let m_csr_edges = map_verified(&gen_dir, "csr_edges.bin", &manifest, verify_xxh3)?;
    let m_csr_in_off = map_verified(&gen_dir, "csr_in_offsets.bin", &manifest, verify_xxh3)?;
    let m_csr_in_edges = map_verified(&gen_dir, "csr_in_edges.bin", &manifest, verify_xxh3)?;
    let m_inv = map_verified(&gen_dir, "inverted.bin", &manifest, verify_xxh3)?;
    let m_bmp = map_verified(&gen_dir, "bitmaps.bin", &manifest, verify_xxh3)?;
    let m_l1 = map_verified(&gen_dir, "l1_texts.bin", &manifest, verify_xxh3)?;
    let m_paths = map_verified(&gen_dir, "paths.bin", &manifest, verify_xxh3)?;
    let m_stats = map_verified(&gen_dir, "stats.bin", &manifest, verify_xxh3)?;

    let checks = [
        (&m_meta, MAGIC_META, "meta.bin"),
        (&m_sq8, MAGIC_SQ8, "vectors_sq8.bin"),
        (&m_f16, MAGIC_F16, "vectors_f16.bin"),
        (&m_f16_norms, MAGIC_F16_NORMS, "f16_norms.bin"),
        (&m_csr_off, MAGIC_CSR_OFFSETS, "csr_offsets.bin"),
        (&m_csr_edges, MAGIC_CSR_EDGES, "csr_edges.bin"),
        (&m_csr_in_off, MAGIC_CSR_IN_OFFSETS, "csr_in_offsets.bin"),
        (&m_csr_in_edges, MAGIC_CSR_IN_EDGES, "csr_in_edges.bin"),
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
    let disputed_bits = read_fixed_bitmap(m_bmp.as_slice(), 8)?;
    let personal_bits = read_fixed_bitmap(m_bmp.as_slice(), 9)?;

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

    let meta_u64_base = align_up(64 + 16 * record_count, 64);
    cast_slice_at::<CardHotMeta>(m_meta.as_slice(), 64, record_count)
        .map_err(AxonError::memory_persistence)?;
    cast_slice_at::<u32>(
        m_meta.as_slice(),
        meta_u64_base + 16 * record_count,
        record_count,
    )
    .map_err(AxonError::memory_persistence)?;
    let l1_offsets_ref = cast_slice_at::<u32>(m_l1.as_slice(), 64, record_count + 1)
        .map_err(AxonError::memory_persistence)?;
    let l1_pool_start = 64 + 4 * (record_count + 1);
    let l1_total = l1_offsets_ref.last().copied().unwrap_or(0) as usize;
    if m_l1.len() < l1_pool_start.saturating_add(l1_total) {
        return Err(AxonError::memory_persistence("l1_texts pool 越界"));
    }
    let csr_offsets_ref = cast_slice_at::<u32>(m_csr_off.as_slice(), 64, record_count + 1)
        .map_err(AxonError::memory_persistence)?;
    let edge_total = csr_offsets_ref.last().copied().unwrap_or(0) as usize;
    cast_slice_at::<CompactEdge>(m_csr_edges.as_slice(), 64, edge_total)
        .map_err(AxonError::memory_persistence)?;
    let csr_in_offsets_ref = cast_slice_at::<u32>(m_csr_in_off.as_slice(), 64, record_count + 1)
        .map_err(AxonError::memory_persistence)?;
    let in_edge_total = csr_in_offsets_ref.last().copied().unwrap_or(0) as usize;
    cast_slice_at::<CompactEdge>(m_csr_in_edges.as_slice(), 64, in_edge_total)
        .map_err(AxonError::memory_persistence)?;
    cast_slice_at::<f32>(m_f16_norms.as_slice(), 64, record_count)
        .map_err(AxonError::memory_persistence)?;
    cast_slice_at::<RowPathMeta>(m_paths.as_slice(), 64, record_count)
        .map_err(AxonError::memory_persistence)?;
    let paths_pool_offset = manifest.paths_pool_offset as usize;
    let paths_pool_len = manifest.paths_pool_len as usize;
    if m_paths.len() < paths_pool_offset.saturating_add(paths_pool_len) {
        return Err(AxonError::memory_persistence("paths_pool 越界"));
    }
    let paths_uri_entries_offset = manifest.paths_uri_entries_offset as usize;
    let inv_payload_offset = manifest.inv_payload_offset as usize;
    let inv_dir_count = inv_payload_offset.saturating_sub(64) / 24;
    cast_slice_at::<InvertedEntry>(m_inv.as_slice(), 64, inv_dir_count)
        .map_err(AxonError::memory_persistence)?;
    let bmp_tag_entries_offset = manifest.bitmap_tag_entries_offset as usize;
    let bmp_tag_count = manifest.bitmap_tag_count as usize;
    let bmp_tag_payload_offset = manifest.bitmap_tag_payload_offset as usize;
    let base_doc_len_sum = manifest.base_doc_len_sum;
    let recallable_len_sum = manifest.recallable_len_sum;
    let effective_wal_offset = manifest.wal_offset;
    Ok(IndexSnapshot {
        gen_name: gen_name.to_owned(),
        gen_dir,
        manifest,
        effective_wal_offset,
        record_count,
        dim,
        stride,
        m_sq8,
        m_f16,
        m_f16_norms,
        m_meta,
        meta_u64_base,
        m_l1,
        m_csr_off,
        m_csr_edges,
        edge_total,
        m_csr_in_off,
        m_csr_in_edges,
        in_edge_total,
        m_paths,
        paths_pool_offset,
        paths_pool_len,
        m_stats,
        m_inv,
        inv_dir_count,
        inv_payload_offset,
        m_bmp,
        bmp_tag_entries_offset,
        bmp_tag_count,
        bmp_tag_payload_offset,
        paths_uri_entries_offset,
        base_doc_len_sum,
        recallable_len_sum,
        recallable_bits,
        kind_bits,
        anchor_bits,
        all_bits,
        disputed_bits,
        personal_bits,
        word_cache: OnceLock::new(),
    })
}

pub(crate) fn open_snapshot_from_current(library_root: &Path) -> AxonResult<Option<IndexSnapshot>> {
    open_snapshot_from_current_with_verify(library_root, false)
}

pub(crate) fn open_snapshot_from_current_verified(
    library_root: &Path,
) -> AxonResult<Option<IndexSnapshot>> {
    open_snapshot_from_current_with_verify(library_root, true)
}

fn open_snapshot_from_current_with_verify(
    library_root: &Path,
    verify_xxh3: bool,
) -> AxonResult<Option<IndexSnapshot>> {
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
    let mut snap = open_snapshot_with_verify(library_root, &gen_name, verify_xxh3)?;
    snap.effective_wal_offset = current_offset;
    Ok(Some(snap))
}
