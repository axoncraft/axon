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

/// 冻结键随会话与窗口变化：换窗或新会话必须拿到新的键，否则改动永远不生效。
#[test]
fn freeze_key_is_scoped_to_session_and_window() {
    let (config_path, _snapshot) = test_snapshot("key");
    let same = startup_snapshot_freeze_key(&config_path, "session-a");
    assert_eq!(same, startup_snapshot_freeze_key(&config_path, "session-a"));
    assert_ne!(same, startup_snapshot_freeze_key(&config_path, "session-b"));
    assert!(
        same.contains(axon_agent_runtime::DEFAULT_WINDOW_ID),
        "没有便签时必须回落到确定性窗口身份：{same}"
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
