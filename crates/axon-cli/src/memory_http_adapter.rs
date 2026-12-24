//! 记忆管理 HTTP Gateway 适配器（Markdown 卡片权威源 + 内存表索引）。
//!
//! 所有路由直接读写 `MemoryHub` 管理的卡片库：列表、统计、详情与 scope 面只读内存快照，
//! 写路径走 `MemoryToolDispatcher::write_canonical_on_hub` 落到本适配器绑定的 `axon_root`。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axon_agent_runtime::{
    CanonicalMemoryWriteInput, CanonicalWriteExtras, MemoryToolDispatcher, MemoryToolScope,
};
use axon_config::ConfigLoader;
use axon_daemon::{GatewayHttpResponse, GatewayHttpRouteHandler};
use axon_domain::{MemoryId, MemoryKind};
use axon_memory::{
    MemoryArchiveStatus, MemoryCardRecord, MemoryHub, MemoryTimelineCursor, MemoryVisibility,
};
use serde_json::{Value, json};

use crate::memory_http_scope::{
    MemoryScopeError, is_personal_kind, owner_id_for_root, scope_for_request, workspace_labels,
};

#[path = "memory_http_adapter_row.rs"]
mod memory_http_adapter_row;
use memory_http_adapter_row::{MemoryWriteItem, memory_view, mini_card_json, parse_write_body};
#[path = "memory_http_adapter_governance.rs"]
mod governance;

const MEMORY_PATH: &str = "/api/v1/memory";
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 100;
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const MANAGEMENT_CONVERSATION_ID: &str = "desktop-memory-management";

static HUBS_BY_ROOT: LazyLock<Mutex<HashMap<PathBuf, Arc<MemoryHub>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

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
        let mut guard = HUBS_BY_ROOT
            .lock()
            .map_err(|_| MemoryHttpError::internal("memory hub lock poisoned"))?;
        if let Some(existing) = guard.get(&self.axon_root) {
            return Ok(Arc::clone(existing));
        }
        let loaded = ConfigLoader::load_from_path(&self.config_path)
            .map_err(|error| MemoryHttpError::internal(format!("加载 Axon 配置失败：{error}")))?;
        let dimension = if loaded.config.memory.embedding.enabled {
            loaded.config.memory.embedding.dimension
        } else {
            axon_memory::MEMORY_CONFIG_DEFAULT_EMBEDDING_DIMENSION
        };
        let hub = MemoryHub::for_axon_root(
            self.axon_root.clone(),
            loaded.config.memory.embedding.enabled,
            dimension,
        );
        guard.insert(self.axon_root.clone(), Arc::clone(&hub));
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

    fn list(&self, query: Option<&str>) -> Result<Value, MemoryHttpError> {
        let kind = match query_value(query, "memoryKind").or_else(|| query_value(query, "kind")) {
            None => None,
            Some(raw) if raw.trim().is_empty() || raw.trim().eq_ignore_ascii_case("all") => None,
            Some(raw) => Some(MemoryKind::from_code(raw.trim()).ok_or_else(|| {
                MemoryHttpError::bad_request("memoryKind 必须是五种稳定类型之一或 all")
            })?),
        };
        let status = parse_status(query)?;
        let limit = query_value(query, "limit")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(DEFAULT_LIMIT)
            .clamp(1, MAX_LIMIT);
        let cursor = parse_cursor(query)?;
        let choice = parse_scope_choice(query)?;
        let owner = self.owner()?;
        let q = query_value(query, "q").filter(|value| !value.trim().is_empty());
        let hub = self.hub()?;
        if let Some(query_text) = q.as_deref() {
            return self.search_list(&hub, &owner, kind, status, &choice, limit, query_text);
        }
        let records = self.hub()?.list_timeline(
            kind,
            status,
            choice.namespace_ref(),
            choice.visibility(&owner),
            cursor,
            limit,
            q.as_deref(),
        );
        let next_cursor = if records.len() == limit {
            records.last().map(|record| {
                json!({
                    "updatedAtMs": record.updated_at_ms,
                    "memoryId": record.record.id.0.to_string(),
                })
            })
        } else {
            None
        };
        Ok(json!({
            "status": "memory_ready",
            "memoryKind": kind.map_or("all", |k| k.as_str()),
            "archiveStatus": status.code(),
            "scope": choice.code(),
            "namespaceRef": choice.namespace_ref(),
            "limit": limit,
            "records": records.iter().map(|record| memory_view(record, false)).collect::<Vec<_>>(),
            "nextCursor": next_cursor,
            "needsRepair": false,
        }))
    }

    fn search_list(
        &self,
        hub: &Arc<MemoryHub>,
        owner: &str,
        kind: Option<MemoryKind>,
        status: MemoryArchiveStatus,
        choice: &ScopeChoice,
        limit: usize,
        query_text: &str,
    ) -> Result<Value, MemoryHttpError> {
        let scopes = choice.search_scopes(self, owner);
        let loaded = ConfigLoader::load_from_path(&self.config_path)
            .map_err(|error| MemoryHttpError::internal(format!("加载 Axon 配置失败：{error}")))?;
        let (hits, embedding_status, embedding_reason) = hub.search_scopes(
            &loaded.config,
            query_text,
            &[],
            limit.max(50),
            now_ms(),
            WRITE_TIMEOUT,
            &scopes,
            kind.map(|k| vec![k]),
            None,
        );
        let visibility = choice.visibility(owner);
        let mut rows: Vec<Value> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for hit in &hits {
            if !seen.insert(hit.record.record.id.0) {
                continue;
            }
            if let Some(target_kind) = kind
                && hit.record.memory_kind != target_kind
            {
                continue;
            }
            let archived = hit.record.archived_at_ms.is_some() || hit.record.superseded;
            match status {
                MemoryArchiveStatus::Active if archived => continue,
                MemoryArchiveStatus::Archived if !archived => continue,
                _ => {}
            }
            let rec = &hit.record;
            let vis_ok = match visibility {
                MemoryVisibility::All => true,
                MemoryVisibility::Workspace => rec.scope == "workspace",
                MemoryVisibility::Personal(o) => {
                    rec.scope == "personal" && (rec.user_ref.as_deref() == Some(o) || rec.user_ref.is_none())
                }
                MemoryVisibility::OwnerScoped(o) => {
                    rec.scope == "workspace" || rec.user_ref.as_deref() == Some(o) || rec.user_ref.is_none()
                }
            };
            if !vis_ok {
                continue;
            }
            let mut row = memory_view(rec, false);
            if let Some(map) = row.as_object_mut() {
                map.insert(
                    "matchSource".to_owned(),
                    Value::String(match (hit.text_rank.is_some(), hit.vector_rank.is_some()) {
                        (true, true) => "both",
                        (true, false) => "lexical",
                        (false, true) => "vector",
                        (false, false) => "lexical",
                    }.to_owned()),
                );
                map.insert(
                    "scoreBasisPoints".to_owned(),
                    Value::from(u64::from(hit.score_basis_points)),
                );
                map.insert(
                    "embeddingStatus".to_owned(),
                    Value::String(embedding_status.to_owned()),
                );
            }
            rows.push(row);
            if rows.len() >= limit {
                break;
            }
        }
        Ok(json!({
            "status": "memory_ready",
            "memoryKind": kind.map_or("all", |k| k.as_str()),
            "archiveStatus": status.code(),
            "scope": choice.code(),
            "namespaceRef": choice.namespace_ref(),
            "limit": limit,
            "records": rows,
            "nextCursor": Value::Null,
            "embeddingStatus": embedding_status,
            "embeddingReason": embedding_reason,
            "needsRepair": false,
        }))
    }

    fn stats(&self, query: Option<&str>) -> Result<Value, MemoryHttpError> {
        let status = parse_status(query)?;
        let choice = parse_scope_choice(query)?;
        let owner = self.owner()?;
        let hub = self.hub()?;
        let vis = choice.visibility(&owner);
        let ns = choice.namespace_ref();
        let summary = hub.aggregate_summary(status, ns, vis);
        let kinds = [
            MemoryKind::Profile,
            MemoryKind::Preference,
            MemoryKind::Experience,
            MemoryKind::Knowledge,
            MemoryKind::Procedure,
        ];
        let counts: Vec<Value> = kinds
            .into_iter()
            .map(|k| {
                let count = hub
                    .list_timeline(Some(k), status, ns, vis, None, 100_000, None)
                    .len();
                json!({ "memoryKind": k.as_str(), "count": count })
            })
            .collect();
        Ok(json!({
            "status": "memory_ready",
            "archiveStatus": status.code(),
            "scope": choice.code(),
            "namespaceRef": ns,
            "totalRecords": summary.total,
            "activeRecords": summary.active,
            "archivedRecords": summary.archived,
            "supersededRecords": summary.superseded,
            "memoryKindCounts": counts,
            "needsRepair": false,
        }))
    }

    fn scopes(&self) -> Result<Value, MemoryHttpError> {
        let owner = self.owner()?;
        let hub = self.hub()?;
        let labels = workspace_labels(&self.axon_root);
        let facets = hub.scope_facets(&owner);
        let mut out: Vec<Value> = Vec::new();
        let mut has_personal = false;
        for facet in facets {
            if facet.scope_kind == "personal" {
                has_personal = true;
                out.push(json!({
                    "scope": "personal",
                    "scopeKind": "personal",
                    "namespaceRef": facet.namespace_ref,
                    "label": "个人记忆（画像与偏好）",
                    "recordCount": facet.record_count,
                }));
            } else {
                let label = labels
                    .get(&facet.namespace_ref)
                    .cloned()
                    .or_else(|| {
                        axon_memory::registered_workspace_location_for_namespace(
                            &facet.namespace_ref,
                        )
                        .and_then(|loc| loc.workspace_root)
                        .map(|root| {
                            let name = root
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            format!("{name}（{}）", root.display())
                        })
                    })
                    .unwrap_or_else(|| facet.namespace_ref.clone());
                out.push(json!({
                    "scope": facet.namespace_ref,
                    "scopeKind": "workspace",
                    "namespaceRef": facet.namespace_ref,
                    "label": label,
                    "recordCount": facet.record_count,
                }));
            }
        }
        if !has_personal {
            out.insert(
                0,
                json!({
                    "scope": "personal",
                    "scopeKind": "personal",
                    "namespaceRef": format!("personal:{owner}"),
                    "label": "个人记忆（画像与偏好）",
                    "recordCount": 0,
                }),
            );
        }
        Ok(json!({ "status": "memory_ready", "scopes": out, "needsRepair": false }))
    }

    fn get(&self, id: &str) -> Result<Value, MemoryHttpError> {
        let memory_id = parse_memory_id(id)?;
        let record = self.ensure_card_visible(memory_id)?;
        let hub = self.hub()?;
        let lineage_value = hub
            .find_card_anywhere(memory_id.0, now_ms())
            .and_then(|(lib, _)| lib.get_detail(memory_id.0))
            .map(|(_, lineage)| {
                json!({
                    "supersedes": lineage.supersedes.iter().map(mini_card_json).collect::<Vec<_>>(),
                    "supersededBy": lineage.superseded_by.as_ref().map(mini_card_json),
                })
            })
            .unwrap_or_else(|| json!({ "supersedes": [], "supersededBy": null }));
        Ok(json!({
            "status": "memory_ready",
            "record": memory_view(&record, true),
            "body": record.body,
            "lineage": lineage_value,
            "needsRepair": false,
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
        for (item, (kind, scope, targets, cwd_hint)) in items.iter().zip(planned.into_iter()) {
            let now = now_ms();
            let extras = CanonicalWriteExtras {
                title: item.title.clone(),
                trigger_cue: item.trigger_cue.clone(),
                tags: &item.tags,
                body: item.body.clone(),
                revise_in_place: item.revise_in_place,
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
            reports.push(json!({
                "memoryKind": kind.as_str(),
                "memoryId": report.memory_id.map(|id| id.0.to_string()),
                "uri": report.uri,
                "cardPath": report.card_path,
                "mergedExisting": report.merged_existing,
                "embeddingStatus": report.embedding_status,
                "reviseInPlace": item.revise_in_place,
            }));
        }
        Ok(json!({
            "status": "memory_written",
            "records": reports,
            "needsRepair": false,
        }))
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
            ("GET", [id]) => self.get(id),
            ("POST", []) => self.write(body, Vec::new()),
            ("POST", [id]) => match parse_memory_id(id) {
                Ok(memory_id) => self.write(body, vec![memory_id]),
                Err(error) => Err(error),
            },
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScopeChoice {
    All,
    Personal,
    Workspace,
    Namespace(String),
}

impl ScopeChoice {
    fn visibility<'a>(&'a self, owner: &'a str) -> MemoryVisibility<'a> {
        match self {
            Self::All | Self::Namespace(_) => MemoryVisibility::OwnerScoped(owner),
            Self::Personal => MemoryVisibility::Personal(owner),
            Self::Workspace => MemoryVisibility::Workspace,
        }
    }

    fn namespace_ref(&self) -> Option<&str> {
        match self {
            Self::Namespace(namespace) => Some(namespace),
            _ => None,
        }
    }

    fn search_scopes(
        &self,
        adapter: &MemoryHttpAdapter,
        owner: &str,
    ) -> Vec<axon_memory::MemoryHybridScope> {
        match self {
            Self::Personal => vec![axon_memory::MemoryHybridScope {
                user_ref: Some(owner.to_owned()),
                namespace_ref: format!("personal:{owner}"),
            }],
            Self::Workspace => adapter
                .hub()
                .map(|hub| {
                    hub.scope_facets(owner)
                        .into_iter()
                        .filter(|f| f.scope_kind == "workspace")
                        .map(|f| axon_memory::MemoryHybridScope {
                            user_ref: None,
                            namespace_ref: f.namespace_ref,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Self::Namespace(ns) => vec![axon_memory::MemoryHybridScope {
                user_ref: None,
                namespace_ref: ns.clone(),
            }],
            Self::All => {
                let mut scopes = vec![axon_memory::MemoryHybridScope {
                    user_ref: Some(owner.to_owned()),
                    namespace_ref: format!("personal:{owner}"),
                }];
                if let Ok(hub) = adapter.hub() {
                    for facet in hub.scope_facets(owner) {
                        if facet.scope_kind == "workspace" {
                            scopes.push(axon_memory::MemoryHybridScope {
                                user_ref: None,
                                namespace_ref: facet.namespace_ref,
                            });
                        }
                    }
                }
                scopes
            }
        }
    }

    fn code(&self) -> &'static str {
        match self {
            Self::All | Self::Namespace(_) => "all",
            Self::Personal => "personal",
            Self::Workspace => "workspace",
        }
    }
}

fn parse_scope_choice(query: Option<&str>) -> Result<ScopeChoice, MemoryHttpError> {
    let raw = query_value(query, "scope").unwrap_or_else(|| "all".to_owned());
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower == "all" || trimmed.is_empty() {
        return Ok(ScopeChoice::All);
    }
    if lower == "personal" {
        return Ok(ScopeChoice::Personal);
    }
    if lower == "workspace" {
        return Ok(ScopeChoice::Workspace);
    }
    if lower.starts_with("workspace:") {
        return Ok(ScopeChoice::Namespace(
            axon_memory::normalize_namespace_ref(&trimmed[10..]),
        ));
    }
    Err(MemoryHttpError::bad_request(
        "scope 必须是 all、personal、workspace 或 workspace:<namespace>",
    ))
}

pub(super) fn now_ms() -> u64 {
    axon_time::unix_now_ms()
}

fn parse_memory_id(value: &str) -> Result<MemoryId, MemoryHttpError> {
    value
        .parse::<u64>()
        .ok()
        .filter(|id| *id > 0)
        .map(MemoryId)
        .ok_or_else(|| MemoryHttpError::bad_request("memoryId 无效"))
}

fn parse_status(query: Option<&str>) -> Result<MemoryArchiveStatus, MemoryHttpError> {
    match query_value(query, "status") {
        None => Ok(MemoryArchiveStatus::Active),
        Some(value) => MemoryArchiveStatus::from_code(&value)
            .ok_or_else(|| MemoryHttpError::bad_request("status 必须是 active、archived 或 all")),
    }
}

fn parse_cursor(query: Option<&str>) -> Result<Option<MemoryTimelineCursor>, MemoryHttpError> {
    let updated = query_value(query, "cursorUpdatedAtMs");
    let id = query_value(query, "cursorMemoryId");
    match (updated, id) {
        (None, None) => Ok(None),
        (Some(updated), Some(id)) => Ok(Some(MemoryTimelineCursor {
            updated_at_ms: updated
                .parse()
                .map_err(|_| MemoryHttpError::bad_request("cursorUpdatedAtMs 无效"))?,
            memory_id: id
                .parse()
                .map_err(|_| MemoryHttpError::bad_request("cursorMemoryId 无效"))?,
        })),
        _ => Err(MemoryHttpError::bad_request(
            "分页游标必须同时提供更新时间和 memoryId",
        )),
    }
}

fn query_value(query: Option<&str>, key: &str) -> Option<String> {
    url::form_urlencoded::parse(query?.as_bytes())
        .find_map(|(name, value)| (name == key).then(|| value.into_owned()))
}

pub(crate) struct MemoryHttpError {
    status: u16,
    message: String,
}

impl MemoryHttpError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            message: message.into(),
        }
    }
    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: 404,
            message: message.into(),
        }
    }
    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: 500,
            message: message.into(),
        }
    }
    fn from_scope(error: MemoryScopeError) -> Self {
        match error {
            MemoryScopeError::BadRequest(message) => Self::bad_request(message),
            MemoryScopeError::Internal(message) => Self::internal(message),
        }
    }
    fn from_parse(error: memory_http_adapter_row::WriteBodyError) -> Self {
        Self::bad_request(error.0)
    }
}

#[cfg(test)]
#[path = "memory_http_adapter_tests.rs"]
mod tests;
