//! 记忆管理 Gateway 的请求行解析与对外行视图。

use axon_memory::MemoryCardRecord;
use serde::Deserialize;
use serde_json::{Value, json};

/// 单条写入请求。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct MemoryWriteItem {
    /// 五值稳定类型。
    pub memory_kind: String,
    /// 记忆摘要。
    pub summary: String,
    /// 证据。
    pub evidence: String,
    /// 仓库记忆必填的文件夹目录；Personal 类型不得提供。
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// 替代目标 id 列表（十进制字符串或数字）。
    #[serde(default, deserialize_with = "de_memory_ids")]
    pub supersedes_memory_ids: Vec<String>,
    /// 可选短标题。
    #[serde(default)]
    pub title: Option<String>,
    /// 可选触发场景线索。
    #[serde(default)]
    pub trigger_cue: Option<String>,
    /// 可选反模式/禁用做法。
    #[serde(default)]
    pub anti_pattern: Option<String>,
    /// 可选标签列表。
    #[serde(default)]
    pub tags: Vec<String>,
    /// 可选补充正文。
    #[serde(default)]
    pub body: Option<String>,
    /// 依赖卡片 URI 列表。
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// 因果来源卡片 URI 列表。
    #[serde(default)]
    pub caused_by: Vec<String>,
    /// 派生来源卡片 URI 列表。
    #[serde(default)]
    pub derived_from: Vec<String>,
    /// 是否设为 Palace 强锚点。
    #[serde(default)]
    pub palace_anchor: bool,
    /// 记忆宫殿巡检路线锚点列表。
    #[serde(default)]
    pub palace_loci: Vec<String>,
    /// 主模态。
    #[serde(default)]
    pub modality: Option<String>,
    /// 默认 false：替代为新卡并 supersede 旧卡；true：原地修改同一 memoryId。
    #[serde(default)]
    pub revise_in_place: bool,
}

fn de_memory_ids<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let values = Option::<Vec<serde_json::Value>>::deserialize(deserializer)?.unwrap_or_default();
    values
        .into_iter()
        .map(|value| match value {
            serde_json::Value::String(text) => Ok(text),
            serde_json::Value::Number(number) => Ok(number.to_string()),
            _ => Err(serde::de::Error::custom(
                "supersedesMemoryIds 必须是十进制 id 字符串或数字",
            )),
        })
        .collect()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MemoryWriteBatch {
    records: Vec<MemoryWriteItem>,
}

/// 请求体解析失败。
#[derive(Debug)]
pub(crate) struct WriteBodyError(pub String);

/// 解析写入请求体：支持单条对象、`{"records": [...]}` 与裸数组三种形态。
pub(crate) fn parse_write_body(body: &[u8]) -> Result<Vec<MemoryWriteItem>, WriteBodyError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|error| WriteBodyError(format!("Memory 写入请求不是合法 JSON：{error}")))?;
    match value {
        Value::Array(_) => serde_json::from_value::<Vec<MemoryWriteItem>>(value)
            .map_err(|error| WriteBodyError(format!("Memory 写入请求无效：{error}"))),
        Value::Object(ref map) if map.contains_key("records") => {
            serde_json::from_value::<MemoryWriteBatch>(value)
                .map(|batch| batch.records)
                .map_err(|error| WriteBodyError(format!("Memory 写入请求无效：{error}")))
        }
        Value::Object(_) => serde_json::from_value::<MemoryWriteItem>(value)
            .map(|item| vec![item])
            .map_err(|error| WriteBodyError(format!("Memory 写入请求无效：{error}"))),
        _ => Err(WriteBodyError(
            "Memory 写入请求必须是对象、数组或 records 包装体".to_owned(),
        )),
    }
}

/// 构造对外记忆行视图；字段名与前端 `MemoryRecord` TS 类型严格对齐。
pub(crate) fn memory_view(record: &MemoryCardRecord, include_full: bool) -> Value {
    let summary = record
        .record
        .source_trace
        .as_ref()
        .map(|source| source.summary.clone());
    let evidence = if include_full {
        record.evidence.clone()
    } else {
        record.evidence.chars().take(500).collect::<String>()
    };
    let mut view = serde_json::json!({
        "memoryId": record.record.id.0.to_string(),
        "memoryKind": record.memory_kind.as_str(),
        "state": if record.superseded {
            "superseded"
        } else if record.archived_at_ms.is_some() {
            "archived"
        } else {
            "active"
        },
        "memorySummary": summary,
        "contentRef": record.record.content_ref,
        "uri": record.uri,
        "title": record.title,
        "triggerCue": record.trigger_cue,
        "antiPattern": record.anti_pattern,
        "tags": record.tags,
        "evidence": evidence,
        "createdAtMs": record.created_at_ms,
        "updatedAtMs": record.updated_at_ms,
        "lastActiveAtMs": record.last_active_at_ms,
        "archivedAtMs": record.archived_at_ms,
        "confidenceBasisPoints": record.confidence_basis_points,
        "importanceBasisPoints": record.importance_basis_points,
        "decayedScoreBasisPoints": record.decayed_score_basis_points,
        "halfLifeDays": record.half_life_days,
        "scope": record.scope,
        "namespaceRef": record.namespace_ref,
        "supersededBy": record.superseded_by_id.map(|id| id.to_string()),
        "supersededByUri": record.superseded_by_uri,
        "relativePath": record.relative_path,
        "disputed": record.disputed,
        "upstreamDisputed": record.upstream_disputed,
        "palaceAnchor": record.palace_anchor,
        "palaceLoci": record.palace_loci,
        "modality": record.modality,
        "unreferencedStreak": record.unreferenced_streak,
    });
    if include_full && let Some(map) = view.as_object_mut() {
        map.insert("body".to_owned(), Value::String(record.body.clone()));
    }
    view
}

pub(crate) fn mini_card_json(card: &axon_memory::MemoryCard) -> Value {
    json!({
        "memoryId": card.card_id.to_string(),
        "uri": card.uri,
        "title": card.title,
        "summary": card.summary,
        "memoryKind": card.kind.as_str(),
        "archived": card.archived,
        "updatedAtMs": card.updated_at_ms,
    })
}
