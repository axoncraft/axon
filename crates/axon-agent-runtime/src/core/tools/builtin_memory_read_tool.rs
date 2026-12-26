use axon_domain::{
    ToolDefinition, ToolId, ToolOutputPolicy, ToolPermissionPolicy, ToolSchema, ToolSchemaField,
    ToolSchemaFieldKind,
};

/// 内置 memory_read tool 名称。
pub const MEMORY_READ_TOOL_NAME: &str = "memory_read";
/// memory_read tool schema version；收敛数组上限并强化多跳联动描述后升到 2。
pub const MEMORY_READ_TOOL_SCHEMA_VERSION: u32 = 2;
/// memory_read tool ID。
pub const MEMORY_READ_TOOL_ID: ToolId = ToolId(66);
/// 按规范 URI 读取字段。
pub const MEMORY_READ_URIS_FIELD: &str = "uris";
/// 按十进制 Memory ID 读取字段。
pub const MEMORY_READ_MEMORY_IDS_FIELD: &str = "memory_ids";

pub(crate) fn memory_read_tool_definition() -> ToolDefinition {
    let mut schema = ToolSchema::object(
        MEMORY_READ_TOOL_SCHEMA_VERSION,
        [crate::TOOL_INTENT_FIELD],
        vec![
            ToolSchemaField::new(
                crate::TOOL_INTENT_FIELD,
                ToolSchemaFieldKind::NonBlankString,
                crate::TOOL_INTENT_FIELD_DESCRIPTION,
            ),
            ToolSchemaField::new(
                MEMORY_READ_URIS_FIELD,
                ToolSchemaFieldKind::NonBlankStringArray,
                "要读取的卡片规范 URI 列表（取自 memory_search 返回的 uri 字段），与 memory_ids 至少提供一个。",
            ),
            ToolSchemaField::new(
                MEMORY_READ_MEMORY_IDS_FIELD,
                ToolSchemaFieldKind::IntegerArray,
                "要读取的记忆 ID（十进制字符串或正整数数组），与 uris 至少提供一个。",
            ),
        ],
    );
    schema.input_schema["properties"][MEMORY_READ_URIS_FIELD] = serde_json::json!({
        "type": "array",
        "items": { "type": "string", "pattern": r"\S" },
        "minItems": 1,
        "maxItems": 10,
        "uniqueItems": true,
        "description": "要读取的卡片规范 URI 列表（取自 memory_search 的 uri 或上次 memory_read 的 relatedNeighbors[].targetUri）；与 memory_ids 合计单次最多 10 张，至少提供一个。",
    });
    schema.input_schema["properties"][MEMORY_READ_MEMORY_IDS_FIELD] = serde_json::json!({
        "anyOf": [
            { "type": "string", "pattern": "^[1-9][0-9]*$" },
            {
                "type": "array",
                "items": {
                    "anyOf": [
                        { "type": "string", "pattern": "^[1-9][0-9]*$" },
                        { "type": "integer", "minimum": 1 }
                    ]
                },
                "minItems": 1,
                "maxItems": 10,
                "uniqueItems": true
            },
            { "type": "integer", "minimum": 1 }
        ],
        "description": "要读取的记忆 ID（单个十进制字符串、正整数或最多 10 项的去重数组）；与 uris 合计单次最多 10 张，至少提供一个。"
    });
    schema.input_schema["examples"] = serde_json::json!([{
        "intent": "读取命中卡片全文及关联邻居",
        "uris": ["mem://w/demo/note-a1b2c3", "mem://w/demo/note-d4e5f6"],
    }]);
    ToolDefinition {
        id: MEMORY_READ_TOOL_ID,
        namespace: crate::AGENT_TOOL_NAMESPACE.to_owned(),
        name: MEMORY_READ_TOOL_NAME.to_owned(),
        description: "按 uri 或 memoryId 读取长期记忆卡片的 L2 全文与关联图谱：返回完整 summary、evidence、body（单卡上限 32K 字符）、disputed、upstreamDisputed、supersededByUri、graphEdgeCount 及 1 跳 relatedNeighbors（edgeType、targetUri、summary）。多跳联动流程：先用 memory_search 定位种子卡片（或沿用换窗骨架里的 URI），把相关多卡放入同一次 memory_read 批量共读（单次合计最多 10 张，既省往返又强化共激活联结），再按需沿 relatedNeighbors[].targetUri 或 supersededByUri 追加读取前置依赖、因果根因与替代链。uris 与 memory_ids 至少提供一个。intent 是每次读取必填的一句话目的；漏填会让整条调用被判为参数非法。".to_owned(),
        schema,
        enabled: true,
        concurrency_policy: axon_domain::ToolConcurrencyPolicy::ParallelSafe,
        output_policy: ToolOutputPolicy::BoundedSummary,
        permission_policy: ToolPermissionPolicy::ReadOnly,
    }
}
