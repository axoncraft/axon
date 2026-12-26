//! 记忆管理 HTTP Gateway 适配器（Markdown 卡片权威源 + 内存表索引）。
//!
//! 所有路由直接读写 `MemoryHub` 管理的卡片库：列表、统计、详情与 scope 面只读内存快照，
//! 写路径走 `MemoryToolDispatcher::write_canonical_on_hub` 落到本适配器绑定的 `axon_root`。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axon_agent_runtime::{
    CanonicalMemoryWriteInput, CanonicalWriteExtras, MemoryToolDispatcher, MemoryToolScope,
};
use axon_config::ConfigLoader;
use axon_daemon::{GatewayHttpResponse, GatewayHttpRouteHandler};
use axon_domain::{MemoryId, MemoryKind};
use axon_memory::{MemoryCardRecord, MemoryHub};
use serde_json::{Value, json};

use crate::memory_http_scope::{
    MemoryScopeError, is_personal_kind, owner_id_for_root, scope_for_request,
};

#[path = "memory_http_adapter_row.rs"]
mod memory_http_adapter_row;
use memory_http_adapter_row::{MemoryWriteItem, parse_write_body};
#[path = "memory_http_adapter_governance.rs"]
mod governance;

const MEMORY_PATH: &str = "/api/v1/memory";
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 100;
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const SEARCH_EMBEDDING_TIMEOUT: Duration = Duration::from_millis(1_500);
const MANAGEMENT_CONVERSATION_ID: &str = "desktop-memory-management";

#[path = "memory_http_adapter_read.rs"]
mod read;

/// 记忆管理 Gateway 适配器。
pub struct MemoryHttpAdapter {
    axon_root: PathBuf,
    config_path: PathBuf,
}

impl MemoryHttpAdapter {
    /// 构造适配器。
    #[must_use]
    pub fn new(axon_root: impl Into<PathBuf>, config_path: impl Into<PathBuf>) -> Self {
        Self {
            axon_root: axon_root.into(),
            config_path: config_path.into(),
        }
    }

    pub(super) fn hub(&self) -> Result<Arc<MemoryHub>, MemoryHttpError> {
        let loaded = ConfigLoader::load_from_path(&self.config_path)
            .map_err(|error| MemoryHttpError::internal(format!("加载 Axon 配置失败：{error}")))?;
        let dimension = axon_memory::memory_embedding_dimension(&loaded.config);
        let fingerprint = if loaded.config.memory.embedding.enabled {
            format!(
                "{}:{}",
                loaded.config.memory.embedding.model.trim(),
                dimension
            )
        } else {
            "disabled".to_owned()
        };
        let hub = MemoryHub::shared_for_axon_root(
            self.axon_root.clone(),
            loaded.config.memory.embedding.enabled,
            dimension,
            fingerprint,
        );
        hub.set_config_path(&self.config_path);
        crate::daemon_memory_maintenance::register_known_workspaces(&hub);
        Ok(hub)
    }

    fn owner(&self) -> Result<String, MemoryHttpError> {
        owner_id_for_root(&self.axon_root).map_err(MemoryHttpError::from_scope)
    }

    pub(super) fn ensure_card_visible(
        &self,
        memory_id: MemoryId,
    ) -> Result<MemoryCardRecord, MemoryHttpError> {
        let hub = self.hub()?;
        let (_, record) = hub
            .find_card_anywhere(memory_id.0, now_ms())
            .ok_or_else(|| MemoryHttpError::not_found("未找到 Memory 记录"))?;
        let owner = self.owner()?;
        if record.user_ref.as_deref().is_none_or(|u| u == owner) {
            return Ok(record);
        }
        Err(MemoryHttpError::not_found("Memory 不属于当前作用域"))
    }

    fn consolidate(&self) -> Result<Value, MemoryHttpError> {
        let hub = self.hub()?;
        let maintenance = hub
            .run_background_maintenance_report(now_ms())
            .map_err(|error| MemoryHttpError::internal(error.to_string()))?;
        let sidecars_compacted = hub.compact_all_libraries_force();
        let embeddings_queued = hub.backfill_pending_embeddings(&self.config_path);
        let index_generation = hub
            .personal_library()
            .ok()
            .and_then(|lib| lib.current_generation_id());
        Ok(json!({
            "status": "memory_consolidated",
            "trashCleaned": maintenance.trash_cleaned,
            "autoArchived": maintenance.auto_archived,
            "autoMergedClusters": maintenance.auto_merged_clusters,
            "autoMergedCards": maintenance.auto_merged_cards,
            "graphLinksAdded": maintenance.graph_links_added,
            "graphLinksRepointed": maintenance.graph_links_repointed,
            "graphDanglingPruned": maintenance.graph_dangling_pruned,
            "coactivationPromoted": maintenance.coactivation_promoted,
            "sidecarsCompacted": sidecars_compacted,
            "embeddingsQueued": embeddings_queued,
            "indexGeneration": index_generation,
        }))
    }

    fn doctor(&self) -> Result<Value, MemoryHttpError> {
        let hub = self.hub()?;
        let diagnostics = hub.all_diagnostics();
        let (sidecars_checked, sidecars_broken) = hub.verify_sidecars();
        Ok(json!({
            "status": if diagnostics.is_empty() && sidecars_broken == 0 { "memory_doctor_ready" } else { "memory_doctor_has_diagnostics" },
            "diagnosticsCount": diagnostics.len(),
            "diagnostics": diagnostics.iter().map(|d| json!({
                "relativePath": d.relative_path,
                "message": d.message,
            })).collect::<Vec<_>>(),
            "sidecarsChecked": sidecars_checked,
            "sidecarsBroken": sidecars_broken,
        }))
    }

    fn write(
        &self,
        body: &[u8],
        route_supersedes: Vec<MemoryId>,
    ) -> Result<Value, MemoryHttpError> {
        let items = parse_write_body(body).map_err(MemoryHttpError::from_parse)?;
        if items.is_empty() {
            return Err(MemoryHttpError::bad_request("Memory 写入请求为空"));
        }
        let loaded = ConfigLoader::load_from_path(&self.config_path)
            .map_err(|error| MemoryHttpError::internal(format!("加载 Axon 配置失败：{error}")))?;
        // 整批先预检：任何一条非法都不落盘，杜绝半批写入。
        let mut planned = Vec::with_capacity(items.len());
        for item in &items {
            planned.push(self.plan_write(item, &route_supersedes)?);
        }
        let hub = self.hub()?;
        let dispatcher = MemoryToolDispatcher::new(WRITE_TIMEOUT);
        let mut reports = Vec::with_capacity(planned.len());
        for (item, (kind, scope, targets, cwd_hint)) in items.iter().zip(planned) {
            let now = now_ms();
            let extras = CanonicalWriteExtras {
                title: item.title.clone(),
                trigger_cue: item.trigger_cue.clone(),
                anti_pattern: item.anti_pattern.clone(),
                tags: &item.tags,
                body: item.body.clone(),
                revise_in_place: item.revise_in_place,
                confidence_bp: None,
                palace_anchor: item.palace_anchor,
                palace_loci: &item.palace_loci,
                modality: item.modality.clone(),
                depends_on: &item.depends_on,
                caused_by: &item.caused_by,
                derived_from: &item.derived_from,
                context_uris: &[],
                auto_reinforce_on_duplicate: false,
            };
            let report = dispatcher
                .write_canonical_on_hub(
                    &hub,
                    CanonicalMemoryWriteInput {
                        config_path: &self.config_path,
                        config: &loaded.config,
                        scope: &scope,
                        conversation_id: MANAGEMENT_CONVERSATION_ID,
                        turn_id: &format!("memory-{now}"),
                        kind: kind.as_str(),
                        summary: &item.summary,
                        evidence: &item.evidence,
                        supersedes_memory_ids: targets,
                        now_ms: now,
                    },
                    &cwd_hint,
                    &extras,
                )
                .map_err(|error| {
                    MemoryHttpError::bad_request(format!("Memory 写入失败：{error}"))
                })?;
            if item.revise_in_place
                && item.supersedes_memory_ids.is_empty()
                && route_supersedes.is_empty()
            {
                return Err(MemoryHttpError::bad_request("原地修订必须提供目标记忆 ID"));
            }
            let mut item_report = json!({
                "memoryKind": kind.as_str(),
                "memoryId": report.memory_id.map(|id| id.0.to_string()),
                "uri": report.uri,
                "cardPath": report.card_path,
                "mergedExisting": report.merged_existing,
                "embeddingStatus": report.embedding_status,
                "reviseInPlace": item.revise_in_place,
            });
            if let Some(similar) = &report.similar_existing
                && let Some(obj) = item_report.as_object_mut()
            {
                obj.insert(
                    "similarExisting".to_owned(),
                    json!({
                        "memoryId": similar.card_id.to_string(),
                        "uri": similar.uri,
                        "summary": similar.summary,
                        "similarityBasisPoints": similar.similarity_bp,
                    }),
                );
            }
            reports.push(item_report);
        }
        Ok(json!({
            "status": "memory_written",
            "records": reports,
        }))
    }

    fn update(&self, id: &str, body: &[u8]) -> Result<Value, MemoryHttpError> {
        let memory_id = parse_memory_id(id)?;
        self.ensure_card_visible(memory_id)?;
        // URL 指定目标卡片：默认修订语义由 body 的 `mode` / `reviseInPlace` 显式决定。
        let mut value: serde_json::Value = serde_json::from_slice(body).map_err(|error| {
            MemoryHttpError::bad_request(format!("Memory 更新请求不是合法 JSON：{error}"))
        })?;
        if let Some(obj) = value.as_object_mut() {
            let mode_revise = obj.get("mode").and_then(|v| v.as_str()) == Some("revise");
            let explicit_revise = obj
                .get("reviseInPlace")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            obj.remove("mode");
            if mode_revise || explicit_revise {
                obj.insert("reviseInPlace".to_owned(), Value::Bool(true));
            } else {
                obj.insert("reviseInPlace".to_owned(), Value::Bool(false));
            }
        }
        let patched_body = serde_json::to_vec(&value)
            .map_err(|error| MemoryHttpError::internal(format!("序列化更新请求失败：{error}")))?;
        self.write(&patched_body, vec![memory_id])
    }

    fn plan_write(
        &self,
        item: &MemoryWriteItem,
        route_supersedes: &[MemoryId],
    ) -> Result<(MemoryKind, MemoryToolScope, Vec<MemoryId>, PathBuf), MemoryHttpError> {
        let kind = MemoryKind::from_code(item.memory_kind.trim())
            .ok_or_else(|| MemoryHttpError::bad_request("memoryKind 无效"))?;
        if item.summary.trim().is_empty() || item.evidence.trim().is_empty() {
            return Err(MemoryHttpError::bad_request("summary 与 evidence 不能为空"));
        }
        let mut targets = route_supersedes.to_vec();
        for raw in &item.supersedes_memory_ids {
            targets.push(parse_memory_id(raw)?);
        }
        targets.dedup();
        if item.revise_in_place && targets.is_empty() {
            return Err(MemoryHttpError::bad_request(
                "原地修订（reviseInPlace=true）必须提供目标 memoryId",
            ));
        }
        let mut inherited: Option<(MemoryToolScope, PathBuf)> = None;
        for target in &targets {
            let record = self.ensure_card_visible(*target)?;
            if record.memory_kind != kind {
                return Err(MemoryHttpError::bad_request(
                    "替代记录的类型必须与被替代记录一致",
                ));
            }
            if inherited.is_none() {
                inherited = Some(self.scope_of_record(&record)?);
            }
        }
        let (scope, cwd_hint) = match inherited {
            Some(pair) => pair,
            None => {
                if is_personal_kind(kind) {
                    let scope = scope_for_request(
                        &self.axon_root,
                        &self.config_path,
                        kind,
                        item.workspace_path.as_deref(),
                    )
                    .map_err(MemoryHttpError::from_scope)?;
                    (scope, self.axon_root.clone())
                } else {
                    let ws_path = item.workspace_path.as_deref().unwrap_or("").trim();
                    if ws_path.is_empty() {
                        return Err(MemoryHttpError::bad_request(
                            "仓库记忆必须提供文件夹目录（workspacePath）",
                        ));
                    }
                    let scope =
                        scope_for_request(&self.axon_root, &self.config_path, kind, Some(ws_path))
                            .map_err(MemoryHttpError::from_scope)?;
                    (scope, PathBuf::from(ws_path))
                }
            }
        };
        Ok((kind, scope, targets, cwd_hint))
    }

    fn scope_of_record(
        &self,
        record: &MemoryCardRecord,
    ) -> Result<(MemoryToolScope, PathBuf), MemoryHttpError> {
        if record.scope == "personal" || is_personal_kind(record.memory_kind) {
            return Ok((
                MemoryToolScope::Personal {
                    owner_id: crate::runtime_principal_context::load_or_provision_owner_id(
                        &self.axon_root,
                    )
                    .map_err(MemoryHttpError::internal)?,
                },
                self.axon_root.clone(),
            ));
        }
        let cwd = record
            .workspace_root
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| self.axon_root.clone());
        let scope = if cwd.join("cards").exists() || cwd.exists() {
            crate::memory_http_scope::workspace_scope_for_root(
                &self.axon_root,
                &cwd.to_string_lossy(),
            )
            .unwrap_or_else(|_| MemoryToolScope::Workspace {
                scope: axon_memory::MemoryWriteScope {
                    namespace_ref: record.namespace_ref.clone().unwrap_or_default(),
                    repo_ref: None,
                    user_ref: None,
                },
            })
        } else {
            MemoryToolScope::Workspace {
                scope: axon_memory::MemoryWriteScope {
                    namespace_ref: record.namespace_ref.clone().unwrap_or_default(),
                    repo_ref: None,
                    user_ref: None,
                },
            }
        };
        Ok((scope, cwd))
    }
}

impl GatewayHttpRouteHandler for MemoryHttpAdapter {
    fn handle_request(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        body: &[u8],
    ) -> Option<GatewayHttpResponse> {
        let suffix = path.strip_prefix(MEMORY_PATH)?;
        let parts = suffix
            .trim_matches('/')
            .split('/')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        let result = match (method, parts.as_slice()) {
            ("GET", []) => self.list(query),
            ("GET", ["stats"]) => self.stats(query),
            ("GET", ["scopes"]) => self.scopes(),
            ("GET", ["doctor"]) => self.doctor(),
            ("GET", [id]) => self.get(id),
            ("POST", []) => self.write(body, Vec::new()),
            ("POST", ["consolidate"]) => self.consolidate(),
            ("POST", [id]) => self.update(id, body),
            ("POST", [id, "forget"]) => self.forget(id),
            ("POST", [id, "archive"]) => self.archive(id),
            ("POST", [id, "unarchive"]) => self.unarchive(id),
            ("DELETE", [id]) => self.remove(id),
            _ => return None,
        };
        Some(match result {
            Ok(payload) => GatewayHttpResponse::json(200, &payload),
            Err(error) => {
                GatewayHttpResponse::json(error.status, &json!({ "error": error.message }))
            }
        })
    }
}

#[path = "memory_http_scope_params.rs"]
mod scope_params;
pub(crate) use scope_params::MemoryHttpError;
use scope_params::{now_ms, parse_memory_id};

#[cfg(test)]
#[path = "memory_http_adapter_tests.rs"]
mod tests;
