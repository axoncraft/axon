use axon_domain::{
    ToolDefinition, ToolId, ToolOutputPolicy, ToolPermissionPolicy, ToolSchema, ToolSchemaField,
    ToolSchemaFieldKind,
};

/// 内置 memory_write tool 名称。
pub const MEMORY_WRITE_TOOL_NAME: &str = "memory_write";
/// memory_write tool schema version；收敛数组/模态约束并修正安全门禁描述后升到 12。
pub const MEMORY_WRITE_TOOL_SCHEMA_VERSION: u32 = 12;
/// memory_write tool ID。
pub const MEMORY_WRITE_TOOL_ID: ToolId = ToolId(19);
/// memory_write 记忆类型字段。
pub const MEMORY_WRITE_TOOL_KIND_FIELD: &str = "kind";
/// memory_write 稳定结论字段。
pub const MEMORY_WRITE_TOOL_SUMMARY_FIELD: &str = "summary";
/// memory_write 验证证据字段。
pub const MEMORY_WRITE_TOOL_EVIDENCE_FIELD: &str = "evidence";
/// memory_write 被替代 Memory ID 字段。
pub const MEMORY_WRITE_TOOL_SUPERSEDES_IDS_FIELD: &str = "supersedes_memory_ids";
/// 卡片短标题（必填，≤24 字）。
pub const MEMORY_WRITE_TOOL_TITLE_FIELD: &str = "title";
/// 触发场景线索（必填，≤60 字）。
pub const MEMORY_WRITE_TOOL_TRIGGER_CUE_FIELD: &str = "trigger_cue";
/// 反模式/禁用做法（可选，≤120 字）。
pub const MEMORY_WRITE_TOOL_ANTI_PATTERN_FIELD: &str = "anti_pattern";
/// 可选分类标签列表。
pub const MEMORY_WRITE_TOOL_TAGS_FIELD: &str = "tags";
/// 可选补充正文（L2 全文细节）。
pub const MEMORY_WRITE_TOOL_BODY_FIELD: &str = "body";
/// 是否原地修订目标卡片（布尔）。
pub const MEMORY_WRITE_TOOL_REVISE_IN_PLACE_FIELD: &str = "revise_in_place";
/// 是否作为 Palace 强锚点（布尔）。
pub const MEMORY_WRITE_TOOL_PALACE_ANCHOR_FIELD: &str = "palace_anchor";
/// 依赖的卡片 URI 列表。
pub const MEMORY_WRITE_TOOL_DEPENDS_ON_FIELD: &str = "depends_on";
/// 因果来源卡片 URI 列表。
pub const MEMORY_WRITE_TOOL_CAUSED_BY_FIELD: &str = "caused_by";
/// 派生来源卡片 URI 列表。
pub const MEMORY_WRITE_TOOL_DERIVED_FROM_FIELD: &str = "derived_from";
/// 记忆宫殿巡检路线锚点列表。
pub const MEMORY_WRITE_TOOL_PALACE_LOCI_FIELD: &str = "palace_loci";
/// 卡片主模态字段。
pub const MEMORY_WRITE_TOOL_MODALITY_FIELD: &str = "modality";
/// 本轮已采纳的上下文记忆 URI 列表（写后自动关联）。
pub const MEMORY_WRITE_TOOL_CONTEXT_URIS_FIELD: &str = "context_uris";
/// memory_write 支持的通用记忆类型。
pub const MEMORY_WRITE_TOOL_KINDS: &[&str] = &[
    "profile",
    "preference",
    "experience",
    "knowledge",
    "procedure",
];

pub(crate) fn memory_write_tool_definition() -> ToolDefinition {
    let mut schema = ToolSchema::object(
        MEMORY_WRITE_TOOL_SCHEMA_VERSION,
        [
            MEMORY_WRITE_TOOL_KIND_FIELD,
            MEMORY_WRITE_TOOL_SUMMARY_FIELD,
            MEMORY_WRITE_TOOL_EVIDENCE_FIELD,
            MEMORY_WRITE_TOOL_TITLE_FIELD,
            MEMORY_WRITE_TOOL_TRIGGER_CUE_FIELD,
            crate::TOOL_INTENT_FIELD,
        ],
        vec![
            ToolSchemaField::new(
                crate::TOOL_INTENT_FIELD,
                ToolSchemaFieldKind::NonBlankString,
                crate::TOOL_INTENT_FIELD_DESCRIPTION,
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_KIND_FIELD,
                ToolSchemaFieldKind::StringEnum(MEMORY_WRITE_TOOL_KINDS),
                "记忆类型：profile、preference、experience、knowledge 或 procedure。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_SUMMARY_FIELD,
                ToolSchemaFieldKind::NonBlankString,
                "非空、可跨会话复用的稳定结论摘要（≤160 tokens）；长细节与证据写 evidence/body。明文密钥、Token、密码与私钥会被准入门禁拒绝（SecretRejected），只可记录环境变量名、配置路径或脱敏定位。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_EVIDENCE_FIELD,
                ToolSchemaFieldKind::NonBlankString,
                "非空支撑证据：用户明确表达、当前事实或可审计验证摘要。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_SUPERSEDES_IDS_FIELD,
                ToolSchemaFieldKind::IntegerArray,
                "可选单个正整数或十进制字符串 ID，或对应数组；大于 Provider 安全整数范围的 ID 必须使用十进制字符串；仅当新结论明确使已召回的旧记忆失效或错误时填写。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_TITLE_FIELD,
                ToolSchemaFieldKind::NonBlankString,
                "必填卡片短标题（≤24 字），便于浏览与检索命中展示。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_TRIGGER_CUE_FIELD,
                ToolSchemaFieldKind::NonBlankString,
                "必填触发场景线索（≤60 字）：在什么任务、报错或语境下应该想到这条记忆。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_ANTI_PATTERN_FIELD,
                ToolSchemaFieldKind::String,
                "可选反模式/禁用做法（≤120 字）：执行本卡结论时必须避免的错误做法或误区；写入时会与该作用域已有反模式比对拦截，并参与关键词召回。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_TAGS_FIELD,
                ToolSchemaFieldKind::NonBlankStringArray,
                "可选分类标签数组（最多 10 个去重非空项，每个不超过 32 字符）。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_BODY_FIELD,
                ToolSchemaFieldKind::String,
                "可选补充正文：写入卡片正文供 memory_read 读取全文，不会直接塞进 memory_search 摘要。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_REVISE_IN_PLACE_FIELD,
                ToolSchemaFieldKind::Boolean,
                "可选布尔值：true 表示原地修订 supersedes_memory_ids 中的第一条卡片（保持同一 memory_id，要求同 kind 且同作用域）。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_PALACE_ANCHOR_FIELD,
                ToolSchemaFieldKind::Boolean,
                "可选布尔值：true 表示设为 Palace 强锚点（低衰减、Token 背包保底，并纳入 Workspace L0 <workspace-memory-context> 稳定快照）。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_DEPENDS_ON_FIELD,
                ToolSchemaFieldKind::NonBlankStringArray,
                "可选依赖的卡片 URI 列表（mem://...，非空且去重），用于 CSR 图谱多跳扩散与联动召回。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_CAUSED_BY_FIELD,
                ToolSchemaFieldKind::NonBlankStringArray,
                "可选因果来源卡片 URI 列表（mem://...，非空且去重）。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_DERIVED_FROM_FIELD,
                ToolSchemaFieldKind::NonBlankStringArray,
                "可选派生来源卡片 URI 列表（mem://...，非空且去重）。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_PALACE_LOCI_FIELD,
                ToolSchemaFieldKind::NonBlankStringArray,
                "可选记忆宫殿巡检路线锚点列表（例如 route:code-review#step1，非空且去重），命中路线时获得召回加权并纳入 L0 锚点快照。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_MODALITY_FIELD,
                ToolSchemaFieldKind::StringEnum(crate::MEMORY_SEARCH_MODALITIES),
                "可选主模态：text、image、audio、video 或 document。",
            ),
            ToolSchemaField::new(
                MEMORY_WRITE_TOOL_CONTEXT_URIS_FIELD,
                ToolSchemaFieldKind::NonBlankStringArray,
                "可选本轮已采纳的上下文记忆 URI 列表（mem://...，非空且去重），写入后自动建立关联。",
            ),
        ],
    );
    schema.input_schema["properties"][MEMORY_WRITE_TOOL_TAGS_FIELD]["maxItems"] =
        serde_json::json!(10);
    for arr_field in [
        MEMORY_WRITE_TOOL_TAGS_FIELD,
        MEMORY_WRITE_TOOL_DEPENDS_ON_FIELD,
        MEMORY_WRITE_TOOL_CAUSED_BY_FIELD,
        MEMORY_WRITE_TOOL_DERIVED_FROM_FIELD,
        MEMORY_WRITE_TOOL_PALACE_LOCI_FIELD,
        MEMORY_WRITE_TOOL_CONTEXT_URIS_FIELD,
    ] {
        schema.input_schema["properties"][arr_field]["uniqueItems"] = serde_json::json!(true);
    }
    schema.input_schema["properties"][MEMORY_WRITE_TOOL_SUPERSEDES_IDS_FIELD] = serde_json::json!({
        "anyOf": [
            {
                "type": "string",
                "pattern": "^[1-9][0-9]*$"
            },
            {
                "type": "array",
                "items": {
                    "anyOf": [
                        {
                            "type": "string",
                            "pattern": "^[1-9][0-9]*$"
                        },
                        { "type": "integer", "minimum": 1 }
                    ]
                },
                "uniqueItems": true
            },
            { "type": "integer", "minimum": 1 }
        ],
        "description": "可选单个正整数或十进制字符串 ID，或对应数组；大于 Provider 安全整数范围的 ID 必须使用十进制字符串。仅当新结论明确使同类型、同作用域的已召回旧记忆失效时填写，替代后下游 depends_on/caused_by 引用会自动级联重定向到新卡；相关但不矛盾的记忆不得替代。",
        "examples": ["8079221640628927909", [42, "8079221640628927909"]]
    });
    // 写记忆的字段最多：一条完整调用示例固定形状，intent、正文与图谱关联同批出现。
    schema.input_schema["examples"] = serde_json::json!([{
        "intent": "固化并行开发纪律",
        "kind": "preference",
        "summary": "并行改动必须隔离工作树，合并前跑全仓门禁",
        "evidence": "用户 2026-11-12 明确要求",
        "title": "并行改动隔离工作树",
        "trigger_cue": "多会话并行改同一仓库、准备合并或提交前",
        "anti_pattern": "多个 cargo test 并行直连真实 ~/.axon 抢租约与写锁",
        "depends_on": ["mem://p/note-a1b2c3"],
    }]);
    ToolDefinition {
        id: MEMORY_WRITE_TOOL_ID,
        namespace: crate::AGENT_TOOL_NAMESPACE.to_owned(),
        name: MEMORY_WRITE_TOOL_NAME.to_owned(),
        description: "仅在当前任务得到有证据、可跨会话复用的稳定结论时写入长期记忆。作用域固定：profile 与 preference 写入个人记忆；experience、knowledge 与 procedure 写入当前工作地点（当前工作区，同一 Git 仓库的各分支与 worktree 共享同一桶；以及在 ~/.axon 里写作时固定的 Axon 主目录桶），不得因为位于主目录就降级成个人记忆。写前会执行敏感凭据拦截（明文密钥、Token、密码与私钥会被 SecretRejected 拒绝，请改写环境变量名或配置路径）以及近似重复、反模式冲突与极性矛盾预检；命中冲突时请改用 supersedes_memory_ids（同类型同作用域，自动级联重定向下游边）或 revise_in_place: true 原地修订。关联旧卡时填写 depends_on / caused_by / derived_from / context_uris，便于后续多跳图谱联动检索。intent 是每次写入必填的一句话目的，写法见该字段描述；漏填会让整条调用被判为参数非法。".to_owned(),
        schema,
        enabled: true,
        concurrency_policy: axon_domain::ToolConcurrencyPolicy::Exclusive,
        output_policy: ToolOutputPolicy::BoundedSummary,
        permission_policy: ToolPermissionPolicy::GovernedWrite,
    }
}
