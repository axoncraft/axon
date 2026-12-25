//! 会话级静态前缀冻结的边界用例。

use super::*;
use axon_config::{AxonConfig, ConfigLoader};
use std::fs;

fn test_snapshot(label: &str) -> (std::path::PathBuf, Arc<RunStartupSnapshot>) {
    let root = axon_test_support::test_temp_root().join(format!(
        "axon-prefix-freeze-{label}-{}-{}",
        std::process::id(),
        axon_time::unix_now_ms()
    ));
    let config_path = root.join("runtime").join("config.toml");
    let workspace = root.join("workspace");
    fs::create_dir_all(config_path.parent().expect("配置路径应有父目录")).unwrap();
    fs::create_dir_all(workspace.join(".git")).unwrap();
    fs::write(workspace.join("AGENTS.md"), "冻结用例工作区").unwrap();
    ConfigLoader::save_to_path(&config_path, &AxonConfig::default()).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let snapshot = Arc::new(RunStartupSnapshot::build(&config_path, &workspace).unwrap());
    (config_path, snapshot)
}

/// 同一窗口重复冻结保持首份不变：冻结期内任何重建结果都不得顶替已生效的前缀。
#[test]
fn pinned_snapshot_is_the_first_one_for_the_window() {
    let freeze = StartupSnapshotFreeze::default();
    let (_config, first) = test_snapshot("first");
    let (_other, second) = test_snapshot("second");

    assert!(freeze.pinned("k").is_none());
    freeze.pin("k", Arc::clone(&first));
    freeze.pin("k", Arc::clone(&second));

    let pinned = freeze.pinned("k").expect("冻结后必须命中");
    assert!(Arc::ptr_eq(&pinned, &first), "同一窗口内必须保持首份快照");
}

/// 冻结键随会话、工作区与窗口变化：换窗、换工作区或新会话都必须拿到新的键，否则改动永远不生效。
#[test]
fn freeze_key_is_scoped_to_workspace_session_and_window() {
    let (config_path, _snapshot) = test_snapshot("key");
    let workspace = config_path
        .parent()
        .and_then(std::path::Path::parent)
        .expect("配置路径应在运行态根下")
        .join("workspace");
    let other_workspace = workspace.with_file_name("workspace-other");
    let same = startup_snapshot_freeze_key(&config_path, &workspace, "session-a");
    assert_eq!(
        same,
        startup_snapshot_freeze_key(&config_path, &workspace, "session-a")
    );
    assert_ne!(
        same,
        startup_snapshot_freeze_key(&config_path, &workspace, "session-b")
    );
    assert_ne!(
        same,
        startup_snapshot_freeze_key(&config_path, &other_workspace, "session-a"),
        "同一会话切换工作区必须换键：快照里的 Workspace 指令链按 cwd 解析"
    );
    assert!(
        same.contains(axon_agent_runtime::DEFAULT_WINDOW_ID),
        "没有便签时必须回落到确定性窗口身份：{same}"
    );
}

/// 显式刷新必须穿透冻结：同一份配置下所有窗口的条目都要释放，别的配置不受影响。
#[test]
fn release_config_drops_every_window_of_that_config_only() {
    let freeze = StartupSnapshotFreeze::default();
    let (config_path, snapshot) = test_snapshot("release");
    let other_config = config_path.with_file_name("other-config.toml");
    let cwd = config_path
        .parent()
        .expect("配置路径应有父目录")
        .join("workspace");
    let key = startup_snapshot_freeze_key(&config_path, &cwd, "session-a");
    let other_key = startup_snapshot_freeze_key(&other_config, &cwd, "session-a");
    freeze.pin(&key, Arc::clone(&snapshot));
    freeze.pin(&other_key, Arc::clone(&snapshot));

    freeze.release_config(&config_path);

    assert!(freeze.pinned(&key).is_none(), "刷新后必须释放该配置的冻结");
    assert!(
        freeze.pinned(&other_key).is_some(),
        "别的配置的冻结不得被牵连"
    );
}

/// 冻结表有上限：长期运行的进程不会随会话数线性膨胀。
#[test]
fn freeze_table_evicts_oldest_entries() {
    let freeze = StartupSnapshotFreeze::default();
    let (_config, snapshot) = test_snapshot("bounded");
    for index in 0..STARTUP_SNAPSHOT_FREEZE_CAP + 4 {
        freeze.pin(&format!("key-{index}"), Arc::clone(&snapshot));
    }

    assert!(freeze.pinned("key-0").is_none(), "最早冻结的条目必须被淘汰");
    assert!(
        freeze
            .pinned(&format!("key-{}", STARTUP_SNAPSHOT_FREEZE_CAP + 3))
            .is_some(),
        "最新冻结的条目必须仍在表内"
    );
}

#[test]
fn thirty_two_concurrent_sessions_achieve_over_99_percent_freeze_hit_rate() {
    let freeze = Arc::new(StartupSnapshotFreeze::default());
    let (_config, snapshot) = test_snapshot("hit-rate-32");
    let mut handles = Vec::new();
    for s in 0..32_usize {
        let f = Arc::clone(&freeze);
        let snap = Arc::clone(&snapshot);
        handles.push(std::thread::spawn(move || {
            let key = format!("session-{s}");
            let mut hits = 0_usize;
            for _ in 0..100_usize {
                if f.pinned(&key).is_some() {
                    hits += 1;
                } else {
                    f.pin(&key, Arc::clone(&snap));
                }
            }
            hits
        }));
    }
    let total_hits: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
    let hit_rate = total_hits as f64 / 3200.0;
    assert!(
        hit_rate >= 0.99,
        "32 并发会话冻结命中率应 >= 99%，实际 {hit_rate:.4} ({total_hits}/3200)"
    );
}

#[test]
fn fingerprint_ignores_non_personal_cards_and_index_churn() {
    let (config_path, _snapshot) = test_snapshot("fp-churn");
    let root = config_path.parent().unwrap();
    let workspace = root.parent().unwrap().join("workspace");
    let before = super::super::run_startup_snapshot_fingerprint::startup_snapshot_fingerprint(
        &config_path,
        &workspace,
    );
    fs::create_dir_all(root.join("memory/cards/knowledge")).unwrap();
    fs::write(root.join("memory/cards/knowledge/k1.md"), "knowledge").unwrap();
    fs::create_dir_all(root.join("memory/.index")).unwrap();
    fs::write(root.join("memory/.index/CURRENT"), "gen-1 0\n").unwrap();
    fs::create_dir_all(root.join("memory/cards/profile")).unwrap();
    fs::write(root.join("memory/cards/profile/.tmp-1"), "tmp").unwrap();
    let after = super::super::run_startup_snapshot_fingerprint::startup_snapshot_fingerprint(
        &config_path,
        &workspace,
    );
    assert_eq!(before, after, "非 Personal 卡片与索引抖动不得使指纹失效");
}
