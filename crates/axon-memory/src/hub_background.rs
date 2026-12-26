//! 后台维护汇总与自动合并接入（跨所有已知库）。

use axon_domain::AxonResult;

use crate::hub::MemoryHub;
use crate::library_auto_merge::AutoMergeReport;

/// 一轮后台维护的汇总结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackgroundMaintenanceReport {
    /// 清理的超期回收站文件数。
    pub trash_cleaned: usize,
    /// 自然归档的低活性卡片数。
    pub auto_archived: usize,
    /// 自动合并的同主题簇数。
    pub auto_merged_clusters: usize,
    /// 被并入并归档的碎片卡数。
    pub auto_merged_cards: usize,
}

impl MemoryHub {
    /// 后台维护：清理 `.trash/`、自然归档低活性卡，并自动合并同主题碎片卡。
    pub fn run_background_maintenance_report(
        &self,
        now_ms: u64,
    ) -> AxonResult<BackgroundMaintenanceReport> {
        let mut report = BackgroundMaintenanceReport::default();
        for lib in self.all_libraries_including_registered() {
            let (cleaned, archived) = lib.maintain(now_ms);
            report.trash_cleaned += cleaned;
            report.auto_archived += archived;
            let merged = lib.auto_merge_similar_cards(now_ms, false)?;
            report.auto_merged_clusters += merged.merged_clusters();
            report.auto_merged_cards += merged.merged_cards();
        }
        Ok(report)
    }

    /// 跨库自动合并同主题 ≥3 条的碎片卡；`dry_run=true` 仅返回计划，不落盘。
    pub fn auto_merge_similar_cards(
        &self,
        now_ms: u64,
        dry_run: bool,
    ) -> AxonResult<AutoMergeReport> {
        let mut report = AutoMergeReport::default();
        for lib in self.all_libraries_including_registered() {
            report.extend(lib.auto_merge_similar_cards(now_ms, dry_run)?);
        }
        Ok(report)
    }
}
