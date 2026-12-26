//! 新版 Markdown 卡片记忆 CLI 闭环测试（Personal/Workspace 隔离、检索、归档、遗忘与导出 zip）。

use std::fs;
use std::path::{Path, PathBuf};

use axon_config::{AxonConfig, ConfigLoader};
use axon_domain::MemoryKind;
use serde_json::Value;

use super::cli_test_helpers::test_root;
use crate::OutputFormat;
use crate::memory_commands::{
    MemoryArchiveCommand, MemoryCommand, MemoryConsolidateCommand, MemoryDoctorCommand,
    MemoryExportCommand, MemoryForgetCommand, MemoryInspectCommand, MemoryListCommand,
    MemoryQualityCommand, MemorySearchCommand, MemorySubcommand, run_memory,
};

struct CliFixture {
    root: PathBuf,
    axon_root: PathBuf,
    config_path: PathBuf,
    workspace: PathBuf,
}

fn fixture(name: &str) -> CliFixture {
    let root = test_root(&format!("mem-cli-{name}"));
    // 父目录不能叫 `.axon`，否则 runtime_axon_root_path 会解析到共享的 AXON_RUNTIME_ROOT。
    let axon_root = root.join("case-axon");
    fs::create_dir_all(&axon_root).expect("创建隔离 axon_root");
    let config_path = axon_root.join("config.toml");
    let mut config = AxonConfig::default();
    config.memory.embedding.enabled = false;
    ConfigLoader::save_to_path(&config_path, &config).expect("写配置");
    let workspace = root.join("repo");
    fs::create_dir_all(&workspace).expect("创建工作区目录");
    CliFixture {
        root,
        axon_root,
        config_path,
        workspace,
    }
}

fn run_cmd(fixture: &CliFixture, sub: MemorySubcommand) -> (u8, Value, String) {
    let command = MemoryCommand { command: Some(sub) };
    let result = run_memory(&command, OutputFormat::Json, Some(&fixture.config_path));
    let value = serde_json::from_str(&result.stdout).unwrap_or(Value::Null);
    (result.exit_code, value, result.stderr)
}

#[test]
fn personal_and_workspace_cards_flow_through_cli_commands() {
    let fixture = fixture("full-cycle");
    let personal_id = seed_personal_card(&fixture);
    let ws_str = fixture.workspace.to_string_lossy().into_owned();
    let ws_id = seed_workspace_card(&fixture, &ws_str);
    assert_ne!(personal_id, ws_id, "Personal 与 Workspace 卡不得同 ID");

    let (code, stats, stderr) = run_cmd(&fixture, MemorySubcommand::Stats);
    assert_eq!(code, 0, "stats 失败: {stderr}");
    assert!(stats["activeRecords"].as_u64().unwrap_or(0) >= 2);

    let (code, search, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Search(MemorySearchCommand {
            query: "install-from-source".to_owned(),
            limit: Some(10),
            memory_kind: None,
            namespace: None,
            images: Vec::new(),
modality: None,
        }),
    );
    assert_eq!(code, 0, "search 失败: {stderr}");
    assert!(
        search["hits"]
            .as_array()
            .is_some_and(|hits| !hits.is_empty()),
        "默认检索应命中已写入的卡片: {search}"
    );

    let ws_ns = axon_memory::memory_scope_refs_in_axon_root(&fixture.workspace, &fixture.axon_root)
        .namespace_ref;
    let (code, ws_search, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Search(MemorySearchCommand {
            query: "install-from-source".to_owned(),
            limit: Some(10),
            memory_kind: None,
            namespace: Some(ws_ns.clone()),
            images: Vec::new(),
modality: None,
        }),
    );
    assert_eq!(code, 0, "workspace search 失败: {stderr}");
    let ws_hits = ws_search["hits"].as_array().expect("workspace hits array");
    assert!(
        ws_hits
            .iter()
            .any(|h| h["memoryId"].as_str() == Some(ws_id.as_str())),
        "指定 workspace namespace 必须命中 workspace 卡: {ws_search}"
    );
    assert!(
        ws_hits
            .iter()
            .all(|h| h["memoryId"].as_str() != Some(personal_id.as_str())),
        "指定 workspace namespace 不得串入 Personal 卡: {ws_search}"
    );

    let (code, personal_search, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Search(MemorySearchCommand {
            query: "install-from-source".to_owned(),
            limit: Some(10),
            memory_kind: None,
            namespace: Some(axon_memory::MEMORY_GLOBAL_NAMESPACE_REF.to_owned()),
            images: Vec::new(),
modality: None,
        }),
    );
    assert_eq!(code, 0, "personal search 失败: {stderr}");
    let personal_hits = personal_search["hits"]
        .as_array()
        .expect("personal hits array");
    assert!(
        personal_hits
            .iter()
            .any(|h| h["memoryId"].as_str() == Some(personal_id.as_str())),
        "全局 Personal 别名必须命中 Personal 卡: {personal_search}"
    );
    assert!(
        personal_hits
            .iter()
            .all(|h| h["memoryId"].as_str() != Some(ws_id.as_str())),
        "Personal 检索不得串入 Workspace 卡: {personal_search}"
    );

    let (code, list, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::List(MemoryListCommand {
            kind: None,
            memory_kind: None,
            namespace: None,
            limit: Some(20),
        }),
    );
    assert_eq!(code, 0, "list 失败: {stderr}");
    assert!(
        list["records"]
            .as_array()
            .is_some_and(|rows| rows.len() >= 2)
    );

    let (code, detail, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Inspect(MemoryInspectCommand {
            memory_id: personal_id.parse().unwrap(),
        }),
    );
    assert_eq!(code, 0, "inspect 失败: {stderr}");
    assert_eq!(
        detail["record"]["memoryId"].as_str(),
        Some(personal_id.as_str())
    );
    assert_eq!(
        detail["record"]["body"].as_str(),
        Some("个人偏好禁止 cargo install")
    );

    let (code, _archived, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Archive(MemoryArchiveCommand {
            memory_id: personal_id.parse().unwrap(),
            unarchive: false,
        }),
    );
    assert_eq!(code, 0, "archive 失败: {stderr}");

    let (code, _unarchived, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Archive(MemoryArchiveCommand {
            memory_id: personal_id.parse().unwrap(),
            unarchive: true,
        }),
    );
    assert_eq!(code, 0, "unarchive 失败: {stderr}");

    let (code, consolidated, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Consolidate(MemoryConsolidateCommand {
            dry_run: true,
            propose: false,
        }),
    );
    assert_eq!(code, 0, "consolidate --dry-run 失败: {stderr}");
    assert!(consolidated["status"].is_string());

    let (code, quality, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Quality(MemoryQualityCommand {
            golden_set: None,
            task_observations: None,
        }),
    );
    assert_eq!(code, 0, "quality 失败: {stderr}");
    assert_eq!(quality["status"].as_str(), Some("memory_quality_ready"));

    let (code, doctor, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Doctor(MemoryDoctorCommand {
            repair: true,
            max_probe_records: None,
        }),
    );
    assert_eq!(code, 0, "doctor 失败: {stderr}");
    assert_eq!(doctor["checked"].as_bool(), Some(true));

    // export 只导出 Personal 卡片库；本例恰好 1 张 Personal 卡，Workspace 卡不应混入。
    let zip_path = fixture.root.join("export.zip");
    let (code, exported, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Export(MemoryExportCommand {
            output: zip_path.clone(),
        }),
    );
    assert_eq!(code, 0, "export 失败: {stderr}");
    assert_eq!(
        exported["exportedFiles"].as_u64(),
        Some(1),
        "导出结果: {exported}"
    );
    assert!(zip_path.is_file());

    let (code, forgotten, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Forget(MemoryForgetCommand {
            memory_id: personal_id.parse().unwrap(),
        }),
    );
    assert_eq!(code, 0, "forget 失败: {stderr}");
    assert_eq!(forgotten["status"].as_str(), Some("memory_forgotten"));

    let (code, _, _) = run_cmd(
        &fixture,
        MemorySubcommand::Inspect(MemoryInspectCommand {
            memory_id: personal_id.parse().unwrap(),
        }),
    );
    assert_ne!(code, 0, "遗忘后 inspect 必须失败");

    assert!(fixture.axon_root.join("memory").is_dir());
    assert!(fixture.workspace.join(".axon").join("memory").is_dir());
}

fn seed_personal_card(fixture: &CliFixture) -> String {
    let loaded = ConfigLoader::load_from_path(&fixture.config_path).expect("load config");
    let hub = axon_memory::MemoryHub::shared_for_config(&fixture.config_path, &loaded.config)
        .expect("shared hub");
    let owner = crate::runtime_principal_context::load_or_provision_owner_id(&fixture.axon_root)
        .expect("owner id")
        .as_str()
        .to_owned();
    let ns = axon_memory::personal_memory_namespace(&owner);
    let hybrid = axon_memory::MemoryHybridScope {
        user_ref: Some(owner),
        namespace_ref: ns,
    };
    let outcome = hub
        .write_card_for_scope(
            MemoryKind::Preference,
            &hybrid,
            axon_memory::CardWriteDraft {
                kind: MemoryKind::Preference,
                summary: "个人偏好发布前先看 install-from-source 说明".to_owned(),
                evidence: "个人偏好证据".to_owned(),
                title: Some("个人安装偏好".to_owned()),
                trigger_cue: Some("个人打包".to_owned()),
                anti_pattern: None,
                tags: vec!["preference".to_owned()],
                body: Some("个人偏好禁止 cargo install".to_owned()),
                supersedes_ids: Vec::new(),
                confidence_bp: 9_000,
                importance_bp: 8_500,
                source_session: Some("test-personal-session".to_owned()),
                palace_anchor: false,
                palace_loci: Vec::new(),
                modality: None,
                depends_on: Vec::new(),
                derived_from: Vec::new(),
                caused_by: Vec::new(),
            },
            axon_time::unix_now_ms(),
            None,
            None,
        )
        .expect("写入 Personal 测试卡片");
    outcome.card.card_id.to_string()
}

fn seed_workspace_card(fixture: &CliFixture, ws_str: &str) -> String {
    let loaded = ConfigLoader::load_from_path(&fixture.config_path).expect("load config");
    let hub = axon_memory::MemoryHub::shared_for_config(&fixture.config_path, &loaded.config)
        .expect("shared hub");
    let scope = axon_memory::memory_scope_refs_in_axon_root(Path::new(ws_str), &fixture.axon_root);
    let hybrid = axon_memory::MemoryHybridScope {
        user_ref: None,
        namespace_ref: scope.namespace_ref,
    };
    let outcome = hub
        .write_card_for_scope(
            MemoryKind::Knowledge,
            &hybrid,
            axon_memory::CardWriteDraft {
                kind: MemoryKind::Knowledge,
                summary: "仓库发布脚本必须走 scripts/install-from-source.ps1".to_owned(),
                evidence: "仓库证据".to_owned(),
                title: Some("仓库安装脚本铁律".to_owned()),
                trigger_cue: Some("仓库打包安装".to_owned()),
                anti_pattern: None,
                tags: vec!["rust".to_owned(), "release".to_owned()],
                body: Some("仓库正文禁止 cargo install".to_owned()),
                supersedes_ids: Vec::new(),
                confidence_bp: 9_000,
                importance_bp: 8_500,
                source_session: Some("test-workspace-session".to_owned()),
                palace_anchor: false,
                palace_loci: Vec::new(),
                modality: None,
                depends_on: Vec::new(),
                derived_from: Vec::new(),
                caused_by: Vec::new(),
            },
            axon_time::unix_now_ms(),
            Some(Path::new(ws_str)),
            Some(Path::new(ws_str)),
        )
        .expect("写入 Workspace 测试卡片");
    outcome.card.card_id.to_string()
}
