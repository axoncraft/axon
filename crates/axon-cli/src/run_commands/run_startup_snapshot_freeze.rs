//! 会话级静态前缀冻结。
//!
//! 静态前缀（系统提示、AGENTS.md、记忆、技能目录、MCP 工具表）一旦在会话中途变化，provider
//! 侧整段 prompt cache 作废。这里的策略是：同一会话的同一上下文窗口内复用**第一份**启动快照，
//! 不再按 TTL 复验指纹；只有新会话或换窗才重新构建，届时改动才生效。
//!
//! 冻结不改变失败语义：取不到快照时仍按原有路径现场构建，冻结只是缓存命中的一条快路径。

use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, LazyLock, Mutex},
};

use axon_agent_runtime::{DEFAULT_WINDOW_ID, SessionNotes};

use super::run_session_store::resolved_axon_root;
use super::run_startup_snapshot::RunStartupSnapshot;

/// 冻结条目上限：按会话窗口计数，超出后先进先出淘汰。
const STARTUP_SNAPSHOT_FREEZE_CAP: usize = 16;

#[derive(Default)]
struct FreezeState {
    entries: HashMap<String, Arc<RunStartupSnapshot>>,
    order: VecDeque<String>,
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
    /// 取本窗口已冻结的快照；没有则返回 None。
    pub(crate) fn pinned(&self, key: &str) -> Option<Arc<RunStartupSnapshot>> {
        let state = self.state.lock().ok()?;
        state.entries.get(key).cloned()
    }

    /// 冻结本窗口的快照；同一键重复冻结时保持首份不变。
    pub(crate) fn pin(&self, key: &str, snapshot: Arc<RunStartupSnapshot>) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.entries.contains_key(key) {
            return;
        }
        state.entries.insert(key.to_owned(), snapshot);
        state.order.push_back(key.to_owned());
        while state.order.len() > STARTUP_SNAPSHOT_FREEZE_CAP {
            if let Some(evicted) = state.order.pop_front() {
                state.entries.remove(&evicted);
            }
        }
    }

    /// 释放某份配置下所有窗口的冻结。
    ///
    /// 用户显式刷新（TUI `/mcp`、网关重探）必须立刻生效，否则冻结会把「我点了刷新」变成
    /// 「刷新了但下一轮还是老前缀」。
    pub(crate) fn release_config(&self, config_path: &Path) {
        let prefix = format!("{}|", config_path.display());
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.entries.retain(|key, _| !key.starts_with(&prefix));
        state.order.retain(|key| !key.starts_with(&prefix));
    }
}

/// 冻结键：配置路径 + 工作区目录 + 会话 + 当前上下文窗口。
///
/// 工作区必须进键：启动快照里的 Workspace 指令链、技能目录与 `.mcp.json` 都按 cwd 解析，
/// 同一会话切到另一个工作区却沿用旧快照，模型会按上一个项目的规则干活。切工作区本来就要
/// 重写前缀，重建快照不额外损失命中。
///
/// 窗口身份取自会话便签的 `current_window_id`：换窗即换键，冻结自然失效，不需要额外的
/// 失效通知。
#[must_use]
pub(crate) fn startup_snapshot_freeze_key(
    config_path: &Path,
    cwd: &Path,
    session_id: &str,
) -> String {
    format!(
        "{}|{}|{session_id}|{}",
        config_path.display(),
        cwd.display(),
        current_window_id(config_path, session_id)
    )
}

fn current_window_id(config_path: &Path, session_id: &str) -> String {
    let Ok(root) = resolved_axon_root(config_path) else {
        return DEFAULT_WINDOW_ID.to_owned();
    };
    let session_dir = root.join("sessions").join(session_id);
    SessionNotes::load_from_session(&session_dir)
        .ok()
        .flatten()
        .and_then(|notes| notes.current_window_id)
        .unwrap_or_else(|| DEFAULT_WINDOW_ID.to_owned())
}

#[cfg(test)]
#[path = "run_startup_snapshot_freeze_tests.rs"]
mod tests;
