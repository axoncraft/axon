//! 换窗时从旧历史中提取最近访问过的工具定位符（防止新窗口失忆重扫整仓）。

use serde_json::{Map, Value};

use crate::AgentModelMessage;

const ROLLOVER_LOCATOR_IGNORED_PREFIXES: &[&str] = &["builtin.notes_", "builtin.new_context"];

/// 从旧窗口历史提取最近访问过的工具定位符（按时间正序，去重后保留最新命中）。
///
/// 用于换窗说明防失忆：新窗口不必为了找回刚才读/改过的文件或归档输出再重扫整仓。
pub(crate) fn collect_recent_tool_locators(
    messages: &[AgentModelMessage],
    max_items: usize,
) -> Vec<String> {
    if max_items == 0 {
        return Vec::new();
    }
    let mut locators = Vec::new();
    let mut seen_keys = std::collections::HashSet::new();
    for message in messages.iter().rev() {
        let Some(result) = message
            .provider_metadata
            .as_ref()
            .and_then(|meta| meta.tool_result.as_ref())
        else {
            continue;
        };
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&result.output) else {
            continue;
        };
        let Some((dedupe_key, locator)) =
            format_tool_locator(&obj, result.shadow_archive_path.as_deref())
        else {
            continue;
        };
        if seen_keys.insert(dedupe_key) {
            locators.push(locator);
            if locators.len() >= max_items {
                break;
            }
        }
    }
    locators.reverse();
    locators
}

fn format_tool_locator(
    obj: &Map<String, Value>,
    shadow_archive_path: Option<&str>,
) -> Option<(String, String)> {
    let tool = obj
        .get("tool")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    if ROLLOVER_LOCATOR_IGNORED_PREFIXES
        .iter()
        .any(|prefix| tool.starts_with(prefix))
    {
        return None;
    }
    let meta = obj.get("metadata").and_then(Value::as_object);
    let mut details = Vec::new();
    if let Some(path) = locator_field_str(obj, meta, "path") {
        let lines = format_locator_lines(obj, meta);
        match lines {
            Some(range) => details.push(format!("path={path} lines={range}")),
            None => details.push(format!("path={path}")),
        }
    } else if let Some(paths) = locator_paths(obj, meta) {
        details.push(format!("paths=[{}]", paths.join(", ")));
    }
    if let Some(ref_path) = locator_ref(obj, meta).or_else(|| {
        shadow_archive_path
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    }) {
        details.push(format!("ref={ref_path}"));
    }
    if tool.starts_with("builtin.memory_") {
        if let Some(uri) = locator_field_str(obj, meta, "uri") {
            details.push(format!("uri={uri}"));
        } else if let Some(uris) = memory_uris(obj, meta) {
            details.push(format!("uris=[{}]", uris.join(", ")));
        }
    }
    if details.is_empty() {
        return None;
    }
    let joined = details.join(" ");
    Some((format!("{tool}:{joined}"), format!("{tool}: {joined}")))
}

fn locator_field_str<'a>(
    obj: &'a Map<String, Value>,
    meta: Option<&'a Map<String, Value>>,
    key: &str,
) -> Option<&'a str> {
    obj.get(key)
        .or_else(|| meta.and_then(|m| m.get(key)))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn format_locator_lines(
    obj: &Map<String, Value>,
    meta: Option<&Map<String, Value>>,
) -> Option<String> {
    let line_value = |key: &str| {
        obj.get(key)
            .or_else(|| meta.and_then(|m| m.get(key)))
            .or_else(|| {
                meta.and_then(|m| m.get("page"))
                    .and_then(|page| page.get(key))
            })
            .and_then(Value::as_u64)
    };
    match (line_value("lineStart"), line_value("lineEnd")) {
        (Some(start), Some(end)) => Some(format!("{start}-{end}")),
        (Some(start), None) => Some(start.to_string()),
        _ => None,
    }
}

fn locator_paths(
    obj: &Map<String, Value>,
    meta: Option<&Map<String, Value>>,
) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    // 已折叠的批量 read_file 把 files 升到顶层（去掉了 metadata），优先读取顶层再回退 metadata。
    if let Some(files) = obj.get("files").and_then(Value::as_array) {
        collect_locator_file_entries(files, &mut paths);
    } else if let Some(meta) = meta {
        if let Some(items) = meta.get("paths").and_then(Value::as_array) {
            for item in items {
                if let Some(path) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    paths.push(path.to_owned());
                }
            }
        } else if let Some(files) = meta.get("files").and_then(Value::as_array) {
            collect_locator_file_entries(files, &mut paths);
        }
    }
    (!paths.is_empty()).then_some(paths)
}

fn collect_locator_file_entries(files: &[Value], paths: &mut Vec<String>) {
    for file in files {
        let Some(file_obj) = file.as_object() else {
            continue;
        };
        let Some(path) = file_obj
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if let Some(lines) = format_locator_lines(file_obj, Some(file_obj)) {
            paths.push(format!("{path}:{lines}"));
        } else {
            paths.push(path.to_owned());
        }
    }
}

fn locator_ref(obj: &Map<String, Value>, meta: Option<&Map<String, Value>>) -> Option<String> {
    if let Some(output_ref) = obj.get("output_ref").and_then(Value::as_object) {
        if let Some(read_path) = output_ref
            .get("readPath")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(read_path.to_owned());
        }
        if let Some(relative) = output_ref
            .get("archiveRef")
            .and_then(|archive| archive.get("relativePath"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(relative.to_owned());
        }
    }
    locator_field_str(obj, meta, "artifactPath")
        .or_else(|| locator_field_str(obj, meta, "archivePath"))
        .map(ToOwned::to_owned)
}

fn memory_uris(obj: &Map<String, Value>, meta: Option<&Map<String, Value>>) -> Option<Vec<String>> {
    let mut uris = Vec::new();
    let collect = |items: &[Value], out: &mut Vec<String>| {
        for item in items {
            if let Some(uri) = item
                .get("uri")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && !out.iter().any(|existing| existing == uri)
            {
                out.push(uri.to_owned());
            }
        }
    };
    if let Some(cards) = obj
        .get("cards")
        .or_else(|| meta.and_then(|m| m.get("cards")))
        .and_then(Value::as_array)
    {
        collect(cards, &mut uris);
    }
    if let Some(hits) = obj
        .get("hits")
        .or_else(|| meta.and_then(|m| m.get("hits")))
        .and_then(Value::as_array)
    {
        collect(hits, &mut uris);
    }
    (!uris.is_empty()).then_some(uris)
}
