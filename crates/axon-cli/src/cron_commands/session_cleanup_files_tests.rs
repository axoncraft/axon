//! 会话保留清理的文件面测试。
//!
//! 独立成文件只为守住单文件 700 行硬限；模块归属与可见性不变，
//! 仍通过 `use super::*;` 访问 `session_cleanup_files` 的私有实现。

use std::fs;

use rusqlite::Connection;

use super::*;

fn write_file(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().expect("路径应含父目录")).expect("测试目录应可创建");
    fs::write(path, content).expect("测试文件应可写入");
}

/// 测试专用：把 shell 归档的**临时回退根**隔离到 `root` 之下。
///
/// 直接调用公开入口会以真实进程临时目录为作用域，把无关产物一并删除：
/// 那是测试污染真实环境，必须隔离。
fn cleanup_runtime_files_isolated(
    root: &Path,
    cutoff_ms: u64,
) -> Result<FileCleanupCounts, String> {
    run_file_cleanup(root, cutoff_ms, false, &root.join("isolated-temp"))
}

fn count_runtime_files_isolated(root: &Path, cutoff_ms: u64) -> Result<FileCleanupCounts, String> {
    run_file_cleanup(root, cutoff_ms, true, &root.join("isolated-temp"))
}

/// 把文件修改时间回拨到纪元初，模拟超出保留期的历史文件。
fn age_file(path: &Path) {
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("测试文件应可打开");
    file.set_modified(UNIX_EPOCH + Duration::from_millis(1))
        .expect("测试文件应可回拨修改时间");
}

#[test]
fn expired_logs_and_temp_files_are_removed_but_attachments_survive() {
    let root = axon_test_support::test_temp_dir();
    let logs = root.path().join("data").join("logs");
    write_file(&logs.join("axon-2020-01-01.log"), "旧日志");
    age_file(&logs.join("axon-2020-01-01.log"));
    write_file(&logs.join("axon-2999-01-01.log"), "新日志");
    write_file(&logs.join("desktop-ui-failure.jsonl"), "旧诊断");
    age_file(&logs.join("desktop-ui-failure.jsonl"));
    write_file(&logs.join("other.log"), "保留期内的其他文件");
    let tee = logs.join(SHELL_ARTIFACT_DIRECTORY);
    write_file(&tee.join("stale.shell.log"), "旧归档");
    age_file(&tee.join("stale.shell.log"));
    let tmp = root.path().join("data").join("tmp");
    write_file(&tmp.join("stale.bin"), "旧临时文件");
    age_file(&tmp.join("stale.bin"));
    let archive = root.path().join("data").join("archive");
    write_file(&archive.join("old.log"), "旧工具输出");
    age_file(&archive.join("old.log"));
    write_file(&archive.join("new.log"), "新工具输出");
    // 附件归档属于会话正文：thread 历史用 archiveRef 长期引用 blob，
    // 按修改时间回收会把 3 到 7 天之间的会话正文删掉，因此这里必须整体保留。
    let attachments = root.path().join("data").join("attachments");
    write_file(&attachments.join("old.png"), "旧附件");
    age_file(&attachments.join("old.png"));
    write_file(
        &attachments.join("blobs").join("aged.blob"),
        "历史仍引用的图片",
    );
    age_file(&attachments.join("blobs").join("aged.blob"));

    let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

    assert_eq!(
        counts.log_files, 3,
        "logs 下过期文件（含 tee 与 jsonl）都要回收"
    );
    assert_eq!(counts.temp_entries, 1);
    assert_eq!(counts.archive_files, 1);
    assert!(!logs.join("axon-2020-01-01.log").exists());
    assert!(!logs.join("desktop-ui-failure.jsonl").exists());
    assert!(!tee.join("stale.shell.log").exists());
    assert!(logs.join("axon-2999-01-01.log").exists());
    assert!(logs.join("other.log").exists(), "保留期内的文件不得被删除");
    assert!(!tmp.join("stale.bin").exists());
    assert!(!archive.join("old.log").exists());
    assert!(archive.join("new.log").exists());
    assert!(
        attachments.join("old.png").exists(),
        "附件归档不参与按时间回收"
    );
    assert!(
        attachments.join("blobs").join("aged.blob").exists(),
        "被历史引用的 blob 不因超期被删除"
    );
}

#[test]
fn expired_search_index_entries_are_removed_as_whole_directories() {
    let root = axon_test_support::test_temp_dir();
    let index_dir = root.path().join("data").join(SEARCH_INDEX_DIRECTORY);
    let stale_entry = index_dir.join("stale-workspace");
    write_file(&stale_entry.join(SEARCH_INDEX_FILE), "{}");
    age_file(&stale_entry.join(SEARCH_INDEX_FILE));
    let fresh_entry = index_dir.join("fresh-workspace");
    write_file(&fresh_entry.join(SEARCH_INDEX_FILE), "{}");
    // 缺少 index.json 的残留目录不参与判定。
    fs::create_dir_all(index_dir.join("partial-entry")).expect("残留目录应可创建");

    let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

    assert_eq!(counts.search_index_entries, 1);
    assert!(!stale_entry.exists(), "超期索引应整目录删除");
    assert!(
        fresh_entry.join(SEARCH_INDEX_FILE).exists(),
        "保留期内的索引不得被删除"
    );
    assert!(index_dir.join("partial-entry").exists());
}

#[test]
fn dry_run_counts_search_index_without_deleting() {
    let root = axon_test_support::test_temp_dir();
    let index_dir = root.path().join("data").join(SEARCH_INDEX_DIRECTORY);
    let stale_entry = index_dir.join("stale-workspace");
    write_file(&stale_entry.join(SEARCH_INDEX_FILE), "{}");
    age_file(&stale_entry.join(SEARCH_INDEX_FILE));

    let counts = count_runtime_files_isolated(root.path(), 100).expect("dry-run 应成功");

    assert_eq!(counts.search_index_entries, 1);
    assert!(stale_entry.join(SEARCH_INDEX_FILE).exists());
}

#[test]
fn legacy_search_index_under_runtime_root_follows_file_retention() {
    let root = axon_test_support::test_temp_dir();
    let legacy_entry = root
        .path()
        .join(SEARCH_INDEX_DIRECTORY)
        .join("legacy-workspace");
    write_file(&legacy_entry.join(SEARCH_INDEX_FILE), "{}");
    age_file(&legacy_entry.join(SEARCH_INDEX_FILE));

    let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

    assert_eq!(counts.search_index_entries, 1);
    assert!(!legacy_entry.exists(), "旧位置的索引按文件期退役");
}

#[test]
fn dry_run_reports_without_deleting() {
    let root = axon_test_support::test_temp_dir();
    let logs = root.path().join("data").join("logs");
    write_file(&logs.join("axon-2020-01-01.log"), "旧日志");
    age_file(&logs.join("axon-2020-01-01.log"));
    let archive = root.path().join("data").join("archive");
    write_file(&archive.join("old.log"), "旧工具输出");
    age_file(&archive.join("old.log"));

    let counts = count_runtime_files_isolated(root.path(), 100).expect("dry-run 应成功");

    assert_eq!(counts.log_files, 1);
    assert_eq!(counts.archive_files, 1);
    assert!(logs.join("axon-2020-01-01.log").exists());
    assert!(archive.join("old.log").exists());
}

#[test]
fn stale_mcp_schema_cache_rows_are_removed() {
    let root = axon_test_support::test_temp_dir();
    let cache = root.path().join("cache").join("mcp_tool_schemas.sqlite3");
    fs::create_dir_all(cache.parent().expect("路径应含父目录")).expect("测试目录应可创建");
    let connection = Connection::open(&cache).expect("测试缓存应可打开");
    connection
        .execute_batch(
            "CREATE TABLE mcp_schema_cache (
                 server_id TEXT PRIMARY KEY NOT NULL,
                 config_ref TEXT NOT NULL,
                 config_fingerprint TEXT NOT NULL,
                 refreshed_at_ms INTEGER NOT NULL,
                 schemas_json TEXT NOT NULL
             );
             INSERT INTO mcp_schema_cache VALUES('old','ref','fp',1,'{}');
             INSERT INTO mcp_schema_cache VALUES('new','ref','fp',9999,'{}');",
        )
        .expect("测试缓存应可写入");
    drop(connection);

    let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

    assert_eq!(counts.mcp_schema_rows, 1);
    let connection = Connection::open(&cache).expect("测试缓存应可重开");
    let remaining: i64 = connection
        .query_row("SELECT COUNT(*) FROM mcp_schema_cache", [], |row| {
            row.get(0)
        })
        .expect("统计应成功");
    assert_eq!(remaining, 1);
}

/// R-25 回归：超出保留期的 shell 归档必须回收，且不误伤保留期内文件与其他内容。
///
/// `<data>/logs/tee` 下的归档现由 logs 递归统一回收（不再单独按后缀挑选），
/// 因此计数落在 `log_files` 上；保留期内的归档与同目录新文件必须留下。
///
/// 归档此前**没有任何删除点**：`reap_once` 只清注册表，墓碑不携带路径；
/// 而 P0-01 的 64 MiB 上限只约束单文件，对文件数无作用。实测单机 3 天累积 1131 个。
#[test]
fn expired_shell_artifacts_are_reclaimed_without_touching_fresh_files() {
    let root = axon_test_support::test_temp_dir();
    let tee = root
        .path()
        .join(axon_config::AXON_RUNTIME_DATA_DIR)
        .join("logs")
        .join(SHELL_ARTIFACT_DIRECTORY);
    let expired_session = tee.join("11111111-1111-1111-1111-111111111111.shell.log");
    let expired_job = tee.join("job-7.shell.log");
    let fresh = tee.join("22222222-2222-2222-2222-222222222222.shell.log");
    let unrelated = tee.join("keep-me.txt");
    write_file(&expired_session, "old session");
    write_file(&expired_job, "old job");
    write_file(&fresh, "fresh");
    write_file(&unrelated, "other");
    age_file(&expired_session);
    age_file(&expired_job);

    let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

    assert_eq!(counts.log_files, 2, "应回收两个过期归档");
    assert!(!expired_session.exists(), "过期的会话归档必须被删除");
    assert!(!expired_job.exists(), "过期的作业归档必须被删除");
    assert!(fresh.exists(), "保留期内的归档不得被删除");
    assert!(unrelated.exists(), "同目录下非本工具产生的文件不得被触碰");
}

/// R-25 回归（二）：未注入日志根时归档会回退到进程临时目录，该处同样必须回收。
///
/// 实测泄漏正发生在这一分支（真实 `%TEMP%/tee` 累积 1131 个文件），
/// 因此只覆盖 `<data>/logs/tee` 是不完整的。
#[test]
fn expired_shell_artifacts_in_the_fallback_root_are_reclaimed() {
    let root = axon_test_support::test_temp_dir();
    let fallback = root
        .path()
        .join("isolated-temp")
        .join(SHELL_ARTIFACT_DIRECTORY);
    let expired = fallback.join("33333333-3333-3333-3333-333333333333.shell.log");
    let fresh = fallback.join("44444444-4444-4444-4444-444444444444.shell.log");
    write_file(&expired, "old");
    write_file(&fresh, "fresh");
    age_file(&expired);

    let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

    assert_eq!(
        counts.shell_artifact_files, 1,
        "回退分支的过期归档也必须回收"
    );
    assert!(!expired.exists(), "回退根的过期归档必须被删除");
    assert!(fresh.exists(), "保留期内的归档不得被删除");
}

/// 真机性能验收：整条清理链路的只读统计必须在有界时间内完成。
#[test]
#[ignore = "真机验收：需设置 AXON_CLEANUP_BENCH_ROOT 指向 ~/.axon"]
fn real_device_cleanup_dry_run_is_fast() {
    let root = std::path::PathBuf::from(
        std::env::var("AXON_CLEANUP_BENCH_ROOT").expect("需要 AXON_CLEANUP_BENCH_ROOT"),
    );
    let cutoff_ms = axon_time::unix_now_ms().saturating_sub(7 * 24 * 60 * 60 * 1_000);
    let started = std::time::Instant::now();
    let runtime = crate::cron_commands::runtime_cleanup::count_runtime_cleanup(&root, cutoff_ms)
        .expect("运行态统计应成功");
    let files = count_runtime_files(&root, cutoff_ms).expect("文件统计应成功");
    let elapsed = started.elapsed();
    println!("cleanup dry-run：runtime={runtime:?} files={files:?} elapsed={elapsed:?}");
    assert!(
        elapsed.as_millis() < 1_000,
        "清理 dry-run 统计必须在一秒内完成"
    );
}

/// 回归：3 天文件清理不得误删 `data/archive/session-events/` 下的事件外置正文与离线归档。
#[test]
fn expired_content_archive_cleanup_preserves_session_events_dir() {
    let root = axon_test_support::test_temp_dir();
    let archive = root.path().join("data").join("archive");
    let expired_content = archive.join("old.log");
    let session_events = archive.join(axon_session::SESSION_EVENT_ARCHIVE_SUBDIR);
    let external_payload = session_events.join("session-session-a").join("16651.json");
    let cold_archive = session_events.join("session-session-a.jsonl.zst");
    write_file(&expired_content, "旧工具输出");
    write_file(&external_payload, "{\"ok\":true}");
    write_file(&cold_archive, "zst-bytes");
    age_file(&expired_content);
    age_file(&external_payload);
    age_file(&cold_archive);

    let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

    assert_eq!(counts.archive_files, 1, "只应清理普通内容归档");
    assert!(!expired_content.exists(), "过期内容归档应被回收");
    assert!(
        external_payload.exists(),
        "事件外置正文文件不得被 3 天清理误删"
    );
    assert!(cold_archive.exists(), "事件离线压缩归档不得被 3 天清理误删");
}
