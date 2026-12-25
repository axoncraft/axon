//! 记忆管理 Gateway 只读路由实现（列表、检索、统计、作用域与详情）。

use std::sync::Arc;

use axon_config::ConfigLoader;
use axon_domain::MemoryKind;
use axon_memory::{MemoryArchiveStatus, MemoryHub, MemoryVisibility};
use serde_json::{Value, json};

use super::memory_http_adapter_row::{memory_view, mini_card_json};
use super::scope_params::{
    ScopeChoice, now_ms, parse_cursor, parse_memory_id, parse_scope_choice, parse_status,
    query_value,
};
use super::{
    DEFAULT_LIMIT, MAX_LIMIT, MemoryHttpAdapter, MemoryHttpError, SEARCH_EMBEDDING_TIMEOUT,
};
use crate::memory_http_scope::workspace_labels;

impl MemoryHttpAdapter {
    pub(super) fn list(&self, query: Option<&str>) -> Result<Value, MemoryHttpError> {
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
        let records = hub.list_timeline(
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
        }))
    }

    pub(super) fn search_list(
        &self,
        hub: &Arc<MemoryHub>,
        owner: &str,
        kind: Option<MemoryKind>,
        status: MemoryArchiveStatus,
        choice: &ScopeChoice,
        limit: usize,
        query_text: &str,
    ) -> Result<Value, MemoryHttpError> {
        if status == MemoryArchiveStatus::Archived {
            let records = hub.list_timeline(
                kind,
                MemoryArchiveStatus::Archived,
                choice.namespace_ref(),
                choice.visibility(owner),
                None,
                limit,
                Some(query_text),
            );
            let rows: Vec<Value> = records
                .iter()
                .map(|rec| {
                    let mut row = memory_view(rec, false);
                    if let Some(map) = row.as_object_mut() {
                        map.insert(
                            "matchSource".to_owned(),
                            Value::String("lexical".to_owned()),
                        );
                    }
                    row
                })
                .collect();
            return Ok(json!({
                "status": "memory_ready",
                "memoryKind": kind.map_or("all", |k| k.as_str()),
                "archiveStatus": status.code(),
                "scope": choice.code(),
                "namespaceRef": choice.namespace_ref(),
                "limit": limit,
                "records": rows,
                "nextCursor": Value::Null,
            }));
        }
        let scopes = choice.search_scopes(self, owner);
        let loaded = ConfigLoader::load_from_path(&self.config_path)
            .map_err(|error| MemoryHttpError::internal(format!("加载 Axon 配置失败：{error}")))?;
        let (hits, embedding_status, embedding_reason) = hub.search_scopes(
            &loaded.config,
            query_text,
            &[],
            limit.max(50),
            now_ms(),
            SEARCH_EMBEDDING_TIMEOUT,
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
                    rec.scope == "personal"
                        && (rec.user_ref.as_deref() == Some(o) || rec.user_ref.is_none())
                }
                MemoryVisibility::OwnerScoped(o) => {
                    rec.scope == "workspace"
                        || rec.user_ref.as_deref() == Some(o)
                        || rec.user_ref.is_none()
                }
            };
            if !vis_ok {
                continue;
            }
            let mut row = memory_view(rec, false);
            if let Some(map) = row.as_object_mut() {
                map.insert(
                    "matchSource".to_owned(),
                    Value::String(
                        match (hit.text_rank.is_some(), hit.vector_rank.is_some()) {
                            (true, true) => "both",
                            (true, false) => "lexical",
                            (false, true) => "vector",
                            (false, false) => "lexical",
                        }
                        .to_owned(),
                    ),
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
        if status == MemoryArchiveStatus::All && rows.len() < limit {
            let archived_matches = hub.list_timeline(
                kind,
                MemoryArchiveStatus::Archived,
                choice.namespace_ref(),
                visibility,
                None,
                limit - rows.len(),
                Some(query_text),
            );
            for rec in &archived_matches {
                if !seen.insert(rec.record.id.0) {
                    continue;
                }
                let mut row = memory_view(rec, false);
                if let Some(map) = row.as_object_mut() {
                    map.insert(
                        "matchSource".to_owned(),
                        Value::String("lexical".to_owned()),
                    );
                }
                rows.push(row);
                if rows.len() >= limit {
                    break;
                }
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
        }))
    }

    pub(super) fn stats(&self, query: Option<&str>) -> Result<Value, MemoryHttpError> {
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
                let count = summary.by_kind.get(&k).copied().unwrap_or(0);
                json!({ "memoryKind": k.as_str(), "count": count })
            })
            .collect();
        let index_generation = hub
            .personal_library()
            .ok()
            .and_then(|lib| lib.current_generation_id());
        let embedding_ready_records = hub.embedding_ready_count();
        Ok(json!({
            "status": "memory_ready",
            "archiveStatus": status.code(),
            "scope": choice.code(),
            "namespaceRef": ns,
            "totalRecords": summary.total,
            "activeRecords": summary.active,
            "archivedRecords": summary.archived,
            "supersededRecords": summary.superseded,
            "embeddingReadyRecords": embedding_ready_records,
            "indexGeneration": index_generation,
            "memoryKindCounts": counts,
        }))
    }

    pub(super) fn scopes(&self) -> Result<Value, MemoryHttpError> {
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
        Ok(json!({ "status": "memory_ready", "scopes": out }))
    }

    pub(super) fn get(&self, id: &str) -> Result<Value, MemoryHttpError> {
        let memory_id = parse_memory_id(id)?;
        let record = self.ensure_card_visible(memory_id)?;
        let hub = self.hub()?;
        let lineage_value = hub
            .find_card_anywhere(memory_id.0, now_ms())
            .and_then(|(lib, _)| {
                let edges: Vec<Value> = lib
                    .snapshot()
                    .find_by_id(memory_id.0)
                    .map(|(card, _)| {
                        card.depends_on
                            .iter()
                            .map(|target| json!({ "type": "depends_on", "target": target }))
                            .collect()
                    })
                    .unwrap_or_default();
                lib.get_detail(memory_id.0).map(|(_, lineage)| {
                    json!({
                        "supersedes": lineage.supersedes.iter().map(mini_card_json).collect::<Vec<_>>(),
                        "supersededBy": lineage.superseded_by.as_ref().map(mini_card_json),
                        "edges": edges,
                    })
                })
            })
            .unwrap_or_else(|| json!({ "supersedes": [], "supersededBy": null, "edges": [] }));
        Ok(json!({
            "status": "memory_ready",
            "record": memory_view(&record, true),
            "body": record.body,
            "lineage": lineage_value,
        }))
    }
}
