//! Agent turn 资源可检测性快照（进程内、零锁、零提示）。
//!
//! 只记录「当前正在执行几轮 turn、最近一轮的工具轮次 / 总耗时 / 工具输出字节」，
//! 供资源遥测采样附带落盘；不改变 turn 行为，也不向模型注入任何提示。

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// 一次读取得到的 turn 活性快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AgentTurnActivitySnapshot {
    /// 当前正在执行的 turn 数。
    pub active_turns: u32,
    /// 最近结束的一轮 turn 累计工具轮次。
    pub last_turn_tool_rounds: u32,
    /// 最近结束的一轮 turn 总耗时（毫秒）。
    pub last_turn_total_ms: u64,
    /// 最近结束的一轮 turn 工具结果输出总字节数。
    pub last_turn_tool_result_bytes: u64,
}

/// 进程内 turn 活性计数器；可本地实例化，单测互不干扰。
#[derive(Debug, Default)]
pub struct AgentTurnActivity {
    active_turns: AtomicU32,
    last_turn_tool_rounds: AtomicU32,
    last_turn_total_ms: AtomicU64,
    last_turn_tool_result_bytes: AtomicU64,
}

impl AgentTurnActivity {
    /// 新建独立计数器。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 开始一轮 turn：活动数 +1，返回 Drop 时自动收口的 guard。
    #[must_use]
    pub fn begin(self: &Arc<Self>) -> AgentTurnGuard {
        self.active_turns.fetch_add(1, Ordering::Relaxed);
        AgentTurnGuard {
            activity: Arc::clone(self),
            started_at: Instant::now(),
            tool_rounds: 0,
            tool_result_bytes: 0,
        }
    }

    /// 读取当前快照。
    #[must_use]
    pub fn snapshot(&self) -> AgentTurnActivitySnapshot {
        AgentTurnActivitySnapshot {
            active_turns: self.active_turns.load(Ordering::Relaxed),
            last_turn_tool_rounds: self.last_turn_tool_rounds.load(Ordering::Relaxed),
            last_turn_total_ms: self.last_turn_total_ms.load(Ordering::Relaxed),
            last_turn_tool_result_bytes: self.last_turn_tool_result_bytes.load(Ordering::Relaxed),
        }
    }
}

/// 进程级共享 turn 活性计数器。
#[must_use]
pub fn global_turn_activity() -> &'static Arc<AgentTurnActivity> {
    static GLOBAL: OnceLock<Arc<AgentTurnActivity>> = OnceLock::new();
    GLOBAL.get_or_init(|| Arc::new(AgentTurnActivity::new()))
}

/// 一轮 turn 的 RAII 收口句柄：Drop 时扣回活动数并写入 `last_*` 三项。
#[derive(Debug)]
pub struct AgentTurnGuard {
    activity: Arc<AgentTurnActivity>,
    started_at: Instant,
    tool_rounds: u32,
    tool_result_bytes: u64,
}

impl AgentTurnGuard {
    /// 同步本轮累计工具轮次。
    pub fn set_tool_rounds(&mut self, tool_rounds: u32) {
        self.tool_rounds = tool_rounds;
    }

    /// 累加本轮工具结果输出字节数。
    pub fn add_tool_result_bytes(&mut self, bytes: u64) {
        self.tool_result_bytes = self.tool_result_bytes.saturating_add(bytes);
    }

    /// 累加一批消息中 `provider_metadata.tool_result.output` 的字节数。
    pub fn add_tool_result_outputs(&mut self, messages: &[crate::AgentModelMessage]) {
        for message in messages {
            if let Some(output_len) = message
                .provider_metadata
                .as_ref()
                .and_then(|metadata| metadata.tool_result.as_ref())
                .map(|result| result.output.len())
            {
                self.add_tool_result_bytes(u64::try_from(output_len).unwrap_or(u64::MAX));
            }
        }
    }
}

impl Drop for AgentTurnGuard {
    fn drop(&mut self) {
        let elapsed_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.activity
            .last_turn_tool_rounds
            .store(self.tool_rounds, Ordering::Relaxed);
        self.activity
            .last_turn_total_ms
            .store(elapsed_ms, Ordering::Relaxed);
        self.activity
            .last_turn_tool_result_bytes
            .store(self.tool_result_bytes, Ordering::Relaxed);
        self.activity.active_turns.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn begin_tracks_active_and_records_last_on_drop() {
        let activity = Arc::new(AgentTurnActivity::new());
        let mut guard = activity.begin();
        assert_eq!(activity.snapshot().active_turns, 1);
        guard.set_tool_rounds(3);
        guard.add_tool_result_bytes(10);
        guard.add_tool_result_bytes(25);
        thread::sleep(Duration::from_millis(5));
        drop(guard);

        let snapshot = activity.snapshot();
        assert_eq!(snapshot.active_turns, 0);
        assert_eq!(snapshot.last_turn_tool_rounds, 3);
        assert_eq!(snapshot.last_turn_tool_result_bytes, 35);
        assert!(snapshot.last_turn_total_ms >= 1, "耗时应被写入");
    }

    #[test]
    fn early_drop_still_decrements_active() {
        let activity = Arc::new(AgentTurnActivity::new());
        {
            let guard = activity.begin();
            assert_eq!(activity.snapshot().active_turns, 1);
            drop(guard);
        }
        let snapshot = activity.snapshot();
        assert_eq!(snapshot.active_turns, 0);
        assert_eq!(snapshot.last_turn_tool_rounds, 0);
        assert_eq!(snapshot.last_turn_tool_result_bytes, 0);
    }

    #[test]
    fn concurrent_guards_keep_exact_active_count() {
        let activity = Arc::new(AgentTurnActivity::new());
        let first = activity.begin();
        let second = activity.begin();
        assert_eq!(activity.snapshot().active_turns, 2);
        drop(first);
        assert_eq!(activity.snapshot().active_turns, 1);
        drop(second);
        assert_eq!(activity.snapshot().active_turns, 0);
    }

    #[test]
    fn global_snapshot_is_readable() {
        let guard = global_turn_activity().begin();
        let snapshot = global_turn_activity().snapshot();
        assert!(snapshot.active_turns >= 1);
        drop(guard);
    }
}
