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
}
