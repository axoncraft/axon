//! 会话保留清理的文件面：日志、临时目录与内容归档。
//!
//! 目标态要求 `~/.axon` 下所有数据与日志都有界：SQLite 事实表由
//! `runtime_cleanup` 清理，日志与缓存文件由本模块按同一保留期回收。
//!
//! 文件面口径：`logs`、`tmp`、`archive` 三个目录在保留期之外
//! **整体清空**，不再按文件名白名单挑选，旧实现的 `axon-*.log` 与
//! `*.shell.log` 白名单会让同目录的 `desktop-ui-failure.jsonl` 永久滞留。
//! 唯一例外是 `%TEMP%/tee` 回退目录：那里是进程临时区、可能与其他程序混放，
//! 仍按本工具后缀回收。
//!
//! `attachments` 刻意不参与按时间回收。那里的内容是会话正文而不是缓存：thread 历史用
//! `archiveRef`（`blobs/<sha256>.blob`）长期引用它，图片在每次 Provider 请求时按引用现读。
//! 会话保留期是 7 天而文件期只有 3 天，按修改时间删除必然让 3 到 7 天之间的会话失去正文，
//! 且删除不可逆（真机回执：2026-11-29 15:43 与 17:25 两轮报「本地图片附件读取失败」）。
//! 附件的回收只能按引用进行（会话未被清理就不得删除），在引用追踪落地之前一律不删。

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use rusqlite::Connection;

/// 日志目录，位于运行态 data 根之下。
const LOG_DIRECTORY: &str = "logs";
/// 缓存目录，位于运行态根之下。
const CACHE_DIRECTORY: &str = "cache";
const MCP_SCHEMA_CACHE_FILE: &str = "mcp_tool_schemas.sqlite3";
/// TUI 运行态临时目录，位于运行态 data 根之下。
const TMP_DIRECTORY: &str = "tmp";
/// 内容归档目录，位于运行态 data 根之下；复用 agent runtime 的归档目录名，避免两处漂移。
const CONTENT_ARCHIVE_DIRECTORY: &str = axon_agent_runtime::CONTENT_ARCHIVE_DIR_NAME;
/// Shell 完整输出归档子目录（位于日志根之下）；复用 agent runtime 常量避免两处漂移。
const SHELL_ARTIFACT_DIRECTORY: &str = axon_agent_runtime::SHELL_ARTIFACT_DIR_NAME;
/// Shell 归档文件后缀；仅用于回收进程临时目录下的回退归档。
const SHELL_ARTIFACT_FILE_SUFFIX: &str = axon_agent_runtime::SHELL_ARTIFACT_FILE_SUFFIX;
/// 工作区搜索索引目录（运行态 data 根之下）；目录名与文件名复用 agent runtime 常量，
/// 避免两处漂移。
const SEARCH_INDEX_DIRECTORY: &str = axon_agent_runtime::SEARCH_INDEX_DIRECTORY;
const SEARCH_INDEX_FILE: &str = axon_agent_runtime::SEARCH_INDEX_FILE;
/// 搜索索引保留期（天）。
///
/// 索引是纯缓存、删了能重建，但重建要全量读取 workspace 并重算 trigram；
/// 而增量更新只驻留内存，`index.json` 的 mtime 只在全量重建时刷新。
/// 因此不能沿用 3 天文件期：仍在高频使用、但最近没有大改动的索引会被反复误删重建。
const SEARCH_INDEX_RETENTION_DAYS: u64 = 30;
const HOURS_PER_DAY: u64 = 24;
const MINUTES_PER_HOUR: u64 = 60;
const SECONDS_PER_MINUTE: u64 = 60;
const MILLISECONDS_PER_SECOND: u64 = 1_000;
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// 文件面清理计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FileCleanupCounts {
    pub(crate) log_files: usize,
    pub(crate) temp_entries: usize,
    pub(crate) mcp_schema_rows: usize,
    pub(crate) archive_files: usize,
    pub(crate) shell_artifact_files: usize,
    /// 回收（或预计回收）的 workspace 搜索索引目录数。
    pub(crate) search_index_entries: usize,
}

/// 按保留期回收日志、临时文件与陈旧缓存。
pub(crate) fn cleanup_runtime_files(
    root: &Path,
    cutoff_ms: u64,
) -> Result<FileCleanupCounts, String> {
    run_file_cleanup(root, cutoff_ms, false, &std::env::temp_dir())
}

/// 只统计将要回收的文件与缓存行，不产生任何写入。
pub(crate) fn count_runtime_files(
    root: &Path,
    cutoff_ms: u64,
) -> Result<FileCleanupCounts, String> {
    run_file_cleanup(root, cutoff_ms, true, &std::env::temp_dir())
}

fn run_file_cleanup(
    root: &Path,
    cutoff_ms: u64,
    dry_run: bool,
    fallback_root: &Path,
) -> Result<FileCleanupCounts, String> {
    let data_root = root.join(axon_config::AXON_RUNTIME_DATA_DIR);
    // Shell 归档可能落在两处：注入了日志根时在 `<data>/logs/tee`（已被 logs 递归覆盖），
    // 否则回退到进程临时目录下的同名子目录（见 `create_artifact`）。回退处按后缀回收：
    // 那里可能与无关产物混放，不能整目录清空。
    //
    // `fallback_root` 显式传入而非在函数内取 `std::env::temp_dir()`：否则任何调用方
    // （含测试）都会以真实进程临时目录为作用域，把无关产物一并删除。
    let shell_artifact_files = cleanup_expired_shell_artifacts(
        &fallback_root.join(SHELL_ARTIFACT_DIRECTORY),
        cutoff_ms,
        dry_run,
    )?;
    // 进程资源遥测样本属于可重建的诊断数据，与日志同族、同一保留期回收。
    let log_files =
        cleanup_expired_files_recursive(&data_root.join(LOG_DIRECTORY), cutoff_ms, dry_run)?
            .saturating_add(cleanup_expired_files_recursive(
                &data_root.join(crate::runtime_resource_metrics::RESOURCE_METRICS_DIR_NAME),
                cutoff_ms,
                dry_run,
            )?)
            // Thread 读写遥测与资源遥测同族：都是按日分片的运行态样本，
            // 同样按保留期回收，否则每轮两条样本会一直堆在磁盘上。
            .saturating_add(cleanup_expired_files_recursive(
                &data_root.join(crate::runtime_thread_io_metrics::THREAD_IO_METRICS_DIR_NAME),
                cutoff_ms,
                dry_run,
            )?)
            // Prompt cache 遥测是每次 provider 请求一条的按日分片样本，同样按保留期回收。
            .saturating_add(cleanup_expired_files_recursive(
                &data_root.join(crate::runtime_prompt_cache_metrics::PROMPT_CACHE_METRICS_DIR_NAME),
                cutoff_ms,
                dry_run,
            )?)
            // Memory 认知遥测同族：每轮至多两行，按日分片，同样按保留期回收。
            .saturating_add(cleanup_expired_files_recursive(
                &data_root.join(crate::runtime_memory_metrics::MEMORY_METRICS_DIR_NAME),
                cutoff_ms,
                dry_run,
            )?)
            // 情绪认知遥测同族：每轮至多一行，按日分片，同样按保留期回收。
            .saturating_add(cleanup_expired_files_recursive(
                &data_root.join(crate::runtime_affect_metrics::AFFECT_METRICS_DIR_NAME),
                cutoff_ms,
                dry_run,
            )?)
            // 存量安装把 thread 读写遥测写在运行根根目录下；那份目录同样按保留期回收，
            // 否则样本搬走后旧目录会永久留在磁盘上。
            .saturating_add(cleanup_expired_files_recursive(
                &root.join(crate::runtime_thread_io_metrics::THREAD_IO_METRICS_DIR_NAME),
                cutoff_ms,
                dry_run,
            )?);
    // 搜索索引按「整个 workspace 索引目录」回收：目录名是工作区指纹，索引文件删掉后
    // 空目录没有复用价值。新位置在 data 根下，按独立的 30 天期判定；旧安装把索引写在
    // 运行根根目录，那份目录已不再被写入，按 3 天文件期一次性退役。
    let search_index_entries = cleanup_expired_search_index(
        &data_root.join(SEARCH_INDEX_DIRECTORY),
        search_index_cutoff_ms(),
        dry_run,
    )?
    .saturating_add(cleanup_expired_search_index(
        &root.join(SEARCH_INDEX_DIRECTORY),
        cutoff_ms,
        dry_run,
    )?);
    let counts = FileCleanupCounts {
        log_files,
        temp_entries: cleanup_expired_temp_entries(
            &data_root.join(TMP_DIRECTORY),
            cutoff_ms,
            dry_run,
        )?,
        mcp_schema_rows: cleanup_mcp_schema_cache(
            &root.join(CACHE_DIRECTORY).join(MCP_SCHEMA_CACHE_FILE),
            cutoff_ms,
            dry_run,
        )?,
        // `data/archive/session-events/` 存放运行态事件外置正文（与 SQLite 7 天保留期绑定）
        // 及 `.jsonl.zst` 离线归档，必须由事件归档与会话族清理闭环回收，不得按 3 天文件期误删。
        archive_files: cleanup_expired_files_recursive_excluding(
            &data_root.join(CONTENT_ARCHIVE_DIRECTORY),
            cutoff_ms,
            dry_run,
            Some(axon_session::SESSION_EVENT_ARCHIVE_SUBDIR),
        )?,
        shell_artifact_files,
        search_index_entries,
    };
    if !dry_run {
        reclaim_attachment_archives();
    }
    Ok(counts)
}

/// 附件归档按引用回收。
///
/// 这里只是每日一次的入口：是否真的回收由账本决定（每日最多一轮，其余时间只清回收站）。
/// 失败只记警告，绝不因为附件回收出问题让整轮清理报错；回填读不到历史时模块内部直接放弃，
/// 一个文件都不会删。
fn reclaim_attachment_archives() {
    let Some(archive_root) = axon_agent_runtime::default_attachment_archive_root() else {
        return;
    };
    match crate::attachment_refs::sweep(&archive_root, axon_time::unix_now_ms()) {
        Ok(outcome) if outcome.trashed > 0 || outcome.purged > 0 => {
            axon_logger::info(&format!(
                "附件归档回收: trashed={} purged={} backfilled_rows={}",
                outcome.trashed, outcome.purged, outcome.backfilled_rows
            ));
        }
        Ok(_) => {}
        Err(error) => {
            axon_logger::warning(&format!("附件归档回收失败，本轮不删除任何文件: {error}"))
        }
    }
}

/// 递归回收目录下所有超出保留期的文件，目录本身保留。
///
/// 只按时间判定、不按文件名挑选：调用方（logs / archive / attachments）已由
/// 保留期划定作用域，白名单只会留下同目录的漏网文件。
fn cleanup_expired_files_recursive(
    dir: &Path,
    cutoff_ms: u64,
    dry_run: bool,
) -> Result<usize, String> {
    cleanup_expired_files_recursive_excluding(dir, cutoff_ms, dry_run, None)
}

fn cleanup_expired_files_recursive_excluding(
    dir: &Path,
    cutoff_ms: u64,
    dry_run: bool,
    skip_root_subdir: Option<&str>,
) -> Result<usize, String> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut files = Vec::new();
    collect_expired_files(dir, cutoff_ms, skip_root_subdir, &mut files)?;
    let mut deleted = 0usize;
    for path in files {
        // 单个文件删除失败不阻断整轮清理（可能被并发持锁），与其余目录口径一致。
        if dry_run || fs::remove_file(&path).is_ok() {
            deleted = deleted.saturating_add(1);
        }
    }
    Ok(deleted)
}

/// 搜索索引保留期截止时间：独立于 3 天文件期，理由见 `SEARCH_INDEX_RETENTION_DAYS`。
fn search_index_cutoff_ms() -> u64 {
    let retention_ms = SEARCH_INDEX_RETENTION_DAYS
        .saturating_mul(HOURS_PER_DAY)
        .saturating_mul(MINUTES_PER_HOUR)
        .saturating_mul(SECONDS_PER_MINUTE)
        .saturating_mul(MILLISECONDS_PER_SECOND);
    axon_time::unix_now_ms().saturating_sub(retention_ms)
}

/// 回收超出保留期的 workspace 搜索索引目录，返回删除（或预计删除）的目录数。
///
/// 判定依据固定为目录内 `index.json` 的 mtime；缺少该文件的残留目录不动。
/// 粒度是整目录：目录名是 workspace 指纹，索引文件删掉后空目录没有复用价值。
fn cleanup_expired_search_index(
    dir: &Path,
    cutoff_ms: u64,
    dry_run: bool,
) -> Result<usize, String> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let entries = fs::read_dir(dir).map_err(|error| format!("读取搜索索引目录失败：{error}"))?;
    let mut deleted = 0usize;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取搜索索引条目失败：{error}"))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("读取搜索索引条目类型失败：{error}"))?;
        if !file_type.is_dir() {
            continue;
        }
        let path = entry.path();
        if !is_expired(&path.join(SEARCH_INDEX_FILE), cutoff_ms) {
            continue;
        }
        if dry_run || fs::remove_dir_all(&path).is_ok() {
            deleted = deleted.saturating_add(1);
        }
    }
    Ok(deleted)
}

fn cleanup_expired_temp_entries(
    tmp_dir: &Path,
    cutoff_ms: u64,
    dry_run: bool,
) -> Result<usize, String> {
    if !tmp_dir.is_dir() {
        return Ok(0);
    }
    let mut files = Vec::new();
    collect_expired_files(tmp_dir, cutoff_ms, None, &mut files)?;
    let mut directories = Vec::new();
    collect_expired_directories(tmp_dir, cutoff_ms, &mut directories)?;
    // 目录按深度倒序回收，保证父目录在子目录之后删除。
    directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    let mut deleted = 0usize;
    for path in files {
        if dry_run {
            deleted = deleted.saturating_add(1);
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            deleted = deleted.saturating_add(1);
        }
    }
    for path in directories {
        if dry_run {
            deleted = deleted.saturating_add(1);
            continue;
        }
        if fs::remove_dir(&path).is_ok() {
            deleted = deleted.saturating_add(1);
        }
    }
    Ok(deleted)
}

fn collect_expired_files(
    dir: &Path,
    cutoff_ms: u64,
    skip_root_subdir: Option<&str>,
    expired: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|error| format!("读取临时目录失败：{error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取临时目录失败：{error}"))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("读取临时目录项失败：{error}"))?;
        if file_type.is_dir() {
            if skip_root_subdir.is_some_and(|skip| entry.file_name() == skip) {
                continue;
            }
            collect_expired_files(&path, cutoff_ms, None, expired)?;
            continue;
        }
        if is_expired(&path, cutoff_ms) {
            expired.push(path);
        }
    }
    Ok(())
}

fn collect_expired_directories(
    dir: &Path,
    cutoff_ms: u64,
    expired: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|error| format!("读取临时目录失败：{error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取临时目录失败：{error}"))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("读取临时目录项失败：{error}"))?;
        if !file_type.is_dir() {
            continue;
        }
        collect_expired_directories(&path, cutoff_ms, expired)?;
        if is_expired(&path, cutoff_ms) {
            expired.push(path);
        }
    }
    Ok(())
}

fn cleanup_mcp_schema_cache(path: &Path, cutoff_ms: u64, dry_run: bool) -> Result<usize, String> {
    if !path.is_file() {
        return Ok(0);
    }
    let cutoff_ms = i64::try_from(cutoff_ms).unwrap_or(i64::MAX);
    let connection = Connection::open(path).map_err(|_| "MCP Schema 缓存打开失败".to_owned())?;
    connection
        .busy_timeout(SQLITE_BUSY_TIMEOUT)
        .map_err(|_| "MCP Schema 缓存 busy timeout 配置失败".to_owned())?;
    if dry_run {
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM mcp_schema_cache WHERE refreshed_at_ms < ?1",
                [cutoff_ms],
                |row| row.get(0),
            )
            .map_err(|_| "MCP Schema 缓存统计失败".to_owned())?;
        return Ok(usize::try_from(count).unwrap_or(usize::MAX));
    }
    connection
        .execute(
            "DELETE FROM mcp_schema_cache WHERE refreshed_at_ms < ?1",
            [cutoff_ms],
        )
        .map_err(|_| "MCP Schema 缓存清理失败".to_owned())
}

/// 回收超出保留期的 shell 完整输出归档。
///
/// 只处理后缀匹配的文件，同目录下的其他内容一律不动，该目录既可能落在
/// `<data>/logs/tee`（此时已被 logs 递归覆盖），也可能回退到进程临时目录，
/// 后者与其他程序产物混放，不能整目录清空。
fn cleanup_expired_shell_artifacts(
    artifact_dir: &Path,
    cutoff_ms: u64,
    dry_run: bool,
) -> Result<usize, String> {
    if !artifact_dir.is_dir() {
        return Ok(0);
    }
    let entries =
        fs::read_dir(artifact_dir).map_err(|error| format!("读取归档目录失败：{error}"))?;
    let mut deleted = 0usize;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取归档目录失败：{error}"))?;
        let path = entry.path();
        if !path.is_file() || !is_shell_artifact_file(&path) || !is_expired(&path, cutoff_ms) {
            continue;
        }
        // 单个文件删除失败不阻断整轮清理（可能被并发持锁），与归档目录的处理口径一致。
        if dry_run || fs::remove_file(&path).is_ok() {
            deleted = deleted.saturating_add(1);
        }
    }
    Ok(deleted)
}

fn is_shell_artifact_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(SHELL_ARTIFACT_FILE_SUFFIX))
}

fn is_expired(path: &Path, cutoff_ms: u64) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    let Ok(modified_ms) = modified.duration_since(UNIX_EPOCH) else {
        return false;
    };
    modified_ms.as_millis() < u128::from(cutoff_ms)
}
#[cfg(test)]
#[path = "session_cleanup_files_tests.rs"]
mod tests;
