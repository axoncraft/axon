//! `memory_read` 内置工具执行：按 URI 或 ID 读取卡片全文，子代理强制隔离 Personal 卡。

use axon_agent_runtime::{MEMORY_READ_MEMORY_IDS_FIELD, MEMORY_READ_URIS_FIELD, ProviderToolCall};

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
    let memory_ids = match super::orchestrator_builtin::memory_id_array_field(
        value,
        MEMORY_READ_MEMORY_IDS_FIELD,
    ) {
        Ok(ids) => ids,
        Err(msg) => return failed_tool_input_receipt(tool_call, msg),
    };
    if uris.is_empty() && memory_ids.is_empty() {
        return failed_tool_input_receipt(
            tool_call,
            "builtin.memory_read 必须至少提供 uris 或 memory_ids 之一",
        );
    }
    let loaded = match axon_config::ConfigLoader::load_from_path(config_path) {
        Ok(loaded) => loaded,
        Err(error) => return failed_tool_receipt(tool_call, format!("加载配置失败: {error:?}")),
    };
    let Ok(hub) = axon_memory::init_memory_orchestrator(config_path, &loaded.config) else {
        return failed_tool_receipt(tool_call, "初始化长期记忆库失败");
    };
    let now = now_ms();
    let is_root = context.current_agent_path.is_root();
    let mut cards = Vec::new();
    let mut missing = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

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
        let Some((_, rec)) = found else {
            missing.push(label);
            continue;
        };
        if (!is_root && rec.user_ref.is_some()) || !seen.insert(rec.record.id.0) {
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
        cards.push(serde_json::json!({
            "memoryId": rec.record.id.0.to_string(),
            "uri": rec.uri,
            "title": rec.title,
            "triggerCue": rec.trigger_cue,
            "memoryKind": rec.memory_kind.as_str(),
            "scope": rec.scope,
            "summary": summary_text,
            "evidence": evidence,
            "body": body,
            "truncated": truncated,
        }));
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
