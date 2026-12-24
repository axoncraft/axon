//! 记忆代谢策略层：只依赖轻量视图与纯函数。

mod decay;
mod lesson;

pub use decay::{
    CardAgingView, MAX_BASIS_POINTS, MEMORY_DEFAULT_HALF_LIFE_DAYS, decayed_score_basis_points_view,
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

/// 是否建议归档（极老且长期未被引用访问的经验卡，由显式 consolidate 判定）。
#[must_use]
pub fn should_archive(record: &MemoryCardRecord, now_ms: u64) -> bool {
    is_active_recallable(record)
        && record.decayed_score_basis_points_for(now_ms)
            < MEMORY_ARCHIVE_SCORE_THRESHOLD_BASIS_POINTS
}
