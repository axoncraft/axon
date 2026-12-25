//! 会话级静态前缀冻结。
//!
//! 静态前缀（系统提示、AGENTS.md、记忆、技能目录、MCP 工具表）一旦在会话中途变化，provider
//! 侧整段 prompt cache 作废。这里的策略是：同一会话的同一上下文窗口内复用**第一份**启动快照，
//! 不再按 TTL 复验指纹；只有新会话或换窗才重新构建，届时改动才生效。
//!
//! 冻结不改变失败语义：取不到快照时仍按原有路径现场构建，冻结只是缓存命中的一条快路径。

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, LazyLock, Mutex},
};

use axon_agent_runtime::{DEFAULT_WINDOW_ID, SessionNotes};

use super::run_session_store::resolved_axon_root;
use super::run_startup_snapshot::RunStartupSnapshot;

/// 冻结条目上限：按会话窗口计数，超出后按 LRU（最久未访问）淘汰。
const STARTUP_SNAPSHOT_FREEZE_CAP: usize = 256;

#[derive(Default)]
struct FreezeState {
    entries: HashMap<String, (Arc<RunStartupSnapshot>, u64)>,
    tick: u64,
}

/// 进程级冻结表。
#[derive(Default)]
pub(crate) struct StartupSnapshotFreeze {
    state: Mutex<FreezeState>,
}

/// 进程级共享实例：Daemon 主 turn 与轮后后台任务必须共用同一份冻结表。
pub(crate) fn shared_startup_snapshot_freeze() -> &'static StartupSnapshotFreeze {
    static SHARED: LazyLock<StartupSnapshotFreeze> = LazyLock::new(StartupSnapshotFreeze::default);
    &SHARED
}

impl StartupSnapshotFreeze {
    /// 取本窗口已冻结的快照；没有则返回 None。命中时刷新 LRU 访问序号。
    pub(crate) fn pinned(&self, key: &str) -> Option<Arc<RunStartupSnapshot>> {
        let mut state = self.state.lock().ok()?;
        let next_tick = state.tick.wrapping_add(1);
        state.tick = next_tick;
        let entry = state.entries.get_mut(key)?;
        entry.1 = next_tick;
        Some(Arc::clone(&entry.0))
    }

    /// 冻结本窗口的快照；同一键重复冻结时保持首份不变。
    pub(crate) fn pin(&self, key: &str, snapshot: Arc<RunStartupSnapshot>) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.entries.contains_key(key) {
            return;
        }
        let next_tick = state.tick.wrapping_add(1);
        state.tick = next_tick;
        state.entries.insert(key.to_owned(), (snapshot, next_tick));
        while state.entries.len() > STARTUP_SNAPSHOT_FREEZE_CAP {
            let Some(evicted) = state
                .entries
                .iter()
                .min_by_key(|(_, (_, last_tick))| *last_tick)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            state.entries.remove(&evicted);
        }
    }

    /// 释放某份配置下所有窗口的冻结。
    ///
    /// 用户显式刷新（TUI `/mcp`、网关重探）必须立刻生效，否则冻结会把「我点了刷新」变成
    /// 「刷新了但下一轮还是老前缀」。
    pub(crate) fn release_config(&self, config_path: &Path) {
        let prefix = format!("{}|", canonical_or_original(config_path).display());
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.entries.retain(|key, _| !key.starts_with(&prefix));
    }
}

/// 冻结键：规范化配置路径 + 规范化工作区目录 + 会话 + 当前上下文窗口。
#[must_use]
pub(crate) fn startup_snapshot_freeze_key(
    config_path: &Path,
    cwd: &Path,
    session_id: &str,
) -> String {
    format!(
        "{}|{}|{session_id}|{}",
        canonical_or_original(config_path).display(),
        canonical_or_original(cwd).display(),
        current_window_id(config_path, session_id)
    )
}

fn canonical_or_original(path: &Path) -> std::path::PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn current_window_id(config_path: &Path, session_id: &str) -> String {
    type WindowStampCache = HashMap<std::path::PathBuf, (Option<(u64, u64)>, String)>;
    static CACHE: LazyLock<Mutex<WindowStampCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    let Ok(root) = resolved_axon_root(config_path) else {
        return DEFAULT_WINDOW_ID.to_owned();
    };
    let session_dir = root.join("sessions").join(session_id);
    let notes_path = session_dir.join("session_notes.json");
    let stamp = std::fs::metadata(&notes_path).ok().map(|m| {
        let mtime_ns = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        (mtime_ns, m.len())
    });
    if let Ok(guard) = CACHE.lock()
        && let Some((cached_stamp, cached_window)) = guard.get(&session_dir)
        && *cached_stamp == stamp
    {
        return cached_window.clone();
    }
    let resolved = SessionNotes::load_from_session(&session_dir)
        .ok()
        .flatten()
        .and_then(|notes| notes.current_window_id)
        .unwrap_or_else(|| DEFAULT_WINDOW_ID.to_owned());
    if let Ok(mut guard) = CACHE.lock() {
        if guard.len() >= 512 {
            guard.clear();
        }
        guard.insert(session_dir, (stamp, resolved.clone()));
    }
    resolved
}

#[cfg(test)]
#[path = "run_startup_snapshot_freeze_tests.rs"]
mod tests;
