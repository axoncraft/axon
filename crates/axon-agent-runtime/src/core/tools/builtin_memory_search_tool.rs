use axon_domain::{
    ToolDefinition, ToolId, ToolOutputPolicy, ToolPermissionPolicy, ToolSchema, ToolSchemaField,
    ToolSchemaFieldKind,
};

/// 内置 memory_search tool 名称。
pub const MEMORY_SEARCH_TOOL_NAME: &str = "memory_search";
/// memory_search tool schema version；收敛 `memory_kinds` 枚举并强化多层级检索描述后升到 5。
pub const MEMORY_SEARCH_TOOL_SCHEMA_VERSION: u32 = 5;
/// memory_search tool ID。
pub const MEMORY_SEARCH_TOOL_ID: ToolId = ToolId(17);
/// memory_search tool 必填 query 字段。
pub const MEMORY_SEARCH_TOOL_QUERY_FIELD: &str = "query";
/// memory_search tool 可选 limit 字段。
pub const MEMORY_SEARCH_TOOL_LIMIT_FIELD: &str = "limit";
/// memory_search 可选 since_ms 字段。
pub const MEMORY_SEARCH_SINCE_FIELD: &str = "since_ms";
/// memory_search 可选 until_ms 字段。
pub const MEMORY_SEARCH_UNTIL_FIELD: &str = "until_ms";
/// memory_search 可选 token 预算字段。
pub const MEMORY_SEARCH_MAX_TOKENS_FIELD: &str = "max_tokens";
/// memory_search 可选模态过滤字段。
pub const MEMORY_SEARCH_MODALITY_FIELD: &str = "modality";
/// memory_search 可选记忆类型过滤字段。
pub const MEMORY_SEARCH_KINDS_FIELD: &str = "memory_kinds";
/// memory_search 支持的模态过滤枚举。
pub const MEMORY_SEARCH_MODALITIES: &[&str] = &["text", "image", "audio", "video", "document"];
/// memory_search 默认最大返回条目数。
pub const MEMORY_SEARCH_DEFAULT_LIMIT: usize = 5;

pub(crate) fn memory_search_tool_definition() -> ToolDefinition {
    let mut schema = ToolSchema::object(
        MEMORY_SEARCH_TOOL_SCHEMA_VERSION,
        [MEMORY_SEARCH_TOOL_QUERY_FIELD, crate::TOOL_INTENT_FIELD],
        vec![
            ToolSchemaField::new(
                crate::TOOL_INTENT_FIELD,
                ToolSchemaFieldKind::NonBlankString,
                crate::TOOL_INTENT_FIELD_DESCRIPTION,
            ),
            ToolSchemaField::new(
                MEMORY_SEARCH_TOOL_QUERY_FIELD,
                ToolSchemaFieldKind::NonBlankString,
                "要从长期 Memory 中检索的非空问题、决策或偏好。",
            ),
            ToolSchemaField::new(
                MEMORY_SEARCH_TOOL_LIMIT_FIELD,
                ToolSchemaFieldKind::Integer,
                "可选最大返回条目数，必须为正整数，默认 5。",
            ),
            ToolSchemaField::new(
                MEMORY_SEARCH_SINCE_FIELD,
                ToolSchemaFieldKind::Integer,
                "可选时间窗起点，单位毫秒 Unix 时间戳；与 until_ms 成对出现。未显式传时间窗时，会尝试从 query 里的相对时间词（如昨天、上周）自动推断。",
            ),
            ToolSchemaField::new(
                MEMORY_SEARCH_UNTIL_FIELD,
                ToolSchemaFieldKind::Integer,
                "可选时间窗终点，单位毫秒 Unix 时间戳；与 since_ms 成对出现，起点不得晚于终点。",
            ),
            ToolSchemaField::new(
                MEMORY_SEARCH_MAX_TOKENS_FIELD,
                ToolSchemaFieldKind::Integer,
                "可选返回摘要的最大 token 预算（最小 64），超出预算的尾部结果会被截断。",
            ),
            ToolSchemaField::new(
                MEMORY_SEARCH_MODALITY_FIELD,
                ToolSchemaFieldKind::StringEnum(MEMORY_SEARCH_MODALITIES),
                "可选模态过滤：text、image、audio、video 或 document。",
            ),
            ToolSchemaField::new(
                MEMORY_SEARCH_KINDS_FIELD,
                ToolSchemaFieldKind::StringArray,
                "可选记忆类型过滤列表：profile、preference、experience、knowledge 或 procedure。",
            ),
        ],
    );
    schema.input_schema["properties"][MEMORY_SEARCH_TOOL_LIMIT_FIELD]["minimum"] =
        serde_json::json!(1);
    schema.input_schema["properties"][MEMORY_SEARCH_MAX_TOKENS_FIELD]["minimum"] =
        serde_json::json!(64);
    schema.input_schema["properties"][MEMORY_SEARCH_KINDS_FIELD] = serde_json::json!({
        "type": "array",
        "items": {
            "type": "string",
            "enum": crate::MEMORY_WRITE_TOOL_KINDS
        },
        "minItems": 1,
        "uniqueItems": true,
        "description": "可选记忆类型过滤列表（至少 1 项且去重）：profile、preference、experience、knowledge 或 procedure。",
    });
    // 单条完整调用示例：intent 与 query 同批出现，模型不靠猜字段顺序。
    schema.input_schema["examples"] = serde_json::json!([{
        "intent": "回忆既有决策",
        "query": "仓库文档重整的偏好与约束",
        "limit": 5,
    }]);
    ToolDefinition {
        id: MEMORY_SEARCH_TOOL_ID,
        namespace: crate::AGENT_TOOL_NAMESPACE.to_owned(),
        name: MEMORY_SEARCH_TOOL_NAME.to_owned(),
        description:
            "按需执行 L1 摘要混合检索（含 1~2 跳图谱扩散）并召回相关长期记忆；L0 核心锚点（<personal-memory-context> / <workspace-memory-context>）已在稳定前缀冻结，无需重复搜索。命中返回 uri、memoryId、title、summary、triggerCue、antiPattern、graphEdgeCount、disputed、upstreamDisputed 等字段。支持 memory_kinds、modality、since_ms/until_ms 与 max_tokens 精筛，复杂问题可从多个互补视角并行调用。若命中摘要不足、graphEdgeCount > 0 或带 disputed/upstreamDisputed 标记，请用 uri 跟进调用 builtin.memory_read 读取 L2 全文与 1 跳 relatedNeighbors。检索范围是个人记忆加当前工作地点（当前工作区，同一 Git 仓库的各分支与 worktree 共享同一桶，或在 ~/.axon 里工作时的 Axon 主目录桶）。intent 是每次检索必填的一句话目的，写法见该字段描述；漏填会让整条调用被判为参数非法。"
                .to_owned(),
        schema,
        enabled: true,
        concurrency_policy: axon_domain::ToolConcurrencyPolicy::ParallelSafe,
        output_policy: ToolOutputPolicy::BoundedSummary,
        permission_policy: ToolPermissionPolicy::ReadOnly,
    }
}
