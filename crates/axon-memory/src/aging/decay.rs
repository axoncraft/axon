//! 记忆衰减纯函数（标准 exp 半衰期 + 温和降权，拒绝多项式长尾畸变）。

use axon_domain::MemoryKind;

use crate::card::types::half_life_days_for_kind;

/// 默认半衰期兼容常量（知识/流程类 180 天；画像/偏好为 365 天，经验为 60 天）。
pub const MEMORY_DEFAULT_HALF_LIFE_DAYS: u64 = 180;

/// basis point 满分。
pub const MAX_BASIS_POINTS: u16 = 10_000;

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
}

/// 按 kind 半衰期计算温和衰减后的权重（basis points）。
///
/// 时间衰减因子 `decay = exp(-ln2 * age_days / half_life_days)`，
/// 排序权重只乘温和因子 `0.5 + 0.5 * decay`，避免半年前的事实被人为压成 0。
#[must_use]
pub fn decayed_score_basis_points_view(view: &CardAgingView, now_ms: u64) -> u16 {
    let age_ms = now_ms.saturating_sub(view.last_active_at_ms.max(view.updated_at_ms)) as f64;
    let half_life_ms = half_life_days_for_kind(view.kind) as f64 * MS_PER_DAY;
    let decay = (-std::f64::consts::LN_2 * age_ms / half_life_ms).exp();
    let gentle = 0.5 + 0.5 * decay.clamp(0.0, 1.0);
    let base =
        f64::from(view.confidence_bp) * f64::from(view.importance_bp) / f64::from(MAX_BASIS_POINTS);
    (base * gentle)
        .round()
        .clamp(0.0, f64::from(MAX_BASIS_POINTS)) as u16
}
