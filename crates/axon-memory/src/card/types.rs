//! Markdown 记忆卡片的领域数据结构与 frontmatter 契约。

use std::path::PathBuf;

use axon_domain::{MemoryId, MemoryKind, MemorySourceOrigin, MemoryState};
use serde::Deserialize;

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
    /// 声明依赖的卡片 URI（用于 CSR 1~2 跳图谱扩散）。
    #[serde(default)]
    pub depends_on: Vec<String>,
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
    /// 记忆类型。
    pub kind: MemoryKind,
    /// 标签列表。
    pub tags: Vec<String>,
    /// 是否归档。
    pub archived: bool,
    /// 是否 Palace 强锚点卡。
    pub palace_anchor: bool,
    /// 声明依赖的 URI（图谱正向扩散边）。
    pub depends_on: Vec<String>,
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

    /// 转成与既有 runtime/UI 兼容的 `MemoryCardRecord`。
    pub fn to_record(
        &self,
        now_ms: u64,
        superseded_by: Option<&MemoryCard>,
        stats: CardLiveStats,
    ) -> MemoryCardRecord {
        let effective_last_active = self.updated_at_ms.max(stats.last_active_ms);
        let half_life_days = half_life_days_for_kind(self.kind);
        let aging = crate::aging::CardAgingView {
            kind: self.kind,
            updated_at_ms: self.updated_at_ms,
            last_active_at_ms: effective_last_active,
            confidence_bp: self.confidence_bp,
            importance_bp: self.importance_bp,
            archived: self.archived,
        };
        let decayed_bp = crate::aging::decayed_score_basis_points_view(&aging, now_ms);
        let is_superseded = superseded_by.is_some();
        let archived_at_ms = if self.archived || is_superseded {
            Some(self.updated_at_ms)
        } else {
            None
        };
        let origin_code = memory_origin_code(self.source_origin);
        let source_trace = axon_domain::MemorySourceTrace {
            origin: self.source_origin,
            session_id: self
                .source_session
                .as_deref()
                .and_then(|value| value.parse::<u64>().ok())
                .map(axon_domain::SessionId),
            cell_id: None,
            summary: self.summary.clone(),
            evidence_ref: if self.evidence.trim().is_empty() {
                None
            } else {
                Some(self.evidence.chars().take(240).collect())
            },
        };
        MemoryCardRecord {
            record: axon_domain::MemoryRecord {
                id: MemoryId(self.card_id),
                candidate_id: axon_domain::MemoryCandidateId(self.card_id),
                state: MemoryState::Strong,
                content_ref: Some(self.uri.clone()),
                source_trace: Some(source_trace),
                tombstone: None,
            },
            memory_kind: self.kind,
            namespace_ref: Some(self.namespace_ref.clone()),
            repo_ref: None,
            user_ref: self.user_ref.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            last_active_at_ms: effective_last_active,
            ttl_expires_at_ms: None,
            confidence_basis_points: self.confidence_bp,
            importance_basis_points: self.importance_bp,
            success_count: stats.success_count,
            fail_count: stats.fail_count,
            archived_at_ms,
            prompt_text_persisted: false,
            raw_payload_persisted: false,
            remote_write_allowed: false,
            uri: self.uri.clone(),
            title: non_empty_or_none(&self.title),
            trigger_cue: non_empty_or_none(&self.trigger_cue),
            tags: self.tags.clone(),
            evidence: self.evidence.clone(),
            body: self.body.clone(),
            workspace_root: self
                .workspace_root
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            superseded_by_id: superseded_by.map(|card| card.card_id),
            superseded_by_uri: superseded_by.map(|card| card.uri.clone()),
            palace_anchor: self.palace_anchor,
            superseded: is_superseded,
            half_life_days,
            decayed_score_basis_points: decayed_bp,
            relative_path: self.relative_path.clone(),
            scope: self.scope_code(),
            origin_code,
        }
    }
}

fn non_empty_or_none(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// 将 `MemorySourceOrigin` 转成稳定字符串代码。
#[must_use]
pub const fn memory_origin_code(origin: MemorySourceOrigin) -> &'static str {
    match origin {
        MemorySourceOrigin::LocalTimeline => "local_timeline",
        MemorySourceOrigin::AgentUserContext => "agent_user_context",
        MemorySourceOrigin::AgentExperience => "agent_experience",
        MemorySourceOrigin::AgentKnowledge => "agent_knowledge",
        MemorySourceOrigin::AgentProcedure => "agent_procedure",
        MemorySourceOrigin::ExplicitUserPreference => "explicit_user_preference",
        MemorySourceOrigin::DebuggingExperience => "debugging_experience",
        MemorySourceOrigin::RemoteUpload => "remote_upload",
        MemorySourceOrigin::CommandCompletionFeedback => "command_completion_feedback",
    }
}

/// 按记忆类型对应的 `MemorySourceOrigin`（与写入契约一致）。
#[must_use]
pub const fn origin_for_kind(kind: MemoryKind) -> MemorySourceOrigin {
    match kind {
        MemoryKind::Profile | MemoryKind::Preference => MemorySourceOrigin::AgentUserContext,
        MemoryKind::Experience => MemorySourceOrigin::AgentExperience,
        MemoryKind::Knowledge => MemorySourceOrigin::AgentKnowledge,
        MemoryKind::Procedure => MemorySourceOrigin::AgentProcedure,
    }
}

pub(crate) fn origin_from_code(code: &str, kind: MemoryKind) -> MemorySourceOrigin {
    match code {
        "agent_user_context" => MemorySourceOrigin::AgentUserContext,
        "agent_experience" => MemorySourceOrigin::AgentExperience,
        "agent_knowledge" => MemorySourceOrigin::AgentKnowledge,
        "agent_procedure" => MemorySourceOrigin::AgentProcedure,
        "explicit_user_preference" => MemorySourceOrigin::ExplicitUserPreference,
        "debugging_experience" => MemorySourceOrigin::DebuggingExperience,
        "command_completion_feedback" => MemorySourceOrigin::CommandCompletionFeedback,
        "remote_upload" => MemorySourceOrigin::RemoteUpload,
        _ => origin_for_kind(kind),
    }
}

/// 按记忆类型返回衰减半衰期天数。
#[must_use]
pub fn half_life_days_for_kind(kind: MemoryKind) -> u64 {
    match kind {
        MemoryKind::Profile | MemoryKind::Preference => 365,
        MemoryKind::Knowledge | MemoryKind::Procedure => 180,
        MemoryKind::Experience => 60,
    }
}

/// 判断记忆类型是否属于 Personal 作用域。
#[must_use]
pub const fn is_personal_kind(kind: MemoryKind) -> bool {
    matches!(kind, MemoryKind::Profile | MemoryKind::Preference)
}

/// 高频访问统计（存于 `stats-wal.jsonl` / `stats.bin`，不频繁改写 `.md`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CardLiveStats {
    /// 最近一次活跃时间。
    pub last_active_ms: u64,
    /// 累计召回/注入次数。
    pub recall_count: u32,
    /// 正向采纳成功样本数。
    pub success_count: u32,
    /// 采纳后失败样本数。
    pub fail_count: u32,
    /// 被引用次数。
    pub cited_count: u32,
}

/// 兼容 runtime/CLI/HTTP 消费的卡片视图记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryCardRecord {
    /// 内嵌治理记录（`content_ref` 等于卡片 `uri`）。
    pub record: axon_domain::MemoryRecord,
    /// 记忆类型。
    pub memory_kind: MemoryKind,
    /// namespace 引用。
    pub namespace_ref: Option<String>,
    /// 仓库引用。
    pub repo_ref: Option<String>,
    /// owner 引用。
    pub user_ref: Option<String>,
    /// 创建时间。
    pub created_at_ms: u64,
    /// 更新时间。
    pub updated_at_ms: u64,
    /// 最近活跃时间。
    pub last_active_at_ms: u64,
    /// TTL。
    pub ttl_expires_at_ms: Option<u64>,
    /// 置信度。
    pub confidence_basis_points: u16,
    /// 重要度。
    pub importance_basis_points: u16,
    /// 采纳次数。
    pub success_count: u32,
    /// 失败次数。
    pub fail_count: u32,
    /// 归档时间（已替代卡也会置为非空表示不再活跃）。
    pub archived_at_ms: Option<u64>,
    /// 是否持久化 prompt 原文。
    pub prompt_text_persisted: bool,
    /// 是否持久化原始 payload。
    pub raw_payload_persisted: bool,
    /// 是否允许远控写入。
    pub remote_write_allowed: bool,
    /// 规范 URI。
    pub uri: String,
    /// 标题。
    pub title: Option<String>,
    /// 触发线索。
    pub trigger_cue: Option<String>,
    /// 标签。
    pub tags: Vec<String>,
    /// 证据原文。
    pub evidence: String,
    /// 补充正文。
    pub body: String,
    /// 工作区根目录。
    pub workspace_root: Option<String>,
    /// 替代本卡的新卡 ID。
    pub superseded_by_id: Option<u64>,
    /// 替代本卡的新卡 URI。
    pub superseded_by_uri: Option<String>,
    /// 是否已被替代。
    pub superseded: bool,
    /// 半衰期天数。
    pub half_life_days: u64,
    /// 当前衰减分数。
    pub decayed_score_basis_points: u16,
    /// 相对库路径。
    pub relative_path: String,
    /// 作用域代码。
    pub scope: &'static str,
    /// 来源类型字符串代码。
    pub origin_code: &'static str,
    /// 是否 Palace 强锚点卡。
    pub palace_anchor: bool,
}

impl Default for MemoryCardRecord {
    fn default() -> Self {
        Self::fixture(
            1,
            Some("mem://fixture/1"),
            MemorySourceOrigin::AgentKnowledge,
            "",
        )
    }
}

impl MemoryCardRecord {
    /// 构造测试夹具记录（供跨 crate 单元测试与 golden set 构造使用）。
    #[must_use]
    pub fn fixture(
        id: u64,
        content_ref: Option<&str>,
        origin: MemorySourceOrigin,
        summary: &str,
    ) -> Self {
        let kind = match origin {
            MemorySourceOrigin::AgentUserContext | MemorySourceOrigin::ExplicitUserPreference => {
                MemoryKind::Preference
            }
            MemorySourceOrigin::AgentExperience | MemorySourceOrigin::DebuggingExperience => {
                MemoryKind::Experience
            }
            MemorySourceOrigin::AgentProcedure => MemoryKind::Procedure,
            _ => MemoryKind::Knowledge,
        };
        let is_personal = is_personal_kind(kind);
        let uri = content_ref.unwrap_or("mem://fixture").to_owned();
        let summary_owned = summary.to_owned();
        Self {
            record: axon_domain::MemoryRecord {
                id: MemoryId(id),
                candidate_id: axon_domain::MemoryCandidateId(id),
                state: MemoryState::Strong,
                content_ref: Some(uri.clone()),
                source_trace: Some(axon_domain::MemorySourceTrace {
                    origin,
                    session_id: None,
                    cell_id: None,
                    summary: summary_owned,
                    evidence_ref: None,
                }),
                tombstone: None,
            },
            memory_kind: kind,
            namespace_ref: Some(if is_personal {
                "personal:test-owner".to_owned()
            } else {
                "workspace:0000000000000000".to_owned()
            }),
            repo_ref: None,
            user_ref: if is_personal {
                Some("test-owner".to_owned())
            } else {
                None
            },
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
            last_active_at_ms: 1_700_000_000_000,
            ttl_expires_at_ms: None,
            confidence_basis_points: 8_500,
            importance_basis_points: 8_000,
            success_count: 0,
            fail_count: 0,
            archived_at_ms: None,
            prompt_text_persisted: false,
            raw_payload_persisted: false,
            remote_write_allowed: false,
            uri,
            title: None,
            trigger_cue: None,
            tags: Vec::new(),
            evidence: String::new(),
            body: String::new(),
            workspace_root: None,
            superseded_by_id: None,
            superseded_by_uri: None,
            superseded: false,
            half_life_days: half_life_days_for_kind(kind),
            decayed_score_basis_points: 8_000,
            relative_path: format!("cards/{}/fixture-{id}.md", kind.as_str()),
            scope: if is_personal { "personal" } else { "workspace" },
            origin_code: memory_origin_code(origin),
            palace_anchor: false,
        }
    }
}

impl MemoryCardRecord {
    /// 在给定时间重算当前温和衰减分数（basis points）。
    #[must_use]
    pub fn decayed_score_basis_points_for(&self, now_ms: u64) -> u16 {
        let view = crate::aging::CardAgingView {
            kind: self.memory_kind,
            updated_at_ms: self.updated_at_ms,
            last_active_at_ms: self.last_active_at_ms,
            confidence_bp: self.confidence_basis_points,
            importance_bp: self.importance_basis_points,
            archived: self.archived_at_ms.is_some(),
        };
        crate::aging::decayed_score_basis_points_view(&view, now_ms)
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
    /// 声明依赖的卡片 URI（图谱扩散）。
    pub depends_on: Vec<String>,
}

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
}
