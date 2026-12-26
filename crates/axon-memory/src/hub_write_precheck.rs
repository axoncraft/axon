//! 写入前的同库预检：相似卡提示与反模式（anti_pattern）约束拦截。

use std::path::Path;
use std::sync::Arc;

use axon_domain::{AxonResult, MemoryKind};

use crate::card::types::{MEMORY_SIMILAR_HINT_BASIS_POINTS, SimilarExistingCard};
use crate::hub::MemoryHub;
use crate::retrieval::MemoryHybridScope;

impl MemoryHub {
    /// 写入前按标题+标签+摘要 Token 集合 Jaccard 查找同 namespace、同 kind 的最相似活跃卡。
    pub fn find_similar_card_by_tokens(
        self: &Arc<Self>,
        kind: MemoryKind,
        scope: &MemoryHybridScope,
        title: &str,
        tags: &[String],
        summary: &str,
        cwd_hint: Option<&Path>,
        workspace_root_hint: Option<&Path>,
    ) -> AxonResult<Option<SimilarExistingCard>> {
        let target = self.resolve_library_for_write(kind, scope, cwd_hint, workspace_root_hint)?;
        Ok(target.lib.find_similar_card_by_tokens(
            &target.namespace_ref,
            kind,
            title,
            tags,
            summary,
            MEMORY_SIMILAR_HINT_BASIS_POINTS,
        ))
    }

    /// 写入前按词面 + 可选语义向量查找同 namespace、同 kind 的最相似活跃卡。
    #[allow(clippy::too_many_arguments)]
    pub fn find_similar_card_semantic(
        self: &Arc<Self>,
        kind: MemoryKind,
        scope: &MemoryHybridScope,
        title: &str,
        tags: &[String],
        summary: &str,
        query_vec: Option<&[f32]>,
        cwd_hint: Option<&Path>,
        workspace_root_hint: Option<&Path>,
    ) -> AxonResult<Option<SimilarExistingCard>> {
        let target = self.resolve_library_for_write(kind, scope, cwd_hint, workspace_root_hint)?;
        Ok(target.lib.find_similar_card_semantic(
            &target.namespace_ref,
            kind,
            title,
            tags,
            summary,
            query_vec,
            &self.vectors,
            MEMORY_SIMILAR_HINT_BASIS_POINTS,
        ))
    }

    /// 预测编码低惊奇度强化：向既有活跃卡追加去重证据并记录一次正向统计反馈。
    pub fn reinforce_card_by_id(
        self: &Arc<Self>,
        card_id: u64,
        extra_evidence: Option<&str>,
        now_ms: u64,
    ) -> AxonResult<Option<crate::MemoryCardRecord>> {
        for lib in self.all_libraries_including_registered() {
            if lib.read_snapshot().by_id.contains_key(&card_id) {
                let card = lib.reinforce_existing_card(card_id, extra_evidence, now_ms)?;
                let _ = crate::storage::stats_wal::global_stats().apply_feedback_delta_with_scores(
                    &lib.library_root,
                    card_id,
                    1,
                    0,
                    0,
                    0,
                    now_ms,
                );
                return Ok(Some(card.to_record(now_ms, None, Default::default())));
            }
        }
        Ok(None)
    }

    /// 写后为新卡自动发现并挂载最多 2 条高质量关联边。
    pub fn auto_link_card_by_id(
        self: &Arc<Self>,
        card_id: u64,
        context_uris: &[String],
        now_ms: u64,
    ) -> AxonResult<usize> {
        for lib in self.all_libraries_including_registered() {
            if lib.read_snapshot().by_id.contains_key(&card_id) {
                return lib.auto_link_card(card_id, &self.vectors, context_uris, now_ms);
            }
        }
        Ok(0)
    }

    /// 写入前查找同 namespace、同 kind 活跃卡的反模式约束命中。
    pub fn find_anti_pattern_conflict(
        self: &Arc<Self>,
        kind: MemoryKind,
        scope: &MemoryHybridScope,
        title: &str,
        summary: &str,
        cwd_hint: Option<&Path>,
        workspace_root_hint: Option<&Path>,
    ) -> AxonResult<Option<crate::AntiPatternConflict>> {
        let target = self.resolve_library_for_write(kind, scope, cwd_hint, workspace_root_hint)?;
        Ok(target
            .lib
            .find_anti_pattern_conflict(&target.namespace_ref, kind, title, summary))
    }

    /// 写入前查找同 namespace、同 kind 活跃卡的极性逻辑矛盾（禁止 vs 必须）。
    #[allow(clippy::too_many_arguments)]
    pub fn find_polarity_contradiction(
        self: &Arc<Self>,
        kind: MemoryKind,
        scope: &MemoryHybridScope,
        title: &str,
        summary: &str,
        query_vec: Option<&[f32]>,
        cwd_hint: Option<&Path>,
        workspace_root_hint: Option<&Path>,
    ) -> AxonResult<Option<crate::ContradictionConflict>> {
        let target = self.resolve_library_for_write(kind, scope, cwd_hint, workspace_root_hint)?;
        Ok(target.lib.find_polarity_contradiction(
            &target.namespace_ref,
            kind,
            title,
            summary,
            query_vec,
            &self.vectors,
        ))
    }
}
