//! 记忆写入前的语义/词面近似重复与反模式约束预检。

use std::path::Path;
use std::sync::Arc;

use axon_domain::{AxonError, AxonResult};
use axon_memory::{
    CardWriteDraft, MEMORY_SIMILAR_BLOCK_BASIS_POINTS, MemoryHub, SimilarExistingCard,
};

pub(super) fn precheck_similar_existing(
    hub: &Arc<MemoryHub>,
    scope: &axon_memory::MemoryHybridScope,
    draft: &CardWriteDraft,
    query_vec: Option<&[f32]>,
    enabled: bool,
    auto_reinforce: bool,
    cwd: Option<&Path>,
) -> AxonResult<Option<SimilarExistingCard>> {
    if !enabled {
        return Ok(None);
    }
    let Some(similar) = hub.find_similar_card_semantic(
        draft.kind,
        scope,
        draft.title.as_deref().unwrap_or(""),
        &draft.tags,
        &draft.summary,
        query_vec,
        cwd,
        cwd,
    )?
    else {
        return Ok(None);
    };
    if similar.similarity_bp >= MEMORY_SIMILAR_BLOCK_BASIS_POINTS {
        if similar.summary.trim() == draft.summary.trim() {
            return Ok(None);
        }
        let surprise_bp = axon_memory::compute_surprise_basis_points(
            similar.similarity_bp,
            false,
            draft
                .anti_pattern
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            false,
        );
        if auto_reinforce && surprise_bp < 3_000 {
            return Ok(Some(similar));
        }
        let preview = similar.summary.trim().chars().take(60).collect::<String>();
        return Err(AxonError::tool_invalid_arguments(format!(
            "检测到近似重复记忆（相似度 {:.1}%，similarityBp={}，surpriseBp={}，memoryId={}，uri={}，摘要：{}）：请用 supersedes_memory_ids 替代旧卡或用 revise_in_place 原地修订，不要重复新写。",
            f64::from(similar.similarity_bp) / 100.0,
            similar.similarity_bp,
            surprise_bp,
            similar.card_id,
            similar.uri,
            preview
        )));
    }
    Ok(Some(similar))
}

pub(super) fn precheck_anti_pattern_conflict(
    hub: &Arc<MemoryHub>,
    scope: &axon_memory::MemoryHybridScope,
    draft: &CardWriteDraft,
    enabled: bool,
    cwd: Option<&Path>,
) -> AxonResult<()> {
    if !enabled {
        return Ok(());
    }
    let Some(conflict) = hub.find_anti_pattern_conflict(
        draft.kind,
        scope,
        draft.title.as_deref().unwrap_or(""),
        &draft.summary,
        cwd,
        cwd,
    )?
    else {
        return Ok(());
    };
    let preview = conflict
        .anti_pattern
        .trim()
        .chars()
        .take(80)
        .collect::<String>();
    Err(AxonError::tool_invalid_arguments(format!(
        "命中已有反模式约束（antiPatternBp={}，memoryId={}，uri={}，anti_pattern：{}）：本次写入与既有规则的反模式冲突，请勿重复记录该反模式；若确需改判，请用 supersedes_memory_ids 替代旧卡或 revise_in_place 原地修订。",
        conflict.similarity_bp, conflict.card_id, conflict.uri, preview
    )))
}

pub(super) fn precheck_polarity_contradiction(
    hub: &Arc<MemoryHub>,
    scope: &axon_memory::MemoryHybridScope,
    draft: &CardWriteDraft,
    query_vec: Option<&[f32]>,
    enabled: bool,
    cwd: Option<&Path>,
) -> AxonResult<()> {
    if !enabled {
        return Ok(());
    }
    let Some(conflict) = hub.find_polarity_contradiction(
        draft.kind,
        scope,
        draft.title.as_deref().unwrap_or(""),
        &draft.summary,
        query_vec,
        cwd,
        cwd,
    )?
    else {
        return Ok(());
    };
    let preview = conflict.summary.trim().chars().take(80).collect::<String>();
    Err(AxonError::tool_invalid_arguments(format!(
        "检测到极性逻辑矛盾（topicBp={}，memoryId={}，uri={}，既有规则：{}）：新写入与已有活跃规则结论相反，请用 supersedes_memory_ids 替代旧卡或 revise_in_place 原地修订。",
        conflict.topic_bp, conflict.card_id, conflict.uri, preview
    )))
}
