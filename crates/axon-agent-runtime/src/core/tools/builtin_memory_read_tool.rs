use axon_domain::{
    ToolDefinition, ToolId, ToolOutputPolicy, ToolPermissionPolicy, ToolSchema, ToolSchemaField,
    ToolSchemaFieldKind,
};

/// 内置 memory_read tool 名称。
pub const MEMORY_READ_TOOL_NAME: &str = "memory_read";
/// memory_read tool schema version。
pub const MEMORY_READ_TOOL_SCHEMA_VERSION: u32 = 1;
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
                "uniqueItems": true
            },
            { "type": "integer", "minimum": 1 }
        ],
        "description": "要读取的记忆 ID（单个十进制字符串、正整数或对应数组），与 uris 至少提供一个。"
    });
    schema.input_schema["examples"] = serde_json::json!([{
        "intent": "读取命中卡片全文",
        "uris": ["mem://p/note-a1b2c3"],
    }]);
    ToolDefinition {
        id: MEMORY_READ_TOOL_ID,
        namespace: crate::AGENT_TOOL_NAMESPACE.to_owned(),
        name: MEMORY_READ_TOOL_NAME.to_owned(),
        description: "按 uri 或 memoryId 读取长期记忆卡片的完整正文（L2 全文与证据）。先用 memory_search 定位摘要，再用本工具读取真正需要的少数卡片全文。uris 与 memory_ids 至少提供一个。intent 是每次读取必填的一句话目的；漏填会让整条调用被判为参数非法。".to_owned(),
        schema,
        enabled: true,
        concurrency_policy: axon_domain::ToolConcurrencyPolicy::ParallelSafe,
        output_policy: ToolOutputPolicy::BoundedSummary,
        permission_policy: ToolPermissionPolicy::ReadOnly,
    }
}
