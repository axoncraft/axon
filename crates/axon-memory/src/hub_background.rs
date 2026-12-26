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
    /// 图谱演化新建的关联边数。
    pub graph_links_added: usize,
    /// 因上游替代而被级联重定向的边数。
    pub graph_links_repointed: usize,
    /// 清理的悬空边数。
    pub graph_dangling_pruned: usize,
    /// 从 Hebbian 共现晋升为永久边的对数。
    pub coactivation_promoted: usize,
}

impl MemoryHub {
    /// 后台维护：清理 `.trash/`、自然归档低活性卡、自动合并同主题碎片卡并演化关系图谱。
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
            let evolved = lib.evolve_graph(now_ms, &self.vectors, false)?;
            report.graph_links_added += evolved.links_added;
            report.graph_links_repointed += evolved.links_repointed;
            report.graph_dangling_pruned += evolved.dangling_pruned;
            report.coactivation_promoted += evolved.coactivation_promoted;
        }
        Ok(report)
    }

    /// 跨库执行图谱演化预览或落盘。
    pub fn evolve_all_graphs(
        &self,
        now_ms: u64,
        dry_run: bool,
    ) -> AxonResult<crate::GraphEvolutionReport> {
        let mut report = crate::GraphEvolutionReport::default();
        for lib in self.all_libraries_including_registered() {
            report.extend(lib.evolve_graph(now_ms, &self.vectors, dry_run)?);
        }
        Ok(report)
    }

    /// 跨库统计 Hebbian 共现记忆对总数（`count >= 2`）。
    #[must_use]
    pub fn count_coactivation_pairs(&self) -> usize {
        self.all_libraries_including_registered()
            .into_iter()
            .map(|lib| {
                crate::storage::coactivation::load_coactivation_edges(&lib.library_root, 2).len()
            })
            .sum()
    }

    /// 跨库统计尚未解决的活跃极性矛盾卡对总数。
    #[must_use]
    pub fn count_unresolved_contradictions(&self) -> usize {
        self.all_libraries_including_registered()
            .into_iter()
            .map(|lib| lib.count_unresolved_contradictions())
            .sum()
    }

    /// 跨库自动合并同主题 >=3 条的碎片卡；`dry_run=true` 仅返回计划，不落盘。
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
