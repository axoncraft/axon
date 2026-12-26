//! 记忆代谢策略层：只依赖轻量视图与纯函数。

mod decay;
mod lesson;

pub use decay::{
    CardAgingView, MAX_BASIS_POINTS, MEMORY_DEFAULT_HALF_LIFE_DAYS, MEMORY_STRENGTH_MAX_DAYS,
    MEMORY_STRENGTH_MIN_DAYS, decayed_score_basis_points_view, effective_strength_days,
};
pub use lesson::{LessonFreshness, is_lesson_kind, lesson_freshness};

use crate::card::types::MemoryCardRecord;

/// 低活性记录归档阈值（极保守：由于乘子下限为 0.5*base，仅在极低置信/重要度时触发）。
pub const MEMORY_ARCHIVE_SCORE_THRESHOLD_BASIS_POINTS: u16 = 1_500;

/// 卡片是否处于可召回的活跃状态（未归档、未被替代、TTL 未过期）。
#[must_use]
pub fn is_active_card(
    card: &crate::card::types::MemoryCard,
    superseded: bool,
    now_ms: u64,
) -> bool {
    let _ = now_ms;
    !card.archived && !superseded
}

/// 记录视图是否仍可被召回（供外部兼容调用）。
#[must_use]
pub fn is_active_recallable(record: &MemoryCardRecord) -> bool {
    record.archived_at_ms.is_none() && !record.superseded
}

/// 综合时效分数（仅做温和衰减，不做经验 365 天硬归零，避免误杀仍正确的流程）。
#[must_use]
pub fn aging_score_basis_points(record: &MemoryCardRecord, now_ms: u64) -> u16 {
    record.decayed_score_basis_points_for(now_ms)
}

/// 统一自动归档判据：Palace 锚点永不自动归档；普通卡满足极低衰减分或长期未访问低置信条件时返回 true。
#[must_use]
pub fn should_auto_archive_view(view: &CardAgingView, activity_count: u32, now_ms: u64) -> bool {
    if view.archived || view.palace_anchor {
        return false;
    }
    if decayed_score_basis_points_view(view, now_ms) < MEMORY_ARCHIVE_SCORE_THRESHOLD_BASIS_POINTS {
        return true;
    }
    const MS_PER_DAY: u64 = 86_400_000;
    let last_active = view.last_active_at_ms.max(view.updated_at_ms);
    let age_days = now_ms.saturating_sub(last_active) / MS_PER_DAY;
    let min_age_days = effective_strength_days(view.kind, view.success_count, view.fail_count)
        .saturating_mul(4)
        .max(180);
    age_days > min_age_days && activity_count == 0 && view.confidence_bp < 7_000
}

/// 是否建议归档：与 `library_maintain::maintain` 共用 `should_auto_archive_view` 单一判据。
#[must_use]
pub fn should_archive(record: &MemoryCardRecord, now_ms: u64) -> bool {
    if !is_active_recallable(record) {
        return false;
    }
    let view = CardAgingView {
        kind: record.memory_kind,
        updated_at_ms: record.updated_at_ms,
        last_active_at_ms: record.last_active_at_ms,
        confidence_bp: record.confidence_basis_points,
        importance_bp: record.importance_basis_points,
        archived: record.archived_at_ms.is_some(),
        palace_anchor: record.palace_anchor,
        success_count: record.success_count,
        fail_count: record.fail_count,
    };
    let activity = record.success_count.saturating_add(record.fail_count);
    should_auto_archive_view(&view, activity, now_ms)
}
