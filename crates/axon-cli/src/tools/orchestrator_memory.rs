//! `memory_read`、`memory_search`、`memory_write` 内置工具执行实现。

use axon_agent_runtime::{
    MEMORY_READ_MEMORY_IDS_FIELD, MEMORY_READ_URIS_FIELD, MEMORY_SEARCH_DEFAULT_LIMIT,
    MEMORY_SEARCH_KINDS_FIELD, MEMORY_SEARCH_MAX_TOKENS_FIELD, MEMORY_SEARCH_MODALITIES,
    MEMORY_SEARCH_MODALITY_FIELD, MEMORY_WRITE_TOOL_ANTI_PATTERN_FIELD,
    MEMORY_WRITE_TOOL_BODY_FIELD, MEMORY_WRITE_TOOL_CAUSED_BY_FIELD,
    MEMORY_WRITE_TOOL_CONTEXT_URIS_FIELD, MEMORY_WRITE_TOOL_DEPENDS_ON_FIELD,
    MEMORY_WRITE_TOOL_DERIVED_FROM_FIELD, MEMORY_WRITE_TOOL_EVIDENCE_FIELD,
    MEMORY_WRITE_TOOL_KIND_FIELD, MEMORY_WRITE_TOOL_KINDS, MEMORY_WRITE_TOOL_MODALITY_FIELD,
    MEMORY_WRITE_TOOL_PALACE_ANCHOR_FIELD, MEMORY_WRITE_TOOL_PALACE_LOCI_FIELD,
    MEMORY_WRITE_TOOL_SUMMARY_FIELD, MEMORY_WRITE_TOOL_SUPERSEDES_IDS_FIELD,
    MEMORY_WRITE_TOOL_TAGS_FIELD, MEMORY_WRITE_TOOL_TITLE_FIELD,
    MEMORY_WRITE_TOOL_TRIGGER_CUE_FIELD, ProviderToolCall,
};
use axon_domain::MemoryKind;

use crate::run_commands::{AgentMemorySearchInput, AgentMemoryWriteInput, MemoryWriteExtras};

use super::orchestrator_memory_write_telemetry::{
    MemoryWriteObservation, classify_write_error, parse_similarity_bp, record_write_observation,
};
use super::{
    ToolOrchestratorContext, ToolReceipt, completed_tool_receipt, failed_tool_input_receipt,
    failed_tool_receipt, now_ms,
};

const MEMORY_READ_CARD_MAX_CHARS: usize = 32 * 1024;

pub(super) fn execute_memory_read(
    tool_call: &ProviderToolCall,
    context: &ToolOrchestratorContext,
) -> ToolReceipt {
    let Some(config_path) = context.config_path.as_deref() else {
        return failed_tool_receipt(tool_call, "builtin.memory_read 缺少本地配置路径");
    };
    let Some(value) = tool_call.input.as_json() else {
        return failed_tool_input_receipt(tool_call, "builtin.memory_read 参数必须是 JSON");
    };
    let intent = value
        .get("intent")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("读取记忆全文");
    let uris = match string_list_field(value, MEMORY_READ_URIS_FIELD) {
        Ok(uris) => uris,
        Err(msg) => return failed_tool_input_receipt(tool_call, msg),
    };
    let memory_ids = match memory_id_array_field_for_tool(
        value,
        "builtin.memory_read",
        MEMORY_READ_MEMORY_IDS_FIELD,
    ) {
        Ok(ids) => ids,
        Err(msg) => return failed_tool_input_receipt(tool_call, msg),
    };
    let total_requested = uris.len().saturating_add(memory_ids.len());
    if total_requested == 0 {
        return failed_tool_input_receipt(
            tool_call,
            "builtin.memory_read 必须至少提供 uris 或 memory_ids 之一",
        );
    }
    if total_requested > 10 {
        return failed_tool_input_receipt(tool_call, "builtin.memory_read 单次最多读取 10 张卡片");
    }
    let loaded = match axon_config::ConfigLoader::load_from_path(config_path) {
        Ok(loaded) => loaded,
        Err(error) => return failed_tool_receipt(tool_call, format!("加载配置失败: {error:?}")),
    };
    let Ok(hub) = axon_memory::MemoryHub::shared_for_config(config_path, &loaded.config) else {
        return failed_tool_receipt(tool_call, "初始化长期记忆库失败");
    };
    let now = now_ms();
    let is_root = context.current_agent_path.is_root();
    let subagent_ws_ns = (!is_root).then(|| {
        crate::run_commands::run_workspace_identity::memory_namespace_for(config_path, &context.cwd)
    });
    let mut cards = Vec::new();
    let mut missing = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut read_refs: Vec<(std::path::PathBuf, axon_memory::MemoryCardRecord)> = Vec::new();

    for (id_opt, uri_opt, label) in memory_ids
        .into_iter()
        .map(|id| (Some(id), None, id.to_string()))
        .chain(uris.into_iter().map(|uri| (None, Some(uri.clone()), uri)))
    {
        let found = if let Some(id) = id_opt {
            hub.find_card_anywhere(id, now)
        } else {
            uri_opt
                .as_deref()
                .and_then(|uri| hub.find_card_by_uri_anywhere(uri, now))
        };
        let Some((lib, rec)) = found else {
            missing.push(label);
            continue;
        };
        let is_personal = axon_memory::is_personal_kind(rec.memory_kind)
            || rec.scope == "personal"
            || rec.user_ref.is_some();
        let cross_workspace = subagent_ws_ns
            .as_ref()
            .and_then(|ns| ns.as_deref())
            .is_some_and(|ws_ns| rec.namespace_ref.as_deref() != Some(ws_ns));
        if (!is_root && (is_personal || cross_workspace)) || !seen.insert(rec.record.id.0) {
            if !seen.contains(&rec.record.id.0) {
                missing.push(label);
            }
            continue;
        }
        let mut truncated = false;
        let evidence = truncate_chars(&rec.evidence, MEMORY_READ_CARD_MAX_CHARS, &mut truncated);
        let body = truncate_chars(&rec.body, MEMORY_READ_CARD_MAX_CHARS, &mut truncated);
        let summary_text = rec
            .record
            .source_trace
            .as_ref()
            .map(|t| t.summary.clone())
            .unwrap_or_default();
        let related_neighbors = lib
            .related_neighbors(rec.record.id.0, 8)
            .into_iter()
            .filter(|(_, target_uri, _)| is_root || !target_uri.starts_with("mem://p/"))
            .map(|(edge_type, target_uri, summary)| {
                serde_json::json!({
                    "edgeType": edge_type,
                    "targetUri": target_uri,
                    "summary": summary,
                })
            })
            .collect::<Vec<_>>();
        cards.push(serde_json::json!({
            "memoryId": rec.record.id.0.to_string(),
            "uri": rec.uri,
            "title": rec.title,
            "triggerCue": rec.trigger_cue,
            "antiPattern": rec.anti_pattern,
            "disputed": rec.disputed,
            "upstreamDisputed": rec.upstream_disputed,
            "graphEdgeCount": rec.graph_edge_count,
            "modality": rec.modality,
            "palaceLoci": rec.palace_loci,
            "memoryKind": rec.memory_kind.as_str(),
            "scope": rec.scope,
            "supersededByUri": rec.superseded_by_uri,
            "relatedNeighbors": related_neighbors,
            "summary": summary_text,
            "evidence": evidence,
            "body": body,
            "truncated": truncated,
        }));
        read_refs.push((lib.library_root.clone(), rec));
    }

    if !read_refs.is_empty() {
        let occurred_at = now_ms();
        let cited_events = read_refs
            .iter()
            .map(
                |(_, rec)| axon_memory::storage::stats_wal::MemoryUsageEvent {
                    memory_id: rec.record.id,
                    kind: axon_memory::storage::stats_wal::UsageEventKind::Cited,
                    occurred_at_ms: occurred_at,
                },
            )
            .collect::<Vec<_>>();
        let _ = axon_memory::record_read_usage_async(std::sync::Arc::clone(&hub), cited_events);

        let mut by_lib: std::collections::BTreeMap<std::path::PathBuf, Vec<u64>> =
            std::collections::BTreeMap::new();
        for (lib_root, rec) in &read_refs {
            by_lib
                .entry(lib_root.clone())
                .or_default()
                .push(rec.record.id.0);
        }
        for (lib_root, ids) in by_lib {
            if ids.len() >= 2 {
                let _ = axon_memory::record_coactivations(&lib_root, &ids, occurred_at);
            }
        }
    }

    let summary = format!(
        "已读取 {} 张记忆卡片（未找到或无权访问 {} 张）",
        cards.len(),
        missing.len()
    );
    completed_tool_receipt(
        tool_call,
        summary,
        Some(serde_json::json!({
            "status": "memory_read_ok",
            "cards": cards,
            "missing": missing,
            "intent": intent,
        })),
        false,
    )
}

pub(super) fn execute_memory_search(
    tool_call: &ProviderToolCall,
    context: &ToolOrchestratorContext,
) -> ToolReceipt {
    let Some(config_path) = context.config_path.as_deref() else {
        return failed_tool_receipt(tool_call, "builtin.memory_search 缺少本地配置路径");
    };
    let Some(value) = tool_call.input.as_json() else {
        return failed_tool_input_receipt(tool_call, "builtin.memory_search 参数必须是 JSON");
    };
    let Some(query) = value
        .get("query")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|query| !query.is_empty())
    else {
        return failed_tool_input_receipt(
            tool_call,
            "builtin.memory_search query 必须是非空字符串",
        );
    };
    let limit = match value.get("limit") {
        None | Some(serde_json::Value::Null) => MEMORY_SEARCH_DEFAULT_LIMIT,
        Some(value) => {
            let Some(limit) = value
                .as_u64()
                .and_then(|value| usize::try_from(value).ok())
                .filter(|limit| *limit > 0)
            else {
                return failed_tool_input_receipt(
                    tool_call,
                    "builtin.memory_search limit 必须是正整数",
                );
            };
            limit
        }
    };

    let time_range = match resolve_memory_search_time_range(value, query) {
        Ok(range) => range,
        Err(message) => return failed_tool_input_receipt(tool_call, message),
    };

    let max_tokens = match value.get(MEMORY_SEARCH_MAX_TOKENS_FIELD) {
        None | Some(serde_json::Value::Null) => None,
        Some(raw) => match raw
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .filter(|v| *v >= 64)
        {
            Some(v) => Some(v),
            None => {
                return failed_tool_input_receipt(
                    tool_call,
                    "builtin.memory_search max_tokens 必须是 >= 64 的整数",
                );
            }
        },
    };

    let modality = match value.get(MEMORY_SEARCH_MODALITY_FIELD) {
        None | Some(serde_json::Value::Null) => None,
        Some(raw) => {
            let Some(m) = raw
                .as_str()
                .map(str::trim)
                .filter(|m| MEMORY_SEARCH_MODALITIES.contains(m))
            else {
                return failed_tool_input_receipt(
                    tool_call,
                    "builtin.memory_search modality 必须是 text、image、audio、video 或 document",
                );
            };
            Some(m.to_owned())
        }
    };

    let kinds = match string_list_field(value, MEMORY_SEARCH_KINDS_FIELD) {
        Ok(raw_kinds) if raw_kinds.is_empty() => None,
        Ok(raw_kinds) => {
            let mut parsed = Vec::with_capacity(raw_kinds.len());
            for item in raw_kinds {
                match parse_memory_kind(&item) {
                    Some(kind) => parsed.push(kind),
                    None => {
                        return failed_tool_input_receipt(
                            tool_call,
                            format!("builtin.memory_search memory_kinds 包含无效类型：{item}"),
                        );
                    }
                }
            }
            Some(parsed)
        }
        Err(msg) => return failed_tool_input_receipt(tool_call, msg),
    };

    let search_timeout = std::time::Duration::from_millis(1_500).min(context.timeout);
    match context.memory_write_runtime.search_with_budget(
        AgentMemorySearchInput {
            config_path,
            cwd: &context.cwd,
            query,
            limit,
            now_ms: now_ms(),
            timeout: search_timeout,
            is_root_agent: context.current_agent_path.is_root(),
            time_range,
            kinds,
            modality,
        },
        max_tokens,
    ) {
        Ok(summary) => completed_tool_receipt(tool_call, summary, None, false),
        Err(message) => failed_tool_receipt(tool_call, message),
    }
}

pub(super) fn resolve_memory_search_time_range(
    value: &serde_json::Value,
    query: &str,
) -> Result<Option<(i64, i64)>, &'static str> {
    match memory_search_time_range(value)? {
        Some(range) => Ok(Some(range)),
        None => Ok(axon_agent_runtime::MemoryToolDispatcher::infer_time_range_from_query(query)),
    }
}

fn memory_search_time_range(value: &serde_json::Value) -> Result<Option<(i64, i64)>, &'static str> {
    let read = |field: &str| match value.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(raw) => raw
            .as_i64()
            .map(Some)
            .ok_or("memory_search 时间窗必须是整数毫秒时间戳"),
    };
    let since = read(axon_agent_runtime::MEMORY_SEARCH_SINCE_FIELD)?;
    let until = read(axon_agent_runtime::MEMORY_SEARCH_UNTIL_FIELD)?;
    match (since, until) {
        (None, None) => Ok(None),
        (Some(start), Some(end)) if start <= end => Ok(Some((start, end))),
        (Some(_), Some(_)) => Err("memory_search 时间窗起点不得晚于终点"),
        _ => Err("memory_search 时间窗必须同时给出 since_ms 与 until_ms"),
    }
}

pub(super) fn execute_memory_write(
    tool_call: &ProviderToolCall,
    context: &ToolOrchestratorContext,
) -> ToolReceipt {
    let write_started = std::time::Instant::now();
    let Some(config_path) = context.config_path.as_deref() else {
        return failed_tool_receipt(tool_call, "builtin.memory_write 缺少本地配置路径");
    };
    let Some(value) = tool_call.input.as_json() else {
        return failed_tool_input_receipt(tool_call, "builtin.memory_write 参数必须是 JSON");
    };
    let Some(kind) = value
        .get(MEMORY_WRITE_TOOL_KIND_FIELD)
        .and_then(serde_json::Value::as_str)
        .filter(|kind| MEMORY_WRITE_TOOL_KINDS.contains(kind))
    else {
        return failed_tool_input_receipt(
            tool_call,
            "builtin.memory_write kind 必须是 profile、preference、experience、knowledge 或 procedure",
        );
    };
    let Some(summary) = value
        .get(MEMORY_WRITE_TOOL_SUMMARY_FIELD)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|summary| !summary.is_empty())
    else {
        return failed_tool_input_receipt(
            tool_call,
            "builtin.memory_write summary 必须是非空字符串",
        );
    };
    let Some(evidence) = value
        .get(MEMORY_WRITE_TOOL_EVIDENCE_FIELD)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|evidence| !evidence.is_empty())
    else {
        return failed_tool_input_receipt(
            tool_call,
            "builtin.memory_write evidence 必须是非空字符串",
        );
    };
    let supersedes_memory_ids =
        match memory_id_array_field(value, MEMORY_WRITE_TOOL_SUPERSEDES_IDS_FIELD) {
            Ok(memory_ids) => memory_ids,
            Err(message) => return failed_tool_input_receipt(tool_call, message),
        };

    let tags = match string_list_field(value, MEMORY_WRITE_TOOL_TAGS_FIELD) {
        Ok(items) if items.len() <= 10 => items,
        Ok(_) => {
            return failed_tool_input_receipt(
                tool_call,
                "builtin.memory_write tags 最多包含 10 个标签",
            );
        }
        Err(msg) => return failed_tool_input_receipt(tool_call, msg),
    };
    let title = optional_trimmed_str(value, MEMORY_WRITE_TOOL_TITLE_FIELD);
    let trigger_cue = optional_trimmed_str(value, MEMORY_WRITE_TOOL_TRIGGER_CUE_FIELD);
    let anti_pattern = optional_trimmed_str(value, MEMORY_WRITE_TOOL_ANTI_PATTERN_FIELD);
    let body = value
        .get(MEMORY_WRITE_TOOL_BODY_FIELD)
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);
    let revise_in_place = value
        .get("revise_in_place")
        .or_else(|| value.get("reviseInPlace"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let palace_anchor = value
        .get(MEMORY_WRITE_TOOL_PALACE_ANCHOR_FIELD)
        .or_else(|| value.get("palaceAnchor"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let palace_loci = match string_list_field(value, MEMORY_WRITE_TOOL_PALACE_LOCI_FIELD) {
        Ok(items) => items,
        Err(msg) => return failed_tool_input_receipt(tool_call, msg),
    };
    let modality = match value.get(MEMORY_WRITE_TOOL_MODALITY_FIELD) {
        None | Some(serde_json::Value::Null) => None,
        Some(raw) => match raw
            .as_str()
            .map(str::trim)
            .filter(|m| MEMORY_SEARCH_MODALITIES.contains(m))
        {
            Some(m) => Some(m.to_owned()),
            None => {
                return failed_tool_input_receipt(
                    tool_call,
                    "builtin.memory_write modality 必须是 text、image、audio、video 或 document",
                );
            }
        },
    };
    let (depends_on, caused_by, derived_from, context_uris) = match (
        string_list_field(value, MEMORY_WRITE_TOOL_DEPENDS_ON_FIELD),
        string_list_field(value, MEMORY_WRITE_TOOL_CAUSED_BY_FIELD),
        string_list_field(value, MEMORY_WRITE_TOOL_DERIVED_FROM_FIELD),
        string_list_field(value, MEMORY_WRITE_TOOL_CONTEXT_URIS_FIELD),
    ) {
        (Ok(d), Ok(c), Ok(r), Ok(ctx)) => (d, c, r, ctx),
        (Err(m), _, _, _) | (_, Err(m), _, _) | (_, _, Err(m), _) | (_, _, _, Err(m)) => {
            return failed_tool_input_receipt(tool_call, m);
        }
    };
    let write_observation = MemoryWriteObservation::new(
        config_path,
        write_started,
        kind,
        summary,
        title.as_deref(),
        trigger_cue.as_deref(),
        anti_pattern.as_deref(),
        &tags,
    );
    if write_observation.summary_tokens > axon_memory::MEMORY_SUMMARY_MAX_TOKENS {
        record_write_observation(
            &write_observation,
            "rejected_validation",
            false,
            0,
            0,
            "unknown",
        );
        return failed_tool_input_receipt(
            tool_call,
            format!(
                "builtin.memory_write summary 约 {} tokens，超过 {}；请压进 {} 内，细节写 body",
                write_observation.summary_tokens,
                axon_memory::MEMORY_SUMMARY_MAX_TOKENS,
                axon_memory::MEMORY_SUMMARY_MAX_TOKENS
            ),
        );
    }

    match context.memory_write_runtime.trigger_with_full_extras(
        AgentMemoryWriteInput {
            config_path,
            cwd: &context.cwd,
            session_id: context.memory_session_key(),
            cell_id: context.cell_id,
            kind,
            summary,
            evidence,
            supersedes_memory_ids: &supersedes_memory_ids,
            now_ms: now_ms(),
            is_root_agent: context.current_agent_path.is_root(),
        },
        MemoryWriteExtras {
            title,
            trigger_cue,
            anti_pattern,
            tags,
            body,
            revise_in_place,
            palace_anchor,
            palace_loci: &palace_loci,
            modality,
            depends_on: &depends_on,
            caused_by: &caused_by,
            derived_from: &derived_from,
            context_uris: &context_uris,
            auto_reinforce_on_duplicate: false,
        },
    ) {
        Ok(report) => {
            let memory_id = report.memory_id.map(|id| id.0.to_string());
            let status = if report.record.is_some() {
                if report.merged_existing {
                    "已合并既有 Memory"
                } else {
                    "已写入 Memory"
                }
            } else {
                "Memory 未通过准入"
            };
            let mut payload = serde_json::json!({
                "kind": "memory_write",
                "memoryId": memory_id,
                "uri": report.uri,
                "cardPath": report.card_path,
                "mergedExisting": report.merged_existing,
                "supersededMemoryIds": report
                    .superseded_memory_ids
                    .iter()
                    .map(|memory_id| memory_id.0.to_string())
                    .collect::<Vec<_>>(),
                "embeddingStatus": report.embedding_status,
                "admissionAccepted": report.admission_accepted,
                "admissionReason": report.admission_reason,
            });
            if let Some(similar) = &report.similar_existing
                && let Some(obj) = payload.as_object_mut()
            {
                obj.insert(
                    "similarExisting".to_owned(),
                    serde_json::json!({
                        "memoryId": similar.card_id.to_string(),
                        "uri": similar.uri,
                        "summary": similar.summary,
                        "similarityBasisPoints": similar.similarity_bp,
                    }),
                );
            }
            let write_status = if report.record.is_none() {
                "admission_rejected"
            } else if report.merged_existing {
                "merged"
            } else if revise_in_place {
                "revised"
            } else {
                "accepted"
            };
            let namespace = report
                .record
                .as_ref()
                .and_then(|record| record.namespace_ref.clone())
                .unwrap_or_else(|| "unknown".to_owned());
            let similarity_bp = report
                .similar_existing
                .as_ref()
                .map_or(0, |similar| similar.similarity_bp);
            record_write_observation(
                &write_observation,
                write_status,
                report.merged_existing,
                u32::try_from(report.superseded_memory_ids.len()).unwrap_or(u32::MAX),
                similarity_bp,
                &namespace,
            );
            completed_tool_receipt(
                tool_call,
                format!("{status}：{}", report.admission_reason),
                Some(payload),
                false,
            )
        }
        Err(message) => {
            record_write_observation(
                &write_observation,
                classify_write_error(&message),
                false,
                0,
                parse_similarity_bp(&message).unwrap_or(0),
                "unknown",
            );
            failed_tool_input_receipt(tool_call, message)
        }
    }
}

pub(super) fn memory_id_array_field(
    value: &serde_json::Value,
    field: &'static str,
) -> Result<Vec<u64>, String> {
    memory_id_array_field_for_tool(value, "builtin.memory_write", field)
}

fn memory_id_array_field_for_tool(
    value: &serde_json::Value,
    tool_name: &'static str,
    field: &'static str,
) -> Result<Vec<u64>, String> {
    let Some(raw) = value.get(field) else {
        return Ok(Vec::new());
    };
    let values = raw
        .as_array()
        .map_or_else(|| std::slice::from_ref(raw), |values| values);
    let mut memory_ids = Vec::with_capacity(values.len());
    let mut seen = std::collections::BTreeSet::new();
    for value in values {
        let memory_id = parse_memory_id_value(value)
            .ok_or_else(|| format!("{tool_name} arguments 的 {field} 包含无效 Memory ID"))?;
        if !seen.insert(memory_id) {
            return Err(format!(
                "{tool_name} arguments 的 {field} 不能包含重复 Memory ID"
            ));
        }
        memory_ids.push(memory_id);
    }
    Ok(memory_ids)
}

fn parse_memory_id_value(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| {
            value.as_str().and_then(|text| {
                let text = text.trim();
                (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
                    .then(|| text.parse::<u64>().ok())
                    .flatten()
            })
        })
        .filter(|memory_id| *memory_id > 0)
}

fn parse_memory_kind(raw: &str) -> Option<MemoryKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "profile" => Some(MemoryKind::Profile),
        "preference" => Some(MemoryKind::Preference),
        "experience" => Some(MemoryKind::Experience),
        "knowledge" => Some(MemoryKind::Knowledge),
        "procedure" => Some(MemoryKind::Procedure),
        _ => None,
    }
}

fn optional_trimmed_str(value: &serde_json::Value, field: &str) -> Option<String> {
    value
        .get(field)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn truncate_chars(text: &str, max_chars: usize, truncated: &mut bool) -> String {
    if text.chars().count() > max_chars {
        *truncated = true;
        text.chars().take(max_chars).collect()
    } else {
        text.to_owned()
    }
}

pub(super) fn string_list_field(
    value: &serde_json::Value,
    field: &str,
) -> Result<Vec<String>, String> {
    let Some(raw) = value.get(field) else {
        return Ok(Vec::new());
    };
    let items = raw
        .as_array()
        .map_or_else(|| std::slice::from_ref(raw), |arr| arr.as_slice());
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(format!("{field} 必须是非空字符串或字符串数组"));
        };
        if !out.iter().any(|existing| existing == s) {
            out.push(s.to_owned());
        }
    }
    Ok(out)
}
