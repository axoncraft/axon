//! 记忆衰减纯函数（标准 exp 半衰期 + 温和降权，拒绝多项式长尾畸变）。

use axon_domain::MemoryKind;

use crate::card::types::half_life_days_for_kind;

/// 默认半衰期兼容常量（知识/流程类 180 天；画像/偏好为 365 天，经验为 60 天）。
pub const MEMORY_DEFAULT_HALF_LIFE_DAYS: u64 = 180;

/// basis point 满分。
pub const MAX_BASIS_POINTS: u16 = 10_000;
/// 动态半衰期下限（天）。
pub const MEMORY_STRENGTH_MIN_DAYS: u64 = 14;
/// 动态半衰期上限（天）。
pub const MEMORY_STRENGTH_MAX_DAYS: u64 = 365;

const SUCCESS_MULTIPLIERS: [f64; 9] = [
    1.0,
    1.8,
    3.24,
    5.832,
    10.4976,
    18.89568,
    34.012224,
    61.2220032,
    110.19960576,
];
const FAILURE_MULTIPLIERS: [f64; 7] = [
    1.0,
    0.65,
    0.4225,
    0.274625,
    0.17850625,
    0.1160290625,
    0.075418890625,
];

const MS_PER_DAY: f64 = 86_400_000.0;

/// 解耦存储类型的衰减视图。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardAgingView {
    /// 记忆类型。
    pub kind: MemoryKind,
    /// 更新时间毫秒。
    pub updated_at_ms: u64,
    /// 最近活跃时间毫秒。
    pub last_active_at_ms: u64,
    /// 置信度 basis points。
    pub confidence_bp: u16,
    /// 重要度 basis points。
    pub importance_bp: u16,
    /// 是否归档。
    pub archived: bool,
    /// 是否为 Palace 强锚点（锚点衰减下限 0.85，普通卡 0.50）。
    pub palace_anchor: bool,
    /// 正向采纳次数（决定动态半衰期）。
    pub success_count: u32,
    /// 失败次数（决定动态半衰期）。
    pub fail_count: u32,
}

/// 按奖惩统计计算动态 strength_days：成功每次约 ×1.8，失败每次约 ×0.65，夹在 [14, 365] 天。
///
/// 以 kind 基线为起点，无样本时与类型固定半衰期完全一致。
#[must_use]
pub fn effective_strength_days(kind: MemoryKind, success_count: u32, fail_count: u32) -> u64 {
    let base = half_life_days_for_kind(kind) as f64;
    let success_mult = SUCCESS_MULTIPLIERS[success_count.min(8) as usize];
    let failure_mult = FAILURE_MULTIPLIERS[fail_count.min(6) as usize];
    (base * success_mult * failure_mult).round().clamp(
        MEMORY_STRENGTH_MIN_DAYS as f64,
        MEMORY_STRENGTH_MAX_DAYS as f64,
    ) as u64
}

/// 按动态 strength_days 计算温和衰减后的权重（basis points）。
///
/// 时间衰减因子 `decay = exp(-ln2 * age_days / half_life_days)`，
/// 普通卡乘温和因子 `0.5 + 0.5 * decay`，Palace 锚点卡乘 `0.85 + 0.15 * decay`。
#[must_use]
pub fn decayed_score_basis_points_view(view: &CardAgingView, now_ms: u64) -> u16 {
    let age_ms = now_ms.saturating_sub(view.last_active_at_ms.max(view.updated_at_ms)) as f64;
    let half_life_ms =
        effective_strength_days(view.kind, view.success_count, view.fail_count) as f64 * MS_PER_DAY;
    let decay = (-std::f64::consts::LN_2 * age_ms / half_life_ms).exp();
    let clamped = decay.clamp(0.0, 1.0);
    let gentle = if view.palace_anchor {
        0.85 + 0.15 * clamped
    } else {
        0.5 + 0.5 * clamped
    };
    let base =
        f64::from(view.confidence_bp) * f64::from(view.importance_bp) / f64::from(MAX_BASIS_POINTS);
    (base * gentle)
        .round()
        .clamp(0.0, f64::from(MAX_BASIS_POINTS)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [MemoryKind; 5] = [
        MemoryKind::Profile,
        MemoryKind::Preference,
        MemoryKind::Experience,
        MemoryKind::Knowledge,
        MemoryKind::Procedure,
    ];

    fn view(kind: MemoryKind, success: u32, fail: u32) -> CardAgingView {
        CardAgingView {
            kind,
            updated_at_ms: 0,
            last_active_at_ms: 0,
            confidence_bp: 9_000,
            importance_bp: 9_000,
            archived: false,
            palace_anchor: false,
            success_count: success,
            fail_count: fail,
        }
    }

    #[test]
    fn effective_strength_days_matches_baseline_without_samples() {
        for kind in KINDS {
            assert_eq!(
                effective_strength_days(kind, 0, 0),
                half_life_days_for_kind(kind),
                "无奖惩样本时必须与类型固定半衰期一致: {kind:?}"
            );
        }
    }

    #[test]
    fn effective_strength_days_monotonic_and_bounded() {
        for kind in KINDS {
            let base = effective_strength_days(kind, 0, 0);
            let one = effective_strength_days(kind, 1, 0);
            let many = effective_strength_days(kind, 8, 0);
            assert!(base <= one && one <= many, "成功样本必须单调抬升半衰期");
            assert!(many <= MEMORY_STRENGTH_MAX_DAYS);
            assert_eq!(
                effective_strength_days(kind, 100, 0),
                MEMORY_STRENGTH_MAX_DAYS,
                "成功样本饱和后必须被上限夹住"
            );
            let failed = effective_strength_days(kind, 0, 2);
            assert!(failed <= base, "失败样本必须缩短半衰期");
            assert!(failed >= MEMORY_STRENGTH_MIN_DAYS);
            let saturated_fail = effective_strength_days(kind, 0, 100);
            assert!(
                saturated_fail >= MEMORY_STRENGTH_MIN_DAYS && saturated_fail <= failed,
                "失败样本再多也必须被下限兜住且不超过少量失败"
            );
            if !matches!(kind, MemoryKind::Profile | MemoryKind::Preference) {
                assert_eq!(
                    saturated_fail, MEMORY_STRENGTH_MIN_DAYS,
                    "经验/知识/流程基线在失败饱和后应触及下限"
                );
            }
        }
    }

    #[test]
    fn decayed_score_rewards_success_and_penalizes_failure() {
        let day = 86_400_000u64;
        let now = 400 * day;
        let aged = |success, fail| {
            let mut item = view(MemoryKind::Experience, success, fail);
            item.updated_at_ms = now - 180 * day;
            item.last_active_at_ms = item.updated_at_ms;
            decayed_score_basis_points_view(&item, now)
        };
        let baseline = aged(0, 0);
        let boosted = aged(2, 0);
        let penalized = aged(0, 2);
        assert!(boosted > baseline, "成功反馈必须提高同刻衰减分");
        assert!(penalized < baseline, "失败反馈必须压低同刻衰减分");
    }
}
