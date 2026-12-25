//! Memory 后台维护与显式巩固入口（替代原 SQLite 定时巩固流水线）。

use axon_domain::{AxonError, AxonResult};
use axon_memory::{
    MemoryArchiveStatus, MemoryHub, MemoryOrchestrator, MemoryVisibility, is_active_recallable,
    should_archive,
};

/// 进程内后台维护默认周期（1 小时）。
pub const MEMORY_CONSOLIDATION_DEFAULT_INTERVAL_MS: u64 = 3_600_000;
/// 维护原因：卡片已归档。
pub const MEMORY_CONSOLIDATION_REASON_CONFLICT_ARCHIVED: &str = "conflictArchived";

/// 巩固输入。
#[derive(Debug, Clone, Copy)]
pub struct MemoryConsolidationInput<'a> {
    /// Memory 中枢。
    pub orchestrator: &'a MemoryOrchestrator,
    /// 当前时间毫秒。
    pub now_ms: u64,
}

/// 单类维护动作解释。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryConsolidationExplanation {
    /// 动作名称。
    pub action: &'static str,
    /// 影响卡片数。
    pub affected_records: usize,
    /// 说明。
    pub summary: &'static str,
}

/// 巩固报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryConsolidationReport {
    /// 过期回收站清理数。
    pub ttl_cleaned: usize,
    /// 低活性归档数。
    pub low_activity_archived: usize,
    /// 兼容字段：恒为 0（重复写在源头自动合并）。
    pub duplicate_tombstones: usize,
    /// 兼容字段：恒为 0（冲突由显式 supersedes 替代处理）。
    pub conflict_archived: usize,
    /// 兼容字段：恒为 0（无外部派生投影表）。
    pub projection_pruned_records: usize,
    /// 维护后活跃卡片数。
    pub active_records: usize,
    /// 是否不持久化 prompt 原文。
    pub ref_only: bool,
    /// 是否允许远控写入。
    pub remote_write_allowed: bool,
    /// 结果原因。
    pub reason: &'static str,
    /// 动作说明列表。
    pub explanations: Vec<MemoryConsolidationExplanation>,
}

/// 后台维护执行器。
#[derive(Debug, Default, Clone, Copy)]
pub struct MemoryConsolidationRuntime;

impl MemoryConsolidationRuntime {
    /// 执行 `.trash/` 超期清理与极低活性卡片归档。
    pub fn consolidate(
        &self,
        input: &MemoryConsolidationInput<'_>,
    ) -> AxonResult<MemoryConsolidationReport> {
        if input.now_ms == 0 {
            return Err(AxonError::invalid_input("维护时间戳必须大于 0"));
        }
        run_maintenance_pass(input.orchestrator, input.now_ms, false)
    }

    /// 只预览不落盘。
    pub fn preview(
        &self,
        input: &MemoryConsolidationInput<'_>,
    ) -> AxonResult<MemoryConsolidationReport> {
        if input.now_ms == 0 {
            return Err(AxonError::invalid_input("维护时间戳必须大于 0"));
        }
        run_maintenance_pass(input.orchestrator, input.now_ms, true)
    }
}

fn run_maintenance_pass(
    hub: &MemoryHub,
    now_ms: u64,
    dry_run: bool,
) -> AxonResult<MemoryConsolidationReport> {
    let active_cards = hub.list_timeline(
        None,
        MemoryArchiveStatus::Active,
        None,
        MemoryVisibility::All,
        None,
        50_000,
        None,
    );
    let mut low_activity_archived = 0usize;
    for record in &active_cards {
        if is_active_recallable(record) && should_archive(record, now_ms) {
            if !dry_run {
                hub.archive_card(record.record.id.0, now_ms)?;
            }
            low_activity_archived = low_activity_archived.saturating_add(1);
        }
    }
    let trash_cleaned = if dry_run {
        0
    } else {
        hub.run_background_maintenance(now_ms).0
    };
    let summary = hub.aggregate_summary(MemoryArchiveStatus::Active, None, MemoryVisibility::All);
    let mut explanations = Vec::new();
    if low_activity_archived > 0 {
        explanations.push(MemoryConsolidationExplanation {
            action: "archive_low_activity",
            affected_records: low_activity_archived,
            summary: "极低活性卡片已退出召回，文件保留可恢复",
        });
    }
    if trash_cleaned > 0 {
        explanations.push(MemoryConsolidationExplanation {
            action: "clean_trash",
            affected_records: trash_cleaned,
            summary: "清理超过 30 天的遗忘卡片备份",
        });
    }
    Ok(MemoryConsolidationReport {
        ttl_cleaned: trash_cleaned,
        low_activity_archived,
        duplicate_tombstones: 0,
        conflict_archived: 0,
        projection_pruned_records: 0,
        active_records: summary.active,
        ref_only: true,
        remote_write_allowed: false,
        reason: "memory background maintenance completed",
        explanations,
    })
}
