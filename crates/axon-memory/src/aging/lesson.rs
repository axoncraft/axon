//! 保质期提示（仅用于展示，不再在排序里对老经验直接归零）。

use axon_domain::MemoryKind;

/// 正常注入的上限天数。
pub const LESSON_NORMAL_MAX_DAYS: i64 = 180;
/// 半权重提示的上限天数。
pub const LESSON_STALE_MAX_DAYS: i64 = 365;

const MS_PER_DAY: i64 = 86_400_000;

/// 教训类记忆的保质期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LessonFreshness {
    /// 正常。
    Fresh,
    /// 超过 180 天未更新（提示复核，权重已由温和衰减处理）。
    HalfWeight,
    /// 超过 365 天未更新（提示复核）。
    Expired,
}

/// 是否为经验/流程类记忆。
#[must_use]
pub const fn is_lesson_kind(kind: MemoryKind) -> bool {
    matches!(kind, MemoryKind::Procedure | MemoryKind::Experience)
}

/// 计算保质期状态。
#[must_use]
pub fn lesson_freshness(kind: MemoryKind, updated_at_ms: u64, now_ms: u64) -> LessonFreshness {
    if !is_lesson_kind(kind) {
        return LessonFreshness::Fresh;
    }
    let age_days = now_ms.saturating_sub(updated_at_ms) as i64 / MS_PER_DAY;
    if age_days <= LESSON_NORMAL_MAX_DAYS {
        LessonFreshness::Fresh
    } else if age_days <= LESSON_STALE_MAX_DAYS {
        LessonFreshness::HalfWeight
    } else {
        LessonFreshness::Expired
    }
}
