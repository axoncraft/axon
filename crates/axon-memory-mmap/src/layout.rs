//! 侧车二进制布局契约：64B 文件头、Pod 结构定义与受校验的安全切片转换。

use bytemuck::{Pod, Zeroable};

/// 侧车格式版本（不匹配直接判为需重建索引）。
pub const SIDECAR_FORMAT_VERSION: u32 = 3;
/// 固定文件头字节数。
pub const SIDECAR_HEADER_BYTES: usize = 64;

/// `meta.bin` 魔数。
pub const MAGIC_META: [u8; 4] = *b"AMET";
/// `vectors_sq8.bin` 魔数。
pub const MAGIC_SQ8: [u8; 4] = *b"ASQ8";
/// `vectors_f16.bin` 魔数。
pub const MAGIC_F16: [u8; 4] = *b"AF16";
/// `csr_offsets.bin` 魔数。
pub const MAGIC_CSR_OFFSETS: [u8; 4] = *b"ACSO";
/// `csr_edges.bin` 魔数。
pub const MAGIC_CSR_EDGES: [u8; 4] = *b"ACSE";
/// `inverted.bin` 魔数。
pub const MAGIC_INVERTED: [u8; 4] = *b"AINV";
/// `bitmaps.bin` 魔数。
pub const MAGIC_BITMAPS: [u8; 4] = *b"ABMP";
/// `l1_texts.bin` 魔数。
pub const MAGIC_L1_TEXTS: [u8; 4] = *b"AL1T";
/// `paths.bin` 魔数。
pub const MAGIC_PATHS: [u8; 4] = *b"APTH";
/// `stats.bin` 魔数。
pub const MAGIC_STATS: [u8; 4] = *b"ASTS";
/// `f16_norms.bin` 魔数（预计算的 f16 向量 L2 范数）。
pub const MAGIC_F16_NORMS: [u8; 4] = *b"AF1N";
/// `csr_in_offsets.bin` 魔数（反向入边 CSR 偏移）。
pub const MAGIC_CSR_IN_OFFSETS: [u8; 4] = *b"ACSI";
/// `csr_in_edges.bin` 魔数（反向入边 CSR 边数组）。
pub const MAGIC_CSR_IN_EDGES: [u8; 4] = *b"ACIE";

/// `CardHotMeta.flags` 位定义。
pub const FLAG_ARCHIVED: u8 = 1 << 0;
/// 已被其它卡片替代标记位。
pub const FLAG_SUPERSEDED: u8 = 1 << 1;
/// Palace 强锚点标记位（Token 背包保底）。
pub const FLAG_PALACE_ANCHOR: u8 = 1 << 2;
/// 携带媒体附件标记位。
pub const FLAG_HAS_MEDIA: u8 = 1 << 3;
/// 已生成语义向量标记位。
pub const FLAG_HAS_VECTOR: u8 = 1 << 4;
/// 争议/待复核标记位（非锚点且有效置信度低于阈值）。
pub const FLAG_DISPUTED: u8 = 1 << 5;

/// 模态枚举编码：文本。
pub const MODALITY_TEXT: u8 = 0;
/// 模态枚举编码：图片。
pub const MODALITY_IMAGE: u8 = 1;
/// 模态枚举编码：音频。
pub const MODALITY_AUDIO: u8 = 2;
/// 模态枚举编码：视频。
pub const MODALITY_VIDEO: u8 = 3;
/// 模态枚举编码：文档。
pub const MODALITY_DOC: u8 = 4;

/// 所有侧车文件共享的 64 字节小端文件头。
#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq, Pod, Zeroable)]
pub struct SidecarHeader {
    /// 4 字节文件类型魔数。
    pub magic: [u8; 4],
    /// 格式版本号，首版为 1。
    pub format_version: u32,
    /// 元素个数（具体含义随文件类型而定）。
    pub record_count: u64,
    /// 单元素字节数（变长池文件为 0）。
    pub item_stride: u32,
    /// 文件头字节数，固定为 64。
    pub header_bytes: u32,
    /// 显式零填充，避免隐式 padding。
    pub reserved: [u8; 40],
}

const _: () = assert!(core::mem::size_of::<SidecarHeader>() == 64);
const _: () = assert!(core::mem::align_of::<SidecarHeader>() == 8);

impl SidecarHeader {
    /// 构造新文件头。
    #[must_use]
    pub fn new(magic: [u8; 4], record_count: u64, item_stride: u32) -> Self {
        Self {
            magic,
            format_version: SIDECAR_FORMAT_VERSION,
            record_count,
            item_stride,
            header_bytes: SIDECAR_HEADER_BYTES as u32,
            reserved: [0; 40],
        }
    }

    /// 编码为 64 字节小端数组。
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; 64] {
        let mut out = [0_u8; 64];
        out[0..4].copy_from_slice(&self.magic);
        out[4..8].copy_from_slice(&self.format_version.to_le_bytes());
        out[8..16].copy_from_slice(&self.record_count.to_le_bytes());
        out[16..20].copy_from_slice(&self.item_stride.to_le_bytes());
        out[20..24].copy_from_slice(&self.header_bytes.to_le_bytes());
        out
    }

    /// 从字节切片解析并校验魔数、版本与头长度。
    ///
    /// # Errors
    /// 切片过短、魔数不符、版本不符或 `header_bytes != 64` 时返回描述错误的字符串。
    pub fn parse(bytes: &[u8], expected_magic: [u8; 4]) -> Result<Self, String> {
        if bytes.len() < SIDECAR_HEADER_BYTES {
            return Err("侧车文件小于 64 字节文件头".to_owned());
        }
        let header = Self {
            magic: bytes[0..4].try_into().unwrap_or([0; 4]),
            format_version: u32::from_le_bytes(bytes[4..8].try_into().unwrap_or([0; 4])),
            record_count: u64::from_le_bytes(bytes[8..16].try_into().unwrap_or([0; 8])),
            item_stride: u32::from_le_bytes(bytes[16..20].try_into().unwrap_or([0; 4])),
            header_bytes: u32::from_le_bytes(bytes[20..24].try_into().unwrap_or([0; 4])),
            reserved: [0; 40],
        };
        if header.magic != expected_magic {
            return Err(format!(
                "侧车魔数不匹配：期望 {:?}，实际 {:?}",
                expected_magic, header.magic
            ));
        }
        if header.format_version != SIDECAR_FORMAT_VERSION {
            return Err(format!(
                "侧车格式版本不支持：{}（期望 {SIDECAR_FORMAT_VERSION}）",
                header.format_version
            ));
        }
        if header.header_bytes != SIDECAR_HEADER_BYTES as u32 {
            return Err("侧车 header_bytes 不为 64".to_owned());
        }
        Ok(header)
    }
}

/// 热路径紧凑元数据（16B，4 条恰好占满一条 64B cache line）。
#[repr(C, align(16))]
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct CardHotMeta {
    /// 预计算的 L1 摘要 token 估算值。
    pub l1_tokens: u16,
    /// 半衰期基数（天），0 视为 1。
    pub strength_days: u16,
    /// 置信度 0..255 量化值。
    pub confidence_q8: u8,
    /// `FLAG_*` 位标记。
    pub flags: u8,
    /// 0=profile, 1=preference, 2=experience, 3=knowledge, 4=procedure。
    pub kind: u8,
    /// 构建时访问次数粗分桶（0..255）。
    pub access_hint: u8,
    /// 模态编码（`MODALITY_*`）。
    pub modality: u8,
    /// 显式零填充。
    pub _pad: [u8; 7],
}

const _: () = assert!(core::mem::size_of::<CardHotMeta>() == 16);
const _: () = assert!(core::mem::align_of::<CardHotMeta>() == 16);

/// CSR 图谱紧凑边（8B）。
#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq, Pod, Zeroable)]
pub struct CompactEdge {
    /// 目标节点在当前代际中的 row index。
    pub target: u32,
    /// 0=DependsOn, 1=Supersedes, 2=DerivedFrom, 3=CausedBy, 4=Related。
    pub edge_type: u8,
    /// 权重乘 255 取整。
    pub weight_q8: u8,
    /// 显式零填充。
    pub _pad: u16,
}

const _: () = assert!(core::mem::size_of::<CompactEdge>() == 8);

/// 倒排索引词条目录项（24B），在 `inverted.bin` 中按 `term_hash` 升序排列。
#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq, Pod, Zeroable)]
pub struct InvertedEntry {
    /// 词元的 xxh3_64 哈希。
    pub term_hash: u64,
    /// 相对 payload 区起点的字节偏移。
    pub payload_offset: u64,
    /// payload 字节长度（含 term UTF-8 与序列化位图/明细）。
    pub payload_len: u32,
    /// 词元 UTF-8 字节长度（用于哈希冲突消歧）。
    pub term_len: u16,
    /// 显式零填充。
    pub _pad: u16,
}

const _: () = assert!(core::mem::size_of::<InvertedEntry>() == 24);

/// 位图集合标签目录项（24B），在 `bitmaps.bin` 中按 `tag_hash` 升序排列。
#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq, Pod, Zeroable)]
pub struct TagBitmapEntry {
    /// 标签字符串 xxh3_64。
    pub tag_hash: u64,
    /// 相对标签 payload 区起点的字节偏移。
    pub payload_offset: u64,
    /// payload 字节长度。
    pub payload_len: u32,
    /// 标签 UTF-8 字节长度。
    pub tag_len: u16,
    /// 显式零填充。
    pub _pad: u16,
}

const _: () = assert!(core::mem::size_of::<TagBitmapEntry>() == 24);

/// URI 路径索引目录项（24B），在 `paths.bin` 中按 `uri_hash` 升序排列。
#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq, Pod, Zeroable)]
pub struct UriEntry {
    /// URI 的 xxh3_64 哈希。
    pub uri_hash: u64,
    /// URI 字符串在字符串池中的字节偏移。
    pub uri_offset: u32,
    /// URI UTF-8 字节长度。
    pub uri_len: u32,
    /// 该 URI 对应的行号（row index）。
    pub card_row: u32,
    /// 显式零填充。
    pub _pad: u32,
}

const _: () = assert!(core::mem::size_of::<UriEntry>() == 24);

/// 高频使用统计行（40B，`stats.bin`）。
#[repr(C)]
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct CardStats {
    /// 最近活跃时间毫秒（仅 cited / 正反馈刷新，曝光不刷新）。
    pub last_active_ms: u64,
    /// 摘要与正文内容 xxh3 哈希（内容未变才继承旧统计）。
    pub content_xxh3: u64,
    /// 累计曝光/召回次数。
    pub access_count: u32,
    /// 累计被引用次数。
    pub cited_count: u32,
    /// 累计正向采纳次数。
    pub useful_count: u32,
    /// 累计负向踩坑次数。
    pub fail_count: u32,
    /// 自治反馈置信度偏移（basis points）。
    pub confidence_offset_bp: i16,
    /// 自治反馈重要度偏移（basis points）。
    pub importance_offset_bp: i16,
    /// 连续曝光但未被引用计数。
    pub unreferenced_streak: u16,
    /// 显式零填充。
    pub _pad: u16,
}

const _: () = assert!(core::mem::size_of::<CardStats>() == 40);

/// `paths.bin` 行路径元数据（40B，偏移全部相对字符串池起点）。
#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq, Pod, Zeroable)]
pub struct RowPathMeta {
    /// 卡片 ID。
    pub card_id: u64,
    /// URI 字符串池偏移。
    pub uri_off: u32,
    /// URI 字节长度。
    pub uri_len: u32,
    /// 相对文件路径字符串池偏移。
    pub rel_off: u32,
    /// 相对文件路径字节长度。
    pub rel_len: u32,
    /// namespace 字符串池偏移。
    pub ns_off: u32,
    /// namespace 字节长度。
    pub ns_len: u32,
    /// `user_ref` 折叠哈希（用于 Personal owner 过滤，0 表示未指定）。
    pub user_hash: u32,
    /// 显式零填充。
    pub _pad: u32,
}

const _: () = assert!(core::mem::size_of::<RowPathMeta>() == 40);

/// 从侧车字节切片的指定偏移安全读取 `Pod` 切片（先校验字节长度与对齐）。
///
/// # Errors
/// 偏移越界、字节长度不整除 `size_of::<T>()` 或起始地址未按 `align_of::<T>()` 对齐时返回 `Err`。
pub fn cast_slice_at<T: Pod>(bytes: &[u8], offset: usize, count: usize) -> Result<&[T], String> {
    let elem_size = core::mem::size_of::<T>();
    if elem_size == 0 {
        return Err("Pod 类型尺寸不能为 0".to_owned());
    }
    let byte_len = count
        .checked_mul(elem_size)
        .ok_or_else(|| "侧车切片长度乘法溢出".to_owned())?;
    let end = offset
        .checked_add(byte_len)
        .ok_or_else(|| "侧车切片偏移加法溢出".to_owned())?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| format!("侧车切片越界：需要 {offset}..{end}，总长 {}", bytes.len()))?;
    bytemuck::try_cast_slice(slice).map_err(|err| format!("侧车切片对齐或长度校验失败：{err}"))
}

/// 把 `Pod` 切片编码为小端字节写入 `Vec<u8>`（目标平台编译期限定为小端）。
///
/// # Errors
/// 大端目标架构拒绝写入小端侧车格式。
#[cfg(target_endian = "little")]
pub fn push_pod_slice<T: Pod>(out: &mut Vec<u8>, items: &[T]) {
    out.extend_from_slice(bytemuck::cast_slice(items));
}

#[cfg(not(target_endian = "little"))]
pub fn push_pod_slice<T: Pod>(out: &mut Vec<u8>, _items: &[T]) {
    let _ = out;
    panic!("axon memory sidecar format only supports little-endian targets");
}

/// 追加 64 字节侧车文件头。
pub fn push_header(out: &mut Vec<u8>, magic: [u8; 4], record_count: u64, item_stride: u32) {
    out.extend_from_slice(&SidecarHeader::new(magic, record_count, item_stride).to_le_bytes());
}

/// 把可变长列表编码为 `[len: u32 LE, bytes...]` 前缀块并返回起始偏移。
pub fn push_prefixed_bytes(out: &mut Vec<u8>, payload: &[u8]) -> u64 {
    let offset = out.len() as u64;
    let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    offset
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip_and_alignment_checks_pass() {
        let header = SidecarHeader::new(MAGIC_META, 12, 16);
        let raw = header.to_le_bytes();
        assert_eq!(SidecarHeader::parse(&raw, MAGIC_META).unwrap(), header);
        assert!(SidecarHeader::parse(&raw, MAGIC_SQ8).is_err());
        let mut bad_ver = raw;
        bad_ver[4] = 99;
        assert!(SidecarHeader::parse(&bad_ver, MAGIC_META).is_err());
    }

    #[test]
    fn cast_slice_at_rejects_out_of_bounds_and_odd_length() {
        let mut buf = vec![0_u8; 64];
        buf.resize(64 + 32, 0);
        for i in 0..2_usize {
            let v = (i as u64 + 7).to_le_bytes();
            buf[64 + i * 16..64 + i * 16 + 8].copy_from_slice(&v);
        }
        let u64s: &[u64] = cast_slice_at(&buf, 64, 4).unwrap();
        assert_eq!(u64s, &[7, 0, 8, 0]);
        assert!(cast_slice_at::<u64>(&buf, 64, 5).is_err());
        assert!(cast_slice_at::<u16>(&buf, 65, 2).is_err());
    }
}
