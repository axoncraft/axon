use super::*;
use axon_domain::ToolCallInput;

/// title 与 trigger_cue 是记忆卡片的必填字段，schema 版本须与常量同步。
#[test]
fn memory_write_schema_requires_title_and_trigger_cue() {
    let mut registry = ToolRegistry::new();
    AgentToolRegistryRuntime::register_builtin_tools(&mut registry).unwrap();

    assert!(
        registry
            .validate_call_input(
                "builtin.memory_write",
                &ToolCallInput::json(json!({
                    "kind": "experience",
                    "summary": "稳定结论",
                    "evidence": "已验证",
                    "intent": "缺少标题与触发线索"
                }))
            )
            .is_err(),
        "title 与 trigger_cue 为必填字段"
    );
    assert_eq!(
        registry
            .tool_by_qualified_name("builtin.memory_write")
            .expect("已注册")
            .schema
            .version,
        crate::MEMORY_WRITE_TOOL_SCHEMA_VERSION
    );
}
