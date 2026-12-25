//! 从运行态控制面数据库只读发现已注册 Workspace 根目录（不依赖 `axon-session` 避免循环依赖）。
//!
//! 卡片权威数据在 Markdown 文件中；`control.sqlite3` 只用于发现「本机注册过哪些工作区」，
//! 以便跨进程（CLI、daemon、其他会话）写入的工作区卡片库能被立即发现并挂载。

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

/// 控制面数据库相对 `axon_root` 的固定位置（与 `axon-session` 的目录契约一致）。
pub(crate) fn control_database_path(axon_root: &Path) -> PathBuf {
    axon_root.join("data").join("control.sqlite3")
}

/// 枚举已注册的工作区根目录；数据库不存在或尚未建表时返回空列表。
pub fn registered_workspace_roots(axon_root: &Path) -> Vec<PathBuf> {
    let db_path = control_database_path(axon_root);
    if !db_path.is_file() {
        return Vec::new();
    }
    let Ok(conn) = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Vec::new();
    };
    let _ = conn.busy_timeout(Duration::from_millis(200));
    let Ok(mut stmt) = conn.prepare("SELECT workspace_root FROM workspaces") else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for row in rows.flatten() {
        let trimmed = row.trim();
        if !trimmed.is_empty() {
            out.push(PathBuf::from(trimmed));
        }
    }
    out
}
