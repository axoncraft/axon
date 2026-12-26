//! Memory 后台维护与显式巩固入口（替代原 SQLite 定时巩固流水线）。

use axon_domain::{AxonError, AxonResult};
use axon_memory::{
    MemoryArchiveStatus, MemoryHub, MemoryVisibility, is_active_recallable, should_archive,
};

/// 进程内后台维护默认周期（1 小时）。
pub const MEMORY_CONSOLIDATION_DEFAULT_INTERVAL_MS: u64 = 3_600_000;
/// 维护原因：卡片已归档。
pub const MEMORY_CONSOLIDATION_REASON_CONFLICT_ARCHIVED: &str = "conflictArchived";

/// 巩固输入。
#[derive(Debug, Clone, Copy)]
pub struct MemoryConsolidationInput<'a> {
    /// Memory 中枢。
    pub orchestrator: &'a MemoryHub,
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
    /// 自动合并的同主题簇数。
    pub auto_merged_clusters: usize,
    /// 被并入并归档的碎片卡数。
    pub auto_merged_cards: usize,
    /// 图谱演化新建的关联边数。
    pub graph_links_added: usize,
    /// 因上游替代而被级联重定向的边数。
    pub graph_links_repointed: usize,
    /// 清理的悬空边数。
    pub graph_dangling_pruned: usize,
    /// 从 Hebbian 共现晋升为永久边的对数。
    pub coactivation_promoted: usize,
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
    let maintenance = if dry_run {
        let preview = hub.auto_merge_similar_cards(now_ms, true)?;
        let evolved = hub.evolve_all_graphs(now_ms, true)?;
        axon_memory::BackgroundMaintenanceReport {
            auto_merged_clusters: preview.merged_clusters(),
            auto_merged_cards: preview.merged_cards(),
            graph_links_added: evolved.links_added,
            graph_links_repointed: evolved.links_repointed,
            graph_dangling_pruned: evolved.dangling_pruned,
            coactivation_promoted: evolved.coactivation_promoted,
            ..Default::default()
        }
    } else {
        hub.run_background_maintenance_report(now_ms)?
    };
    let trash_cleaned = maintenance.trash_cleaned;
    let low_activity_archived = low_activity_archived.saturating_add(maintenance.auto_archived);
    let auto_merged_clusters = maintenance.auto_merged_clusters;
    let auto_merged_cards = maintenance.auto_merged_cards;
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
    if auto_merged_clusters > 0 {
        explanations.push(MemoryConsolidationExplanation {
            action: "auto_merge_similar",
            affected_records: auto_merged_cards,
            summary: "同主题碎片卡已自动合并到规范卡并归档",
        });
    }
    let graph_changed = maintenance.graph_links_added
        + maintenance.graph_links_repointed
        + maintenance.graph_dangling_pruned
        + maintenance.coactivation_promoted;
    if graph_changed > 0 {
        explanations.push(MemoryConsolidationExplanation {
            action: "evolve_graph",
            affected_records: graph_changed,
            summary: "记忆关系图谱已完成自动建边、重定向、悬空清理或共现晋升",
        });
    }
    Ok(MemoryConsolidationReport {
        ttl_cleaned: trash_cleaned,
        low_activity_archived,
        auto_merged_clusters,
        auto_merged_cards,
        graph_links_added: maintenance.graph_links_added,
        graph_links_repointed: maintenance.graph_links_repointed,
        graph_dangling_pruned: maintenance.graph_dangling_pruned,
        coactivation_promoted: maintenance.coactivation_promoted,
        active_records: summary.active,
        ref_only: true,
        remote_write_allowed: false,
        reason: "memory background maintenance completed",
        explanations,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axon_domain::MemoryKind;
    use axon_memory::{CardWriteDraft, LibraryRuntime, MemoryHub};

    use super::*;

    fn draft(summary: &str, confidence_bp: u16) -> CardWriteDraft {
        CardWriteDraft {
            kind: MemoryKind::Experience,
            summary: summary.to_owned(),
            evidence: format!("实测证据：{summary}"),
            title: Some(summary.chars().take(18).collect()),
            trigger_cue: Some("处理部署与日志相关问题时触发".to_owned()),
            anti_pattern: None,
            tags: vec!["consolidate-topic".to_owned()],
            body: None,
            supersedes_ids: Vec::new(),
            confidence_bp,
            importance_bp: 8_500,
            source_session: Some("consolidation-test".to_owned()),
            palace_anchor: false,
            palace_loci: Vec::new(),
            modality: None,
            depends_on: Vec::new(),
            derived_from: Vec::new(),
            caused_by: Vec::new(),
        }
    }

    fn write_three_similar(lib: &Arc<LibraryRuntime>, now_ms: u64) {
        for (suffix, confidence) in [("甲", 9_600u16), ("乙", 9_200), ("丙", 8_900)] {
            let item = draft(
                &format!("部署失败时先检查 SSH 443 端口与代理配置{suffix}"),
                confidence,
            );
            lib.write_card(item, now_ms, None, "workspace:test", None, false)
                .unwrap();
        }
    }

    #[test]
    fn preview_reports_auto_merge_plan_and_consolidate_applies_it_idempotently() {
        let temp = axon_test_support::test_temp_dir();
        let hub = MemoryHub::for_axon_root(temp.path().join("axon-home"), false, 256);
        let lib = hub.personal_library().unwrap();
        let now = 1_800_000_000_000u64;
        write_three_similar(&lib, now);

        let runtime = MemoryConsolidationRuntime;
        let input = MemoryConsolidationInput {
            orchestrator: &hub,
            now_ms: now + 1_000,
        };
        let preview = runtime.preview(&input).unwrap();
        assert_eq!(preview.auto_merged_clusters, 1);
        assert_eq!(preview.auto_merged_cards, 2);
        assert_eq!(preview.active_records, 3, "预览不得归档碎片卡");

        let applied = runtime.consolidate(&input).unwrap();
        assert_eq!(applied.auto_merged_clusters, 1);
        assert_eq!(applied.auto_merged_cards, 2);
        assert_eq!(applied.active_records, 1, "规范卡活跃，碎片卡归档");
        assert!(
            applied
                .explanations
                .iter()
                .any(|item| item.action == "auto_merge_similar" && item.affected_records == 2)
        );

        let again = runtime.consolidate(&input).unwrap();
        assert_eq!(again.auto_merged_clusters, 0, "重复巩固必须幂等");
        assert_eq!(again.auto_merged_cards, 0);
    }
}
