//! Markdown 记忆卡片的领域数据结构与 frontmatter 契约。

use std::path::PathBuf;

use axon_domain::{MemoryKind, MemorySourceOrigin};
use serde::Deserialize;

pub(crate) use super::record_view::origin_from_code;
pub use super::record_view::{
    CardLiveStats, MemoryCardRecord, half_life_days_for_kind, is_personal_kind, memory_origin_code,
    origin_for_kind,
};

/// frontmatter 字节上限（64 KiB）。
pub const CARD_FRONTMATTER_MAX_BYTES: usize = 64 * 1024;
/// 单张卡片 `.md` 文件字节上限（512 KiB）。
pub const CARD_FILE_MAX_BYTES: usize = 512 * 1024;
/// 卡片正文 L2 最大字节（写入接口截断保护）。
pub const CARD_BODY_MAX_CHARS: usize = 64_000;

/// 卡片 frontmatter 的 serde 反序列化结构。
#[derive(Debug, Clone, Deserialize)]
pub struct CardFrontmatter {
    /// 卡片稳定 u64 十进制字符串 ID。
    #[serde(deserialize_with = "deserialize_string_or_number")]
    pub card_id: String,
    /// 卡片规范 URI。
    pub uri: String,
    /// 短标题。
    #[serde(default)]
    pub title: String,
    /// 一句话结论摘要。
    pub summary: String,
    /// 触发场景线索。
    #[serde(default)]
    pub trigger_cue: String,
    /// 反模式/禁用做法（执行本卡结论时应避免的误区或错误做法）。
    #[serde(default)]
    pub anti_pattern: String,
    /// 记忆类型。
    pub kind: String,
    /// 分类标签。
    #[serde(default)]
    pub tags: Vec<String>,
    /// 是否归档。
    #[serde(default)]
    pub archived: bool,
    /// 是否作为 Palace 强锚点参与 Token 背包保底与低衰减。
    #[serde(default)]
    pub palace_anchor: bool,
    /// 记忆宫殿巡检路线锚点列表（如 `route:code-review#step2`）。
    #[serde(default)]
    pub palace_loci: Vec<String>,
    /// 卡片主模态：`text` / `image` / `audio` / `video` / `document`。
    #[serde(default = "default_modality")]
    pub modality: String,
    /// 声明依赖的卡片 URI（用于 CSR 1~2 跳图谱扩散，edge_type=0）。
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// 派生来源卡片 URI（用于 CSR 1~2 跳图谱扩散，edge_type=2）。
    #[serde(default)]
    pub derived_from: Vec<String>,
    /// 因果来源卡片 URI（用于 CSR 1~2 跳图谱扩散，edge_type=3）。
    #[serde(default)]
    pub caused_by: Vec<String>,
    /// 置信度 basis points。
    #[serde(default = "default_confidence_bp")]
    #[serde(deserialize_with = "deserialize_u16_flexible")]
    pub confidence_bp: u16,
    /// 重要度 basis points。
    #[serde(default = "default_importance_bp")]
    #[serde(deserialize_with = "deserialize_u16_flexible")]
    pub importance_bp: u16,
    /// 替代的旧卡 URI 列表。
    #[serde(default)]
    pub supersedes: Vec<String>,
    /// 替代本卡的新卡 URI（可空；权威推导以活跃卡的 supersedes 为准）。
    #[serde(default)]
    pub superseded_by: Option<String>,
    /// 本卡物理所属桶标识：`personal` 或 `workspace:<ns>`。
    pub namespace_ref: String,
    /// 工作区根路径（工作区卡记录 canonical 路径字符串，个人卡为空）。
    #[serde(default)]
    pub workspace_root: Option<String>,
    /// 来源所有者（个人记忆为 owner 字符串，工作区记忆为 None）。
    #[serde(default)]
    pub user_ref: Option<String>,
    /// 来源类型代码。
    #[serde(default = "default_origin_code")]
    pub source_origin: String,
    /// 来源会话标识（字符串 ULID 或数值串）。
    #[serde(default)]
    pub source_session: Option<String>,
    /// 创建时间毫秒。
    #[serde(deserialize_with = "deserialize_u64_flexible")]
    pub created_at_ms: u64,
    /// 最近更新时间毫秒。
    #[serde(deserialize_with = "deserialize_u64_flexible")]
    pub updated_at_ms: u64,
}

fn deserialize_string_or_number<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Repr {
        Str(String),
        Num(u64),
    }
    match Repr::deserialize(deserializer)? {
        Repr::Str(s) => Ok(s),
        Repr::Num(n) => Ok(n.to_string()),
    }
}

fn deserialize_u16_flexible<'de, D>(deserializer: D) -> Result<u16, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Repr {
        Num(u16),
        Str(String),
    }
    match Repr::deserialize(deserializer)? {
        Repr::Num(n) => Ok(n),
        Repr::Str(s) => s.trim().parse::<u16>().map_err(serde::de::Error::custom),
    }
}

fn deserialize_u64_flexible<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Repr {
        Num(u64),
        Str(String),
    }
    match Repr::deserialize(deserializer)? {
        Repr::Num(n) => Ok(n),
        Repr::Str(s) => s.trim().parse::<u64>().map_err(serde::de::Error::custom),
    }
}

fn default_confidence_bp() -> u16 {
    8_500
}

fn default_importance_bp() -> u16 {
    8_000
}

fn default_origin_code() -> String {
    "agent_knowledge".to_owned()
}

fn default_modality() -> String {
    "text".to_owned()
}

/// 卡片嵌入/向量计算状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardEmbeddingStatus {
    /// 向量已就绪。
    Ready,
    /// 已排队等待后台计算。
    Queued,
    /// embedding 未启用。
    Disabled,
    /// 向量生成失败（降级关键词检索）。
    Failed,
}

impl CardEmbeddingStatus {
    /// 序列化代码。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Queued => "queued",
            Self::Disabled => "disabled",
            Self::Failed => "failed",
        }
    }

    pub(crate) fn from_code(value: &str) -> Self {
        match value {
            "ready" => Self::Ready,
            "queued" => Self::Queued,
            "disabled" => Self::Disabled,
            _ => Self::Failed,
        }
    }
}

/// 从磁盘或内存解析出的完整卡片（frontmatter + L2 正文）。
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryCard {
    /// 稳定 u64 卡片 ID。
    pub card_id: u64,
    /// 规范 URI。
    pub uri: String,
    /// 短标题（可为空串）。
    pub title: String,
    /// 一句话结论。
    pub summary: String,
    /// 触发场景线索。
    pub trigger_cue: String,
    /// 反模式/禁用做法（执行本卡结论时应避免的误区或错误做法）。
    pub anti_pattern: String,
    /// 记忆类型。
    pub kind: MemoryKind,
    /// 标签列表。
    pub tags: Vec<String>,
    /// 是否归档。
    pub archived: bool,
    /// 是否 Palace 强锚点卡。
    pub palace_anchor: bool,
    /// 记忆宫殿巡检路线锚点列表（如 `route:code-review#step2`）。
    pub palace_loci: Vec<String>,
    /// 卡片主模态：`text` / `image` / `audio` / `video` / `document`。
    pub modality: String,
    /// 声明依赖的 URI（图谱正向扩散边，edge_type=0）。
    pub depends_on: Vec<String>,
    /// 派生来源 URI（edge_type=2）。
    pub derived_from: Vec<String>,
    /// 因果来源 URI（edge_type=3）。
    pub caused_by: Vec<String>,
    /// 置信度 basis points。
    pub confidence_bp: u16,
    /// 重要度 basis points。
    pub importance_bp: u16,
    /// 声明替代的旧卡 URI。
    pub supersedes: Vec<String>,
    /// 显式写入的 superseded_by（若有）。
    pub superseded_by: Option<String>,
    /// 命名空间引用（Personal 为 `personal:<owner>`，Workspace 为 `workspace:<hash>`）。
    pub namespace_ref: String,
    /// 工作区根路径。
    pub workspace_root: Option<PathBuf>,
    /// 个人记忆 owner。
    pub user_ref: Option<String>,
    /// 来源类型。
    pub source_origin: MemorySourceOrigin,
    /// 来源会话字符串。
    pub source_session: Option<String>,
    /// 创建时间毫秒。
    pub created_at_ms: u64,
    /// 更新时间毫秒。
    pub updated_at_ms: u64,
    /// 支撑证据原文（落盘在 `## 证据` 段）。
    pub evidence: String,
    /// 补充正文（除证据段外的用户/模型补充说明）。
    pub body: String,
    /// `.md` 文件所在库的 root（Personal 库或 Workspace 库根目录）。
    pub library_root: PathBuf,
    /// 相对库根的文件路径（正斜杠）。
    pub relative_path: String,
}

impl MemoryCard {
    /// 是否属于个人作用域。
    #[must_use]
    pub fn is_personal(&self) -> bool {
        is_personal_kind(self.kind)
    }

    /// 对外 scope 代码：`personal` 或 `workspace`。
    #[must_use]
    pub const fn scope_code(&self) -> &'static str {
        if is_personal_kind(self.kind) {
            "personal"
        } else {
            "workspace"
        }
    }

    /// 模型可读的内容引用（固定等于 `uri`，保证 citation 与 guidance 链原样工作）。
    #[must_use]
    pub fn content_ref(&self) -> String {
        self.uri.clone()
    }
}

/// 解析诊断项（卡片损坏、重复 ID 或 URI 时显式记录，不静默吞错）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardDiagnostic {
    /// 相对路径。
    pub relative_path: String,
    /// 诊断原因。
    pub message: String,
}

/// 卡片写入入参（跨 runtime / HTTP / CLI 共用）。
#[derive(Debug, Clone)]
pub struct CardWriteDraft {
    /// 记忆类型。
    pub kind: MemoryKind,
    /// 摘要（必填非空）。
    pub summary: String,
    /// 证据（必填非空）。
    pub evidence: String,
    /// 可选标题。
    pub title: Option<String>,
    /// 可选触发线索。
    pub trigger_cue: Option<String>,
    /// 可选反模式/禁用做法。
    pub anti_pattern: Option<String>,
    /// 标签。
    pub tags: Vec<String>,
    /// 补充正文。
    pub body: Option<String>,
    /// 要替代的旧卡 u64 ID。
    pub supersedes_ids: Vec<u64>,
    /// 置信度。
    pub confidence_bp: u16,
    /// 重要度。
    pub importance_bp: u16,
    /// 来源会话。
    pub source_session: Option<String>,
    /// 是否 Palace 强锚点卡。
    pub palace_anchor: bool,
    /// 记忆宫殿巡检路线锚点列表。
    pub palace_loci: Vec<String>,
    /// 卡片主模态（None 表示 `"text"` 或按正文媒体路径推断）。
    pub modality: Option<String>,
    /// 声明依赖的卡片 URI（图谱扩散，edge_type=0）。
    pub depends_on: Vec<String>,
    /// 派生来源卡片 URI（edge_type=2）。
    pub derived_from: Vec<String>,
    /// 因果来源卡片 URI（edge_type=3）。
    pub caused_by: Vec<String>,
}

/// 近似重复卡片提示（余弦相似度 > 0.96，零阻塞读取已有缓存向量）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimilarExistingCard {
    /// 近似卡片 ID。
    pub card_id: u64,
    /// 近似卡片 URI。
    pub uri: String,
    /// 近似卡片摘要。
    pub summary: String,
    /// 相似度 basis points（0..=10000）。
    pub similarity_bp: u16,
}

/// 写入命中的既有反模式约束。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntiPatternConflict {
    /// 持有该反模式的卡片 ID。
    pub card_id: u64,
    /// 持有该反模式的卡片 URI。
    pub uri: String,
    /// 既有反模式原文。
    pub anti_pattern: String,
    /// 候选摘要对反模式的 token 覆盖度（basis points）。
    pub similarity_bp: u16,
}

/// 写入近似重复闸门：Token 集合 Jaccard 达到该值直接拒写（basis points）。
pub const MEMORY_SIMILAR_BLOCK_BASIS_POINTS: u16 = 8_500;
/// 写入近似重复提示阈值：达到该值仅在回执里提示相似卡（basis points）。
pub const MEMORY_SIMILAR_HINT_BASIS_POINTS: u16 = 6_000;
/// 写入反模式拦截阈值：候选标题+摘要覆盖既有反模式 token 的比例（basis points）。
pub const MEMORY_ANTI_PATTERN_BLOCK_BASIS_POINTS: u16 = 6_000;
/// 写入反模式拦截所需的最少共享 token 数，避免短句偶发重合。
pub const MEMORY_ANTI_PATTERN_MIN_SHARED_TOKENS: usize = 4;

/// 卡片 L1 短摘要 token 估算（CJK 单字约 1 token，其余按约 4 字节 1 token 估算，至少为 1）。
#[must_use]
pub fn estimate_l1_tokens(text: &str) -> u32 {
    let mut cjk = 0_u32;
    let mut other_bytes = 0_u32;
    for ch in text.chars() {
        if crate::index::tokenize::is_cjk(ch) {
            cjk = cjk.saturating_add(1);
        } else {
            other_bytes = other_bytes.saturating_add(ch.len_utf8() as u32);
        }
    }
    cjk.saturating_add(other_bytes.div_ceil(4)).max(1)
}

/// 摘要 Token 上限（口径同 [`estimate_l1_tokens`]）：写入闸门与召回压缩共用同一个值。
pub const MEMORY_SUMMARY_MAX_TOKENS: u32 = 160;
/// 反模式描述字符上限。
pub const MEMORY_ANTI_PATTERN_MAX_CHARS: usize = 120;

/// 规范化反模式文本：去除首尾空白并截断到上限。
#[must_use]
pub fn normalize_anti_pattern(value: &str) -> String {
    value
        .trim()
        .chars()
        .take(MEMORY_ANTI_PATTERN_MAX_CHARS)
        .collect()
}

/// 卡片内容哈希（`kind | namespace | title | summary | trigger_cue | tags | evidence | body` 的 xxh3_64），
/// 用于 overlay 与代际 compaction 内容指纹匹配及 `stats` 内容变更继承判定。
#[must_use]
pub fn card_content_hash(card: &MemoryCard) -> u64 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    let sep = b"\x1f";
    h.update(card.kind.as_str().as_bytes());
    h.update(sep);
    h.update(card.namespace_ref.as_bytes());
    h.update(sep);
    h.update(card.title.trim().as_bytes());
    h.update(sep);
    h.update(card.summary.trim().as_bytes());
    h.update(sep);
    h.update(card.trigger_cue.trim().as_bytes());
    h.update(sep);
    h.update(card.anti_pattern.trim().as_bytes());
    h.update(sep);
    for (i, tag) in card.tags.iter().enumerate() {
        if i > 0 {
            h.update(b",");
        }
        h.update(tag.as_bytes());
    }
    h.update(sep);
    h.update(card.evidence.trim().as_bytes());
    h.update(sep);
    h.update(card.body.trim().as_bytes());
    h.digest()
}

/// 卡片写入结果。
#[derive(Debug, Clone)]
pub struct CardWriteOutcome {
    /// 写入或合并后的卡片。
    pub card: MemoryCard,
    /// 本次替代成功的旧卡 ID。
    pub superseded_ids: Vec<u64>,
    /// 是否命中完全相同内容合并（更新原卡证据而非新建）。
    pub merged_existing: bool,
    /// 向量状态。
    pub embedding_status: CardEmbeddingStatus,
    /// 向量降级原因（若有）。
    pub embedding_reason: Option<String>,
    /// 近似重复卡片提示（若有，余弦 > 0.96）。
    pub similar_existing: Option<SimilarExistingCard>,
}
