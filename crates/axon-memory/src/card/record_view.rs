//! `MemoryCardRecord` 视图记录、来源映射与衰减辅助函数。

use axon_domain::{MemoryId, MemoryKind, MemorySourceOrigin, MemoryState};

use super::types::MemoryCard;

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

/// 高频访问统计（存于 `telemetry/stats-wal.jsonl` 与 `stats.bin`，不频繁改写 `.md`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CardLiveStats {
    /// 最近一次有效活跃时间（仅引用/正反馈刷新，曝光不刷新）。
    pub last_active_ms: u64,
    /// 累计召回/曝光次数。
    pub recall_count: u32,
    /// 正向采纳成功样本数。
    pub success_count: u32,
    /// 采纳后失败样本数。
    pub fail_count: u32,
    /// 被引用次数。
    pub cited_count: u32,
    /// 自治反馈置信度偏移（basis points）。
    pub confidence_offset_bp: i16,
    /// 自治反馈重要度偏移（basis points）。
    pub importance_offset_bp: i16,
    /// 连续曝光未被引用次数。
    pub unreferenced_streak: u16,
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
    /// 反模式/禁用做法。
    pub anti_pattern: Option<String>,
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
    /// 记忆宫殿巡检路线锚点列表。
    pub palace_loci: Vec<String>,
    /// 卡片主模态（`text` / `image` / `audio` / `video` / `document`）。
    pub modality: String,
    /// 是否处于争议/待复核态（非锚点且有效置信度低于 0.4）。
    pub disputed: bool,
    /// 直接依赖的上游卡片是否存在争议态（检索期动态传播，不改落盘）。
    pub upstream_disputed: bool,
    /// 连续曝光未被引用计数。
    pub unreferenced_streak: u16,
    /// 自治反馈置信度偏移（basis points）。
    pub confidence_offset_bp: i16,
    /// 图谱出边数（depends_on + derived_from + caused_by）。
    pub graph_edge_count: u16,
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
                state: MemoryState::Active,
                content_ref: Some(uri.clone()),
                source_trace: Some(axon_domain::MemorySourceTrace {
                    origin,
                    session_id: None,
                    cell_id: None,
                    summary: summary_owned,
                    evidence_ref: None,
                }),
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
            anti_pattern: None,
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
            palace_loci: Vec::new(),
            modality: "text".to_owned(),
            disputed: false,
            upstream_disputed: false,
            unreferenced_streak: 0,
            confidence_offset_bp: 0,
            graph_edge_count: 0,
        }
    }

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
            palace_anchor: self.palace_anchor,
            success_count: self.success_count,
            fail_count: self.fail_count,
        };
        crate::aging::decayed_score_basis_points_view(&view, now_ms)
    }
}

impl MemoryCard {
    /// 转成与既有 runtime/UI 兼容的 `MemoryCardRecord`。
    pub fn to_record(
        &self,
        now_ms: u64,
        superseded_by: Option<&MemoryCard>,
        stats: CardLiveStats,
    ) -> MemoryCardRecord {
        let effective_last_active = self.updated_at_ms.max(stats.last_active_ms);
        let half_life_days =
            crate::aging::effective_strength_days(self.kind, stats.success_count, stats.fail_count);
        let effective_confidence_bp = (i32::from(self.confidence_bp)
            + i32::from(stats.confidence_offset_bp))
        .clamp(1_000, 10_000) as u16;
        let effective_importance_bp = (i32::from(self.importance_bp)
            + i32::from(stats.importance_offset_bp))
        .clamp(1_000, 10_000) as u16;
        let aging = crate::aging::CardAgingView {
            kind: self.kind,
            updated_at_ms: self.updated_at_ms,
            last_active_at_ms: effective_last_active,
            confidence_bp: effective_confidence_bp,
            importance_bp: effective_importance_bp,
            archived: self.archived,
            palace_anchor: self.palace_anchor,
            success_count: stats.success_count,
            fail_count: stats.fail_count,
        };
        let decayed_bp = crate::aging::decayed_score_basis_points_view(&aging, now_ms);
        let is_superseded = superseded_by.is_some();
        let archived_at_ms = if self.archived || is_superseded {
            Some(self.updated_at_ms)
        } else {
            None
        };
        let state = if is_superseded {
            MemoryState::Superseded
        } else if self.archived {
            MemoryState::Archived
        } else {
            MemoryState::Active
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
                state,
                content_ref: Some(self.uri.clone()),
                source_trace: Some(source_trace),
            },
            memory_kind: self.kind,
            namespace_ref: Some(self.namespace_ref.clone()),
            repo_ref: None,
            user_ref: self.user_ref.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            last_active_at_ms: effective_last_active,
            ttl_expires_at_ms: None,
            confidence_basis_points: effective_confidence_bp,
            importance_basis_points: effective_importance_bp,
            success_count: stats.success_count,
            fail_count: stats.fail_count,
            archived_at_ms,
            prompt_text_persisted: false,
            raw_payload_persisted: false,
            remote_write_allowed: false,
            uri: self.uri.clone(),
            title: non_empty_or_none(&self.title),
            trigger_cue: non_empty_or_none(&self.trigger_cue),
            anti_pattern: non_empty_or_none(&self.anti_pattern),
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
            palace_loci: self.palace_loci.clone(),
            modality: if self.modality.trim().is_empty() {
                "text".to_owned()
            } else {
                self.modality.clone()
            },
            disputed: !self.palace_anchor && effective_confidence_bp < 4_000,
            upstream_disputed: false,
            unreferenced_streak: stats.unreferenced_streak,
            confidence_offset_bp: stats.confidence_offset_bp,
            graph_edge_count: (self.depends_on.len()
                + self.derived_from.len()
                + self.caused_by.len())
            .min(usize::from(u16::MAX)) as u16,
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
