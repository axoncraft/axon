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

#[test]
fn memory_search_read_write_schemas_match_executor_constraints() {
    let mut registry = ToolRegistry::new();
    AgentToolRegistryRuntime::register_builtin_tools(&mut registry).unwrap();

    // memory_search schema parity
    assert_eq!(
        registry
            .tool_by_qualified_name("builtin.memory_search")
            .expect("已注册")
            .schema
            .version,
        crate::MEMORY_SEARCH_TOOL_SCHEMA_VERSION
    );
    assert!(
        registry
            .validate_call_input(
                "builtin.memory_search",
                &ToolCallInput::json(json!({
                    "intent": "多条件过滤检索",
                    "query": "日志规范",
                    "memory_kinds": ["knowledge", "procedure"],
                    "modality": "text",
                    "max_tokens": 256
                }))
            )
            .is_ok()
    );
    for invalid in [
        json!({ "intent": "无效类型", "query": "x", "memory_kinds": ["unknown"] }),
        json!({ "intent": "空类型数组", "query": "x", "memory_kinds": [] }),
        json!({ "intent": "重复类型", "query": "x", "memory_kinds": ["knowledge", "knowledge"] }),
        json!({ "intent": "无效模态", "query": "x", "modality": "binary" }),
    ] {
        assert!(
            registry
                .validate_call_input("builtin.memory_search", &ToolCallInput::json(invalid))
                .is_err()
        );
    }

    // memory_read schema parity
    assert_eq!(
        registry
            .tool_by_qualified_name("builtin.memory_read")
            .expect("已注册")
            .schema
            .version,
        crate::MEMORY_READ_TOOL_SCHEMA_VERSION
    );
    assert!(
        registry
            .validate_call_input(
                "builtin.memory_read",
                &ToolCallInput::json(json!({
                    "intent": "批量共读关联卡片",
                    "uris": ["mem://w/demo/a", "mem://w/demo/b"]
                }))
            )
            .is_ok()
    );
    let eleven_uris: Vec<String> = (0..11).map(|i| format!("mem://w/demo/{i}")).collect();
    for invalid in [
        json!({ "intent": "空列表", "uris": [] }),
        json!({ "intent": "空白 URI", "uris": [""] }),
        json!({ "intent": "超过上限", "uris": eleven_uris }),
        json!({ "intent": "重复 URI", "uris": ["mem://w/demo/a", "mem://w/demo/a"] }),
    ] {
        assert!(
            registry
                .validate_call_input("builtin.memory_read", &ToolCallInput::json(invalid))
                .is_err()
        );
    }

    // memory_write schema parity
    assert!(
        registry
            .validate_call_input(
                "builtin.memory_write",
                &ToolCallInput::json(json!({
                    "intent": "写入带图谱联结的规范",
                    "kind": "knowledge",
                    "title": "日志规范",
                    "trigger_cue": "新增微服务接口时",
                    "summary": "使用结构化 JSON 日志",
                    "evidence": "已验证",
                    "tags": ["logging", "arch"],
                    "modality": "text",
                    "palace_loci": ["route:code-review#step1"],
                    "depends_on": ["mem://w/demo/base"],
                    "caused_by": ["mem://w/demo/root"],
                    "derived_from": ["mem://w/demo/src"],
                    "context_uris": ["mem://w/demo/ctx"]
                }))
            )
            .is_ok()
    );
    let eleven_tags: Vec<String> = (0..11).map(|i| format!("t{i}")).collect();
    for invalid in [
        json!({
            "intent": "无效模态",
            "kind": "knowledge",
            "title": "t",
            "trigger_cue": "c",
            "summary": "s",
            "evidence": "e",
            "modality": "binary"
        }),
        json!({
            "intent": "空白依赖",
            "kind": "knowledge",
            "title": "t",
            "trigger_cue": "c",
            "summary": "s",
            "evidence": "e",
            "depends_on": [""]
        }),
        json!({
            "intent": "超量标签",
            "kind": "knowledge",
            "title": "t",
            "trigger_cue": "c",
            "summary": "s",
            "evidence": "e",
            "tags": eleven_tags
        }),
    ] {
        assert!(
            registry
                .validate_call_input("builtin.memory_write", &ToolCallInput::json(invalid))
                .is_err()
        );
    }
}
