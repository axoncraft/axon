//! Gateway Key 审计日志的轮转与保留策略测试。

use super::GatewayKeyStore;

#[test]
fn audit_log_rotates_at_size_limit_and_keeps_recent_archives() {
    let root = tempfile::tempdir().expect("临时运行时根");
    let store = GatewayKeyStore::open(root.path()).expect("打开 Key 存储");
    let audit_path = root.path().join("data/logs/gateway-keys-audit.jsonl");
    std::fs::create_dir_all(audit_path.parent().expect("父目录")).expect("建目录");
    std::fs::write(&audit_path, vec![b'x'; 4 * 1024 * 1024 + 1]).expect("造满审计文件");

    let issued = store.create("测试设备").expect("签发");
    assert!(!issued.plaintext.is_empty());

    let archive_dir = root.path().join("data/logs/gateway-keys-audit-archive");
    let archives: Vec<String> = std::fs::read_dir(&archive_dir)
        .expect("归档目录")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(archives.len(), 1, "首次轮转只产生一份归档：{archives:?}");
    assert!(archives[0].starts_with("gateway-keys-audit."));
    assert!(archives[0].ends_with(".jsonl"));

    let main = std::fs::read_to_string(&audit_path).expect("读主审计文件");
    assert!(
        main.contains("\"action\":\"create\""),
        "轮转后主文件只剩本次签发：{main}"
    );
    assert!(main.len() < 1024, "轮转后主文件只保留一行");
}

#[test]
fn audit_archives_are_pruned_to_keep_limit() {
    let root = tempfile::tempdir().expect("临时运行时根");
    let store = GatewayKeyStore::open(root.path()).expect("打开 Key 存储");
    let audit_path = root.path().join("data/logs/gateway-keys-audit.jsonl");
    let archive_dir = root.path().join("data/logs/gateway-keys-audit-archive");
    std::fs::create_dir_all(&archive_dir).expect("建归档目录");
    // 先造 8 份旧归档，再触发轮转：合计 9 份，应删最旧 1 份。
    for index in 0..8 {
        let name = format!("gateway-keys-audit.2020010{index}T000000.000Z.jsonl");
        std::fs::write(archive_dir.join(name), b"{}\n").expect("造归档");
    }
    std::fs::create_dir_all(audit_path.parent().expect("父目录")).expect("建目录");
    std::fs::write(&audit_path, vec![b'x'; 4 * 1024 * 1024 + 1]).expect("造满审计文件");

    store.create("新设备").expect("签发");

    let mut names: Vec<String> = std::fs::read_dir(&archive_dir)
        .expect("归档目录")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names.len(), 8, "归档保留数必须是 8：{names:?}");
    assert!(
        !names.iter().any(|name| name.contains("20200100")),
        "最旧一份应被清理：{names:?}"
    );
}
