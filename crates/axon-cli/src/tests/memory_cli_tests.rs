//! 新版 Markdown 卡片记忆 CLI 闭环测试（写卡 -> list/search/inspect -> 归档 -> 遗忘 -> 导出 zip）。

use std::fs;
use std::path::{Path, PathBuf};

use axon_config::{AxonConfig, ConfigLoader};
use axon_domain::MemoryKind;
use serde_json::Value;

use crate::memory_commands::{
    MemoryArchiveCommand, MemoryCommand, MemoryConsolidateCommand, MemoryDoctorCommand,
    MemoryExportCommand, MemoryForgetCommand, MemoryInspectCommand, MemoryListCommand,
    MemoryQualityCommand, MemorySearchCommand, MemorySubcommand, run_memory,
};
use crate::OutputFormat;
use super::cli_test_helpers::test_root;

struct CliFixture {
    root: PathBuf,
    config_path: PathBuf,
    workspace: PathBuf,
}

fn fixture(name: &str) -> CliFixture {
    let root = test_root(&format!("mem-cli-{name}")).join("isolated-home");
    let axon_dir = root.join(".axon");
    fs::create_dir_all(&axon_dir).expect("创建 .axon 目录");
    let config_path = axon_dir.join("config.toml");
    let mut config = AxonConfig::default();
    config.memory.embedding.enabled = false;
    ConfigLoader::save_to_path(&config_path, &config).expect("写配置");
    let workspace = root.join("repo");
    fs::create_dir_all(&workspace).expect("创建工作区目录");
    CliFixture {
        root,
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
    let ws_str = fixture.workspace.to_string_lossy().into_owned();
    let memory_id = seed_card(&fixture, &ws_str);
    assert_ne!(memory_id, "0");

    let (code, stats, stderr) = run_cmd(&fixture, MemorySubcommand::Stats);
    assert_eq!(code, 0, "stats 失败: {stderr}");
    assert!(stats["activeRecords"].as_u64().unwrap_or(0) >= 1);

    let (code, search, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Search(MemorySearchCommand {
            query: "install-from-source".to_owned(),
            limit: Some(10),
            memory_kind: None,
            namespace: None,
            images: Vec::new(),
        }),
    );
    assert_eq!(code, 0, "search 失败: {stderr}");
    assert!(
        search["hits"].as_array().is_some_and(|hits| !hits.is_empty()),
        "应检索到刚写入的卡片: {search}"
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
    assert!(list["records"].as_array().is_some_and(|rows| !rows.is_empty()));

    let (code, detail, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Inspect(MemoryInspectCommand {
            memory_id: memory_id.parse().unwrap(),
        }),
    );
    assert_eq!(code, 0, "inspect 失败: {stderr}");
    assert_eq!(detail["record"]["memoryId"].as_str(), Some(memory_id.as_str()));
    assert_eq!(detail["record"]["body"].as_str(), Some("禁止 cargo install"));

    let (code, _archived, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Archive(MemoryArchiveCommand {
            memory_id: memory_id.parse().unwrap(),
            unarchive: false,
        }),
    );
    assert_eq!(code, 0, "archive 失败: {stderr}");

    let (code, _unarchived, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Archive(MemoryArchiveCommand {
            memory_id: memory_id.parse().unwrap(),
            unarchive: true,
        }),
    );
    assert_eq!(code, 0, "unarchive 失败: {stderr}");

    let (code, consolidated, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Consolidate(MemoryConsolidateCommand { dry_run: true }),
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

    let zip_path = fixture.root.join("export.zip");
    let (code, exported, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Export(MemoryExportCommand {
            output: zip_path.clone(),
        }),
    );
    assert_eq!(code, 0, "export 失败: {stderr}");
    assert_eq!(exported["exportedFiles"].as_u64().unwrap_or(0), 1);
    assert!(zip_path.is_file());

    let (code, forgotten, stderr) = run_cmd(
        &fixture,
        MemorySubcommand::Forget(MemoryForgetCommand {
            memory_id: memory_id.parse().unwrap(),
        }),
    );
    assert_eq!(code, 0, "forget 失败: {stderr}");
    assert_eq!(forgotten["status"].as_str(), Some("memory_forgotten"));

    let (code, _, _) = run_cmd(
        &fixture,
        MemorySubcommand::Inspect(MemoryInspectCommand {
            memory_id: memory_id.parse().unwrap(),
        }),
    );
    assert_ne!(code, 0, "遗忘后 inspect 必须失败");

    assert!(fixture.root.join("memory").exists());
}

fn seed_card(fixture: &CliFixture, ws_str: &str) -> String {
    let loaded = ConfigLoader::load_from_path(&fixture.config_path).expect("load config");
    let hub = axon_memory::MemoryHub::shared_for_config(&fixture.config_path, &loaded.config).expect("shared hub");
    let axon_root = hub.axon_root.clone();
    let scope = axon_memory::memory_scope_refs_in_axon_root(Path::new(ws_str), &axon_root);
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
                summary: "发布脚本必须走 scripts/install-from-source.ps1".to_owned(),
                evidence: "先生 2026-12-24 指令".to_owned(),
                title: Some("安装脚本铁律".to_owned()),
                trigger_cue: Some("打包安装".to_owned()),
                tags: vec!["rust".to_owned(), "release".to_owned()],
                body: Some("禁止 cargo install".to_owned()),
                supersedes_ids: Vec::new(),
                confidence_bp: 9_000,
                importance_bp: 8_500,
                source_session: Some("test-session".to_owned()),
            },
            1_700_000_000_000,
            Some(Path::new(ws_str)),
            Some(Path::new(ws_str)),
        )
        .expect("写入测试卡片");
    outcome.card.card_id.to_string()
}
