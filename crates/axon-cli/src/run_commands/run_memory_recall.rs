use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use axon_agent_runtime::{
    agent_model_memory_guidance_for_origin, agent_model_memory_guidance_projection,
};
use axon_config::AxonConfig;
use axon_crypto::sha256_tagged_ref;
use axon_memory::{
    MEMORY_GLOBAL_NAMESPACE_REF, MEMORY_QUERY_EMBEDDING_DISABLED, MEMORY_QUERY_EMBEDDING_GENERATED,
    MemoryCardRecord, MemoryHub, MemoryHybridHit, MemoryHybridScope, MemoryRetrievalMode,
    MemoryTurnContext, MemoryTurnHit, recalled_usage_events, record_read_usage_async,
};
use axon_session::{WorkspaceSnapshot, WorkspaceSnapshotFieldState};
use serde::Serialize;

use crate::memory_image_ref::first_attachment_image_ref;

use axon_session_runtime::{TurnPerformanceRecorder, TurnPerformanceStage};

use super::{RunCommand, provider_stream_idle_timeout, run_execution::now_ms};

const MEMORY_RECALL_STATUS_HYBRID: &str = "hybrid";
const MEMORY_RECALL_STATUS_TEXT_FALLBACK: &str = "text_fallback";
const MEMORY_RECALL_STATUS_CORE_FALLBACK: &str = "core_fallback";
const MEMORY_RECALL_STATUS_SKIPPED: &str = "skipped";
/// 单次自动召回最多注入的 Memory 条目数；后续仍受 Context Token Budget 约束。
const MEMORY_HIT_LIMIT: usize = 8;
/// 单次自动召回的 L1 摘要 Token 预算上限，避免未缓存尾部膨胀。
const AUTO_RECALL_MAX_TOKENS: usize = 1_024;
/// `axon run` 的 Memory recall 准备结果。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct PreparedMemoryRecall {
    /// 可注入模型上下文的 ref-only Memory 命中。
    pub(super) hits: Vec<MemoryHybridHit>,
    /// JSON 输出中的可观测召回摘要；不包含 prompt 原文或 provider raw payload。
    pub(super) event: Option<RunMemoryRecallEvent>,
}

/// `axon run` 的 Memory recall 摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunMemoryRecallEvent {
    pub(super) status: &'static str,
    pub(super) hit_count: usize,
    #[serde(skip)]
    pub(super) hit_memory_ids: Vec<u64>,
    #[serde(skip)]
    pub(super) hit_ref_pairs: Vec<(u64, String)>,
    #[serde(skip)]
    pub(super) memory_turn_hits: Vec<MemoryTurnHit>,
    #[serde(skip)]
    pub(super) hit_summaries: Vec<(String, String)>,
    pub(super) hit_refs: Vec<String>,
    pub(super) scope: RunMemoryScopeEvent,
    pub(super) trace: Vec<RunMemoryRecallTraceEvent>,
    pub(super) debugging_experience_hit_count: usize,
    pub(super) procedural_review_hit_count: usize,
    pub(super) embedding_status: &'static str,
    pub(super) reason: Option<String>,
    pub(super) tool_guidance: Vec<String>,
    pub(super) remote_payload_allowed: bool,
    pub(super) prompt_text_persisted: bool,
    pub(super) raw_payload_persisted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RunMemoryScopeEvent {
    #[serde(rename = "namespaceRef")]
    pub(super) namespace: String,
    #[serde(rename = "repoRef")]
    pub(super) repo: Option<String>,
    #[serde(rename = "branchRef")]
    pub(super) branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RunMemoryRecallTraceEvent {
    pub(super) content_ref: String,
    pub(super) score_basis_points: u16,
    pub(super) scope_match: &'static str,
    /// 该命中是否进入 MemoryRecall section 的注入候选集。
    ///
    /// 注意：这不是「模型最终读到」的精确事实，预算裁剪或披露策略可能整体丢弃该
    /// section。自治反馈判定「记忆是否被采纳」走的是
    /// `run_memory_usefulness` 的真实引用解析，不要拿本字段代替。
    pub(super) prompt_injected: bool,
    pub(super) tool_guidance_applied: bool,
}

pub(super) fn prepare_memory_recall_for_run(
    config_path: &Path,
    config: &AxonConfig,
    prompt: &str,
    attached_files: &[PathBuf],
    command: &RunCommand,
    scope: RunMemoryScopeEvent,
    disclosure: axon_domain::DisclosurePolicy,
    performance: Option<&dyn TurnPerformanceRecorder>,
) -> PreparedMemoryRecall {
    let recall_started = std::time::Instant::now();
    let Ok(orchestrator) = MemoryHub::shared_for_config(config_path, config) else {
        // 不可用也要留一行：否则「这条链路从来没跑过」与「跑了但没命中」无法区分。
        crate::runtime_memory_metrics::record_recall(
            config_path,
            crate::runtime_memory_metrics::MemoryRecallSample {
                sampled_at_ms: crate::runtime_memory_metrics::current_ms(),
                pid: std::process::id(),
                status: MEMORY_RECALL_STATUS_SKIPPED.to_owned(),
                query_chars: u32::try_from(prompt.chars().count()).unwrap_or(u32::MAX),
                hit_count: 0,
                prompt_injected_count: 0,
                top_score_basis_points: 0,
                elapsed_ms: u64::try_from(recall_started.elapsed().as_millis()).unwrap_or(u64::MAX),
                hit_ref_fingerprints: Vec::new(),
                namespace: "memory-scope:unknown".to_owned(),
                budget_tokens: 0,
                budget_used_tokens: 0,
                candidate_count: 0,
                dropped_by_budget: 0,
                compacted_count: 0,
                saved_tokens: 0,
            },
        );
        return skipped("memory orchestrator unavailable");
    };

    let recall_now_ms = now_ms();
    // 本轮附件里的图片先归一化成多模态引用：带图时 embedding 走多模态接口，否则纯文本。
    let image_refs = first_attachment_image_ref(attached_files)
        .into_iter()
        .collect::<Vec<_>>();
    let embed_timeout =
        std::time::Duration::from_millis(1_500).min(provider_stream_idle_timeout(command.timeout));
    let local_tz_min = chrono::Local::now().offset().local_minus_utc() / 60;
    let time_range = axon_memory::parse_temporal_hint(prompt, recall_now_ms as i64, local_tz_min)
        .map(|r| (r.start_ms, r.end_ms));
    let mut scopes = Vec::with_capacity(2);
    if disclosure != axon_domain::DisclosurePolicy::Workspace {
        scopes.push(MemoryHybridScope {
            user_ref: None,
            namespace_ref: MEMORY_GLOBAL_NAMESPACE_REF.to_owned(),
        });
    }
    if disclosure != axon_domain::DisclosurePolicy::Global {
        let workspace_ns = if scope.namespace == MEMORY_GLOBAL_NAMESPACE_REF {
            axon_memory::AXON_HOME_MEMORY_NAMESPACE.to_owned()
        } else {
            scope.namespace.clone()
        };
        scopes.push(MemoryHybridScope {
            user_ref: None,
            namespace_ref: workspace_ns,
        });
    }
    let focused_query = axon_memory::extract_query_focus(prompt);
    let search_prompt = if focused_query.is_empty() {
        prompt
    } else {
        focused_query.as_str()
    };
    let (merged_hits, embedding_status, reason) = orchestrator.search_scopes_with_budget(
        config,
        search_prompt,
        &image_refs,
        MEMORY_HIT_LIMIT,
        recall_now_ms,
        embed_timeout,
        &scopes,
        None,
        time_range,
        None,
    );
    if let Some(performance) = performance {
        performance.record(TurnPerformanceStage::MemoryEmbeddingReady);
    }
    let (hits, budget) =
        super::run_memory_recall_budget::pack_recall_hits(merged_hits, AUTO_RECALL_MAX_TOKENS);
    let scoped_records = hits
        .iter()
        .map(|hit| hit.record.clone())
        .collect::<Vec<_>>();
    let usage_events = recalled_usage_events(&hits, recall_now_ms);
    let _ = record_read_usage_async(orchestrator.clone(), usage_events);
    let mut palace_route_guidance: Vec<String> = Vec::new();
    if let Ok(plib) = orchestrator.personal_library() {
        for r in plib.matched_palace_routes(search_prompt) {
            if palace_route_guidance.len() < 2 {
                palace_route_guidance.push(format!(
                    "palace route [{}]: {}",
                    r.route_id,
                    r.hints.join(" -> ")
                ));
            }
        }
    }
    for sc in &scopes {
        if sc.namespace_ref != MEMORY_GLOBAL_NAMESPACE_REF
            && !sc.namespace_ref.starts_with("personal:")
        {
            for wlib in orchestrator.workspace_libraries_for_namespace(&sc.namespace_ref) {
                for r in wlib.matched_palace_routes(search_prompt) {
                    if palace_route_guidance.len() < 2 {
                        palace_route_guidance.push(format!(
                            "palace route [{}]: {}",
                            r.route_id,
                            r.hints.join(" -> ")
                        ));
                    }
                }
            }
        }
    }
    let status = memory_recall_status(orchestrator.retrieval_mode(), embedding_status);
    let mut event = recall_event(
        status,
        &hits,
        &scope,
        &scoped_records,
        embedding_status,
        reason,
    );
    event.tool_guidance.extend(palace_route_guidance);

    // 认知遥测：只登记形状与计数，不落查询正文与记忆内容；失败只告警。
    crate::runtime_memory_metrics::record_recall(
        config_path,
        crate::runtime_memory_metrics::MemoryRecallSample {
            sampled_at_ms: crate::runtime_memory_metrics::current_ms(),
            pid: std::process::id(),
            status: status.to_owned(),
            query_chars: u32::try_from(prompt.chars().count()).unwrap_or(u32::MAX),
            hit_count: u32::try_from(event.hit_count).unwrap_or(u32::MAX),
            prompt_injected_count: u32::try_from(
                event.trace.iter().filter(|hit| hit.prompt_injected).count(),
            )
            .unwrap_or(u32::MAX),
            top_score_basis_points: event
                .trace
                .iter()
                .map(|hit| hit.score_basis_points)
                .max()
                .unwrap_or(0),
            elapsed_ms: u64::try_from(recall_started.elapsed().as_millis()).unwrap_or(u64::MAX),
            hit_ref_fingerprints: crate::runtime_memory_metrics::limited_refs(&event.hit_refs),
            namespace: event.scope.namespace.clone(),
            budget_tokens: u32::try_from(AUTO_RECALL_MAX_TOKENS).unwrap_or(u32::MAX),
            budget_used_tokens: budget.budget_used_tokens,
            candidate_count: budget.candidate_count,
            dropped_by_budget: budget.dropped_by_budget,
            compacted_count: budget.compacted_count,
            saved_tokens: budget.saved_tokens,
        },
    );

    PreparedMemoryRecall {
        hits,
        event: Some(event),
    }
}

fn memory_recall_status(mode: MemoryRetrievalMode, embedding_status: &'static str) -> &'static str {
    match mode {
        MemoryRetrievalMode::Hybrid if embedding_status == MEMORY_QUERY_EMBEDDING_GENERATED => {
            MEMORY_RECALL_STATUS_HYBRID
        }
        MemoryRetrievalMode::Hybrid | MemoryRetrievalMode::TextFallback => {
            MEMORY_RECALL_STATUS_TEXT_FALLBACK
        }
        MemoryRetrievalMode::CoreFallback => MEMORY_RECALL_STATUS_CORE_FALLBACK,
    }
}

fn skipped(reason: impl Into<String>) -> PreparedMemoryRecall {
    PreparedMemoryRecall {
        hits: Vec::new(),
        event: Some(recall_event(
            MEMORY_RECALL_STATUS_SKIPPED,
            &[],
            &RunMemoryScopeEvent {
                namespace: "memory-scope:unknown".to_owned(),
                repo: None,
                branch: None,
            },
            &[],
            MEMORY_QUERY_EMBEDDING_DISABLED,
            Some(reason.into()),
        )),
    }
}

fn recall_event(
    status: &'static str,
    hits: &[MemoryHybridHit],
    scope: &RunMemoryScopeEvent,
    persisted: &[MemoryCardRecord],
    embedding_status: &'static str,
    reason: Option<String>,
) -> RunMemoryRecallEvent {
    let hit_memory_ids = hits
        .iter()
        .map(|hit| hit.record.record.id.0)
        .collect::<Vec<_>>();
    let hit_ref_pairs = hits
        .iter()
        .filter_map(|hit| hit_ref(hit).map(|value| (hit.record.record.id.0, value)))
        .collect::<Vec<_>>();
    let hit_refs = hit_ref_pairs
        .iter()
        .map(|(_, hit_ref)| hit_ref.clone())
        .collect::<Vec<_>>();
    let memory_turn_hits = MemoryTurnContext::from_injected_hits("cli_run", hits).injected_hits;
    let hit_summaries = hits
        .iter()
        .filter_map(|hit| {
            let content_ref = hit_ref(hit)?;
            let summary = hit
                .record
                .record
                .source_trace
                .as_ref()
                .map(|t| t.summary.trim().to_owned())
                .unwrap_or_default();
            Some((content_ref, summary))
        })
        .collect::<Vec<_>>();
    let debugging_experience_hit_count =
        origin_hit_count(hits, axon_domain::MemorySourceOrigin::DebuggingExperience);
    let trace = recall_trace(hits, scope, persisted);
    RunMemoryRecallEvent {
        status,
        hit_count: hits.len(),
        hit_memory_ids,
        hit_ref_pairs,
        memory_turn_hits,
        hit_summaries,
        hit_refs,
        scope: scope.clone(),
        trace,
        debugging_experience_hit_count,
        procedural_review_hit_count: procedural_review_hit_count(hits),
        embedding_status,
        reason,
        tool_guidance: tool_guidance(hits),
        remote_payload_allowed: false,
        prompt_text_persisted: false,
        raw_payload_persisted: false,
    }
}

#[cfg(test)]
fn merge_scoped_hits(
    global_hits: Vec<MemoryHybridHit>,
    workspace_hits: Vec<MemoryHybridHit>,
) -> Vec<MemoryHybridHit> {
    let mut by_id = BTreeMap::new();
    for hit in global_hits.into_iter().chain(workspace_hits) {
        by_id.entry(hit.record.record.id).or_insert(hit);
    }
    let mut hits = by_id.into_values().collect::<Vec<_>>();
    hits.sort_by(|left, right| {
        right
            .score_basis_points
            .cmp(&left.score_basis_points)
            .then_with(|| left.record.record.id.0.cmp(&right.record.record.id.0))
    });
    hits.truncate(MEMORY_HIT_LIMIT);
    hits
}

fn recall_trace(
    hits: &[MemoryHybridHit],
    scope: &RunMemoryScopeEvent,
    persisted: &[MemoryCardRecord],
) -> Vec<RunMemoryRecallTraceEvent> {
    let records = persisted_by_id(persisted);
    hits.iter()
        .filter_map(|hit| {
            let content_ref = hit_ref(hit)?;
            let scope_match = records
                .get(&hit.record.record.id.0)
                .map_or("unscoped", |record| scope_match(scope, record));
            let tool_guidance_applied = hit
                .record
                .record
                .source_trace
                .as_ref()
                .and_then(|trace| agent_model_memory_guidance_for_origin(trace.origin))
                .is_some();
            Some(RunMemoryRecallTraceEvent {
                content_ref,
                score_basis_points: hit.score_basis_points,
                scope_match,
                prompt_injected: true,
                tool_guidance_applied,
            })
        })
        .collect()
}

fn persisted_by_id(records: &[MemoryCardRecord]) -> BTreeMap<u64, &MemoryCardRecord> {
    records
        .iter()
        .map(|record| (record.record.id.0, record))
        .collect()
}

fn scope_match(scope: &RunMemoryScopeEvent, record: &MemoryCardRecord) -> &'static str {
    let is_personal = record.scope == "personal"
        || axon_memory::is_personal_kind(record.memory_kind)
        || record
            .namespace_ref
            .as_deref()
            .is_some_and(|ns| ns == MEMORY_GLOBAL_NAMESPACE_REF || ns.starts_with("personal:"));
    if is_personal {
        "global"
    } else if record.repo_ref.as_ref() == scope.repo.as_ref() && scope.repo.is_some() {
        "same_repo"
    } else if record.namespace_ref.as_ref() == Some(&scope.namespace) {
        "same_workspace"
    } else if record.repo_ref.is_some() || record.namespace_ref.is_some() {
        "scope_mismatch"
    } else {
        "unscoped"
    }
}

fn hit_ref(hit: &MemoryHybridHit) -> Option<String> {
    hit.record
        .record
        .content_ref
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn origin_hit_count(hits: &[MemoryHybridHit], origin: axon_domain::MemorySourceOrigin) -> usize {
    hits.iter()
        .filter(|hit| {
            hit.record
                .record
                .source_trace
                .as_ref()
                .is_some_and(|trace| trace.origin == origin)
        })
        .count()
}

fn procedural_review_hit_count(hits: &[MemoryHybridHit]) -> usize {
    hits.iter()
        .filter(|hit| {
            hit.record
                .record
                .source_trace
                .as_ref()
                .is_some_and(|trace| {
                    trace.origin == axon_domain::MemorySourceOrigin::AgentProcedure
                })
                && hit.record.importance_basis_points < 6_000
        })
        .count()
}

fn tool_guidance(hits: &[MemoryHybridHit]) -> Vec<String> {
    agent_model_memory_guidance_projection(hits).tool_guidance
}

pub(super) fn memory_scope(
    config_path: &Path,
    cwd: &Path,
    snapshot: Option<&WorkspaceSnapshot>,
) -> RunMemoryScopeEvent {
    let Some(snapshot) = snapshot else {
        // Home 树内没有可注册的普通 Workspace：与写入侧同源，落固定的主目录桶。
        return RunMemoryScopeEvent {
            namespace: super::run_workspace_identity::memory_namespace_for(config_path, cwd)
                .unwrap_or_else(|| MEMORY_GLOBAL_NAMESPACE_REF.to_owned()),
            repo: None,
            branch: None,
        };
    };
    let branch_ref = snapshot
        .git
        .branch
        .as_ref()
        .map(|branch| sha256_tagged_ref("branch", branch.as_bytes()));
    let repo = snapshot.git.remote.clone().or_else(|| {
        (snapshot.git.remote_state == WorkspaceSnapshotFieldState::Absent
            && snapshot.git.dirty_state == WorkspaceSnapshotFieldState::Collected)
            .then(|| snapshot.workspace_root.to_string_lossy().replace('\\', "/"))
    });
    let repo_ref = repo.map(|repo| sha256_tagged_ref("repo", repo.as_bytes()));
    RunMemoryScopeEvent {
        namespace: super::run_workspace_identity::memory_namespace_for(config_path, cwd)
            .unwrap_or_else(|| snapshot.workspace.memory_namespace.clone()),
        repo: repo_ref,
        branch: branch_ref,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_domain::MemoryKind;

    #[test]
    fn scoped_hit_merge_is_bounded_independently_from_context_window() {
        let hits = (0..MEMORY_HIT_LIMIT + 1)
            .map(|index| test_hit(u64::try_from(index + 1).expect("测试 ID 不溢出")))
            .collect::<Vec<_>>();

        let merged = merge_scoped_hits(hits, Vec::new());

        assert_eq!(merged.len(), MEMORY_HIT_LIMIT);
    }

    #[test]
    fn home_scope_resolves_to_the_axon_home_bucket() {
        let root = axon_test_support::test_temp_dir();
        let home = root.path().join("home");
        let cwd = home.join("data");
        std::fs::create_dir_all(&cwd).expect("创建 Home 子目录");
        let config_path = home.join("config.toml");

        let scope = memory_scope(&config_path, &cwd, None);

        assert_eq!(
            scope.namespace,
            axon_memory::AXON_HOME_MEMORY_NAMESPACE,
            "Home 内的召回必须与写入侧指向同一个主目录桶"
        );
        assert_eq!(scope.repo, None);
        assert_eq!(scope.branch, None);
    }

    #[test]
    fn workspace_snapshot_preserves_memory_scope_hash_inputs() {
        let root = axon_test_support::test_temp_dir();
        let axon_home = root.path().join("axon-home");
        std::fs::create_dir_all(&axon_home).expect("创建 Axon 主目录");
        let config_path = axon_home.join("config.toml");
        let repo = root.path().join("repo");
        let nested = repo.join("nested");
        std::fs::create_dir_all(&nested).expect("创建嵌套目录");
        run_git(&repo, &["init", "-q"]);
        run_git(
            &repo,
            &["remote", "add", "origin", "https://example.test/axon.git"],
        );
        let snapshot = axon_session::WorkspaceResolver
            .resolve_snapshot(&nested, 1)
            .expect("解析 Workspace 快照");
        let branch = snapshot.git.branch.as_deref().expect("应解析当前分支");

        let scope = memory_scope(&config_path, &nested, Some(&snapshot));
        let branch_ref = sha256_tagged_ref("branch", branch.as_bytes());
        let axon_root = axon_memory::resolve_memory_axon_root(&config_path).unwrap();
        let write_scope =
            axon_memory::memory_scope_refs_in_axon_root(&snapshot.requested_cwd, &axon_root);

        assert_eq!(
            scope.namespace, write_scope.namespace_ref,
            "召回与写入必须落在同一个 Memory namespace"
        );
        assert_eq!(scope.branch.as_deref(), Some(branch_ref.as_str()));
        assert_eq!(
            scope.repo,
            Some(sha256_tagged_ref("repo", b"https://example.test/axon.git"))
        );
    }

    #[test]
    fn workspace_without_remote_keeps_git_root_repo_fallback() {
        let root = axon_test_support::test_temp_dir();
        let axon_home = root.path().join("axon-home");
        std::fs::create_dir_all(&axon_home).expect("创建 Axon 主目录");
        let config_path = axon_home.join("config.toml");
        run_git(root.path(), &["init", "-q"]);
        let snapshot = axon_session::WorkspaceResolver
            .resolve_snapshot(root.path(), 1)
            .expect("解析 Workspace 快照");
        let repo = snapshot.workspace_root.to_string_lossy().replace('\\', "/");

        let scope = memory_scope(&config_path, root.path(), Some(&snapshot));

        assert_eq!(scope.repo, Some(sha256_tagged_ref("repo", repo.as_bytes())));
    }

    #[test]
    fn scope_match_treats_personal_cards_as_global_and_foreign_workspace_as_mismatch() {
        let workspace_scope = RunMemoryScopeEvent {
            namespace: "workspace:current".to_owned(),
            repo: None,
            branch: None,
        };
        let mut personal = MemoryCardRecord::fixture(
            10,
            Some("memory-ref:p10"),
            axon_domain::MemorySourceOrigin::AgentUserContext,
            "",
        );
        personal.memory_kind = MemoryKind::Preference;
        personal.scope = "personal";
        personal.user_ref = Some("owner_x".to_owned());
        personal.namespace_ref = Some("personal:owner_x".to_owned());
        assert_eq!(scope_match(&workspace_scope, &personal), "global");

        let mut profile = personal.clone();
        profile.memory_kind = MemoryKind::Profile;
        assert_eq!(scope_match(&workspace_scope, &profile), "global");

        let mut foreign = MemoryCardRecord::fixture(
            11,
            Some("memory-ref:w11"),
            axon_domain::MemorySourceOrigin::AgentKnowledge,
            "",
        );
        foreign.memory_kind = MemoryKind::Knowledge;
        foreign.scope = "workspace";
        foreign.namespace_ref = Some("workspace:other".to_owned());
        assert_eq!(scope_match(&workspace_scope, &foreign), "scope_mismatch");
    }

    fn run_git(cwd: &Path, args: &[&str]) {
        let status = axon_process::non_interactive_command("git")
            .args(args)
            .current_dir(cwd)
            .status()
            .expect("Git 命令可执行");
        assert!(status.success(), "Git fixture 命令失败：{args:?}");
    }

    fn test_hit(memory_id: u64) -> MemoryHybridHit {
        let mut record = MemoryCardRecord::fixture(
            memory_id,
            Some(&format!("memory-ref:test-{memory_id}")),
            axon_domain::MemorySourceOrigin::AgentKnowledge,
            "",
        );
        record.memory_kind = MemoryKind::Knowledge;
        record.namespace_ref = Some(MEMORY_GLOBAL_NAMESPACE_REF.to_owned());
        record.confidence_basis_points = 9_000;
        record.importance_basis_points = 8_000;
        record.created_at_ms = memory_id;
        record.updated_at_ms = memory_id;
        record.last_active_at_ms = memory_id;
        MemoryHybridHit {
            record,
            score_basis_points: 1,
            text_score: None,
            vector_distance: None,
            text_rank: None,
            vector_rank: None,
            explain: axon_memory::MemoryHybridExplain {
                text_component_basis_points: 0,
                vector_component_basis_points: 0,
                governance_component_basis_points: 1,
                weights: "test",
            },
        }
    }
}
