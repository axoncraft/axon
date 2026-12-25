//! 记忆管理 Gateway 契约测试（Markdown 卡片内核 + 11 条路由）。

use std::path::PathBuf;

use axon_config::{AxonConfig, ConfigLoader};
use serde_json::{Value, json};

use super::*;

fn test_adapter(name: &str) -> (MemoryHttpAdapter, PathBuf) {
    let root = axon_test_support::test_temp_root().join(format!(
        "memory-http-{name}-{}-{}",
        std::process::id(),
        axon_time::unix_now_ms()
    ));
    std::fs::create_dir_all(&root).expect("创建测试根");
    let config_path = root.join("config.toml");
    let mut config = AxonConfig::default();
    config.memory.embedding.enabled = false;
    ConfigLoader::save_to_path(&config_path, &config).expect("写测试配置");
    (MemoryHttpAdapter::new(&root, &config_path), root)
}

fn call(
    adapter: &MemoryHttpAdapter,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: &Value,
) -> (u16, Value) {
    let bytes = if body.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(body).unwrap_or_default()
    };
    let response = adapter
        .handle_request(method, path, query, &bytes)
        .expect("路由应命中");
    let value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    (response.status, value)
}

#[test]
fn memory_http_routes_cover_write_list_revise_govern_and_delete() {
    let (adapter, root) = test_adapter("routes-full");
    let ws = root.join("project-a");
    std::fs::create_dir_all(&ws).expect("创建工作区目录");

    // 1. 写 Personal preference
    let (status, pref) = call(
        &adapter,
        "POST",
        "/api/v1/memory",
        None,
        &json!({
            "memoryKind": "preference",
            "summary": "回复要简短利落",
            "evidence": "用户明确要求",
            "title": "简短偏好",
            "tags": ["style"],
        }),
    );
    assert_eq!(status, 200, "写 preference 失败: {pref}");
    let pref_id = pref["records"][0]["memoryId"]
        .as_str()
        .expect("memoryId")
        .to_owned();

    // 2. 写 Workspace knowledge
    let (status, knowledge) = call(
        &adapter,
        "POST",
        "/api/v1/memory",
        None,
        &json!({
            "memoryKind": "knowledge",
            "summary": "构建命令是 cargo build --release",
            "evidence": "实测通过",
            "workspacePath": ws.to_string_lossy(),
            "body": "完整构建说明段落",
        }),
    );
    assert_eq!(status, 200, "写 knowledge 失败: {knowledge}");
    let know_id = knowledge["records"][0]["memoryId"]
        .as_str()
        .expect("memoryId")
        .to_owned();
    assert_ne!(pref_id, know_id);

    // 3. scopes 与 list
    let (status, scopes) = call(&adapter, "GET", "/api/v1/memory/scopes", None, &Value::Null);
    assert_eq!(status, 200);
    let scopes_arr = scopes["scopes"].as_array().expect("scopes array");
    assert!(scopes_arr.iter().any(|s| s["scope"] == "personal"));
    let ws_scope_opt = scopes_arr
        .iter()
        .find(|s| s["scopeKind"] == "workspace")
        .expect("workspace scope");
    let ws_scope_val = ws_scope_opt["scope"]
        .as_str()
        .expect("scope string")
        .to_owned();
    assert!(ws_scope_val.starts_with("workspace:"));

    let (status, all_list) = call(&adapter, "GET", "/api/v1/memory", None, &Value::Null);
    assert_eq!(status, 200);
    assert!(
        all_list["records"].as_array().is_some_and(|r| r.len() >= 2),
        "默认 kind 应允许全部类型: {all_list}"
    );

    let query = format!(
        "scope={}",
        url::form_urlencoded::byte_serialize(ws_scope_val.as_bytes()).collect::<String>()
    );
    let (status, ws_list) = call(
        &adapter,
        "GET",
        "/api/v1/memory",
        Some(&query),
        &Value::Null,
    );
    assert_eq!(status, 200);
    let ws_records = ws_list["records"].as_array().expect("records array");
    assert_eq!(
        ws_records.len(),
        1,
        "按 scope=workspace:<ns> 过滤应只命中本库: {ws_list}"
    );
    assert_eq!(ws_records[0]["memoryId"].as_str(), Some(know_id.as_str()));

    // 4. 详情与原地修订
    let (status, detail) = call(
        &adapter,
        "GET",
        &format!("/api/v1/memory/{know_id}"),
        None,
        &Value::Null,
    );
    assert_eq!(status, 200);
    assert_eq!(detail["record"]["body"].as_str(), Some("完整构建说明段落"));

    let (status, revised) = call(
        &adapter,
        "POST",
        "/api/v1/memory",
        None,
        &json!({
            "memoryKind": "knowledge",
            "summary": "构建命令改为 cargo build --release --locked",
            "evidence": "门禁要求 --locked",
            "reviseInPlace": true,
            "supersedesMemoryIds": [know_id],
            "body": "更新后的正文",
        }),
    );
    assert_eq!(status, 200, "原地修订失败: {revised}");
    assert_eq!(
        revised["records"][0]["memoryId"].as_str(),
        Some(know_id.as_str()),
        "原地修订必须保持同 memoryId"
    );
    let (_, detail2) = call(
        &adapter,
        "GET",
        &format!("/api/v1/memory/{know_id}"),
        None,
        &Value::Null,
    );
    assert_eq!(
        detail2["record"]["memorySummary"].as_str(),
        Some("构建命令改为 cargo build --release --locked")
    );
    assert_eq!(detail2["record"]["body"].as_str(), Some("更新后的正文"));

    // 5. 替代写入（默认 reviseInPlace=false）
    let (status, replaced) = call(
        &adapter,
        "POST",
        &format!("/api/v1/memory/{know_id}"),
        None,
        &json!({
            "memoryKind": "knowledge",
            "summary": "新卡替代旧构建命令结论",
            "evidence": "变更记录",
            "workspacePath": ws.to_string_lossy(),
        }),
    );
    assert_eq!(status, 200, "替代写入失败: {replaced}");
    let new_id = replaced["records"][0]["memoryId"]
        .as_str()
        .expect("new memoryId")
        .to_owned();
    assert_ne!(new_id, know_id);
    let (old_status, old_detail) = call(
        &adapter,
        "GET",
        &format!("/api/v1/memory/{know_id}"),
        None,
        &Value::Null,
    );
    assert_eq!(old_status, 200, "旧卡详情读取失败: {old_detail}");
    assert!(
        old_detail["record"]["supersededBy"].is_string()
            || old_detail["record"]["archivedAtMs"].is_number(),
        "旧卡应带替代或归档标记: {old_detail}"
    );

    // 6. 归档 / 取消归档 / stats
    let (status, _) = call(
        &adapter,
        "POST",
        &format!("/api/v1/memory/{pref_id}/archive"),
        None,
        &Value::Null,
    );
    assert_eq!(status, 200);
    let (_, stats_arch) = call(
        &adapter,
        "GET",
        "/api/v1/memory/stats",
        Some("status=archived"),
        &Value::Null,
    );
    let (_, archived_list) = call(
        &adapter,
        "GET",
        "/api/v1/memory",
        Some("status=archived&limit=50"),
        &Value::Null,
    );
    assert_eq!(
        stats_arch["totalRecords"].as_u64(),
        Some(2),
        "旧卡被替代和手动归档都应计入 archived: {stats_arch}; archivedList={archived_list}"
    );
    let (status, _) = call(
        &adapter,
        "POST",
        &format!("/api/v1/memory/{pref_id}/unarchive"),
        None,
        &Value::Null,
    );
    assert_eq!(status, 200);

    // 7. 跨类型替代拒绝且不产生半批写入
    let (status, _) = call(
        &adapter,
        "POST",
        "/api/v1/memory",
        None,
        &json!([
            {"memoryKind": "knowledge", "summary": "这条不该落盘", "evidence": "e", "workspacePath": ws.to_string_lossy()},
            {"memoryKind": "procedure", "summary": "类型不一致替代", "evidence": "e", "supersedesMemoryIds": [pref_id], "workspacePath": ws.to_string_lossy()}
        ]),
    );
    assert_eq!(status, 400);

    // 8. 遗忘（移入回收站）与永久删除
    let (status, forgotten) = call(
        &adapter,
        "POST",
        &format!("/api/v1/memory/{pref_id}/forget"),
        None,
        &Value::Null,
    );
    assert_eq!(status, 200);
    assert_eq!(forgotten["status"].as_str(), Some("memory_forgotten"));
    assert!(root.join("memory").join(".trash").is_dir());

    let (status, _) = call(
        &adapter,
        "DELETE",
        &format!("/api/v1/memory/{new_id}"),
        None,
        &Value::Null,
    );
    assert_eq!(status, 200);
    let (status, _) = call(
        &adapter,
        "GET",
        &format!("/api/v1/memory/{new_id}"),
        None,
        &Value::Null,
    );
    assert_eq!(status, 404);
}

#[test]
fn home_directory_writes_land_in_axon_home_bucket() {
    let (adapter, root) = test_adapter("home-bucket");
    let folder = root.join("data");
    std::fs::create_dir_all(&folder).expect("创建主目录子文件夹");
    let (status, receipt) = call(
        &adapter,
        "POST",
        "/api/v1/memory",
        None,
        &json!({
            "memoryKind": "knowledge",
            "summary": "Axon 主目录经验沉淀",
            "evidence": "实测记录",
            "workspacePath": folder.to_string_lossy(),
        }),
    );
    assert_eq!(status, 200, "{receipt}");
    let (_, scopes) = call(&adapter, "GET", "/api/v1/memory/scopes", None, &Value::Null);
    assert!(
        scopes["scopes"].as_array().is_some_and(|arr| arr
            .iter()
            .any(|s| s["namespaceRef"] == "workspace:axon-home")),
        "Home 内写入必须落在 workspace:axon-home 桶: {scopes}"
    );
    assert!(root.join("workspace-memory").join("cards").exists());
}
