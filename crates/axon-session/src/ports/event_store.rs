//! Thread 事件存储端口。

use std::path::Path;

use crate::domain::ThreadEventRecord;

/// Thread 启动链路使用的轻量激活快照。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThreadActivationSnapshot {
    /// 事件流中是否存在 thread 起始或 checkpoint。
    pub exists: bool,
    /// 下一个可写入事件序号。
    pub next_sequence: u64,
    /// 当前 active turn；正常聚合最多存在一个。
    pub active_turn_id: Option<String>,
    /// 最近一次启动的 turn 标识（含已收口的）。
    ///
    /// 崩溃恢复要在「同一个 turn 是否已经存在」上做幂等判断：只看 active 不够，
    /// 因为启动收敛会先把上一进程遗留的 active 收口成终态，此时 active 已空，
    /// 单靠 active 判定就会把同一条用户消息再写一遍。
    pub last_turn_id: Option<String>,
}

impl ThreadActivationSnapshot {
    /// 从完整事件流推导激活状态；默认端口实现和兜底路径共用。
    pub fn from_records(records: &[ThreadEventRecord]) -> Self {
        let latest_sequence = records.iter().map(|record| record.sequence).max();
        let mut active_turn_ids = Vec::new();
        let mut last_turn_id = None;
        for record in records {
            apply_activation_event(&mut active_turn_ids, &mut last_turn_id, record);
        }
        Self {
            exists: latest_sequence.is_some(),
            next_sequence: latest_sequence.map_or(0, |sequence| sequence + 1),
            active_turn_id: active_turn_ids.last().cloned(),
            last_turn_id,
        }
    }
}

fn apply_activation_event(
    active_turn_ids: &mut Vec<String>,
    last_turn_id: &mut Option<String>,
    record: &ThreadEventRecord,
) {
    use crate::domain::{ThreadEvent, TurnStatus};

    if record.thread_id.is_empty() {
        return;
    }
    match &record.event {
        ThreadEvent::ThreadStarted { .. } => {
            active_turn_ids.clear();
        }
        ThreadEvent::ThreadCheckpoint { detail } => {
            if let Some(turn) = detail.turns.last() {
                *last_turn_id = Some(turn.turn_id.clone());
            }
            *active_turn_ids = detail
                .turns
                .iter()
                .filter(|turn| turn.status == TurnStatus::Active)
                .map(|turn| turn.turn_id.clone())
                .collect();
        }
        ThreadEvent::TurnStarted { turn } => {
            *last_turn_id = Some(turn.turn_id.clone());
            active_turn_ids.retain(|active| active != &turn.turn_id);
            active_turn_ids.push(turn.turn_id.clone());
        }
        ThreadEvent::TurnItemsAppended { .. } => {}
        ThreadEvent::TurnCompleted { turn } => {
            if turn.status == TurnStatus::Active {
                if !active_turn_ids.contains(&turn.turn_id) {
                    active_turn_ids.push(turn.turn_id.clone());
                }
            } else {
                active_turn_ids.retain(|active| active != &turn.turn_id);
            }
        }
        ThreadEvent::TurnInterrupted { turn_id, .. } | ThreadEvent::TurnFailed { turn_id, .. } => {
            active_turn_ids.retain(|active| active != turn_id);
        }
        ThreadEvent::ThreadResumed
        | ThreadEvent::ThreadCompacted { .. }
        | ThreadEvent::ThreadForked { .. }
        | ThreadEvent::ThreadNamed { .. }
        | ThreadEvent::ThreadAnnotated { .. }
        | ThreadEvent::TurnMetadataPatched { .. }
        | ThreadEvent::ToolResultsFolded { .. }
        | ThreadEvent::ThreadArchived
        | ThreadEvent::ThreadUnarchived
        | ThreadEvent::ThreadClosed => {}
    }
}

/// Thread 事件存储。
pub trait ThreadEventStore {
    /// 追加一条事件。
    fn append(&self, root: &Path, record: &ThreadEventRecord) -> Result<(), String>;

    /// 这条 thread 是否留下了未完成写入的痕迹（重写临时文件等）。
    ///
    /// 只用于把「读不到任何事件」区分为「从不存在」与「数据不完整」：前者可以新建，
    /// 后者必须报错。默认实现按「没有痕迹」处理，只有真正落盘的存储才需要覆盖。
    fn has_unfinished_write(&self, _root: &Path, _thread_id: &str) -> bool {
        false
    }

    /// 在「当前末尾序号等于期望值」的前提下追加一条事件。
    ///
    /// 与 `append` 的区别是带回执校验：读了末尾再写，若期间别人已经写过，拒绝覆盖。
    /// 低频路径（修复、收口）用它避免把并发的两次读改写都落成同一个序号；热路径的
    /// 普通追加仍走 `append`，不为多数情况付读取代价。
    fn append_at_expected_sequence(
        &self,
        root: &Path,
        record: &ThreadEventRecord,
        expected_sequence: u64,
    ) -> Result<(), String> {
        let current = self.read_thread(root, &record.thread_id)?;
        let current_sequence = current.last().map_or(0, |event| event.sequence);
        if current_sequence != expected_sequence {
            return Err(format!(
                "thread event sequence conflict: expected={expected_sequence} actual={current_sequence}"
            ));
        }
        self.append(root, record)
    }

    /// 用完整 checkpoint 替换指定 thread 的历史事件。
    fn replace_thread_with_checkpoint(
        &self,
        root: &Path,
        checkpoint: &ThreadEventRecord,
        expected_sequence: u64,
    ) -> Result<(), String> {
        let current_sequence = self
            .read_thread(root, &checkpoint.thread_id)?
            .last()
            .map_or(0, |record| record.sequence);
        if current_sequence != expected_sequence {
            return Err(format!(
                "thread history version conflict: expected={} actual={}",
                expected_sequence, current_sequence
            ));
        }
        self.append(root, checkpoint)
    }

    /// 读取全部事件。
    fn read_all(&self, root: &Path) -> Result<Vec<ThreadEventRecord>, String>;

    /// 读取指定 thread 的事件；旧实现默认从全量事件中过滤。
    fn read_thread(&self, root: &Path, thread_id: &str) -> Result<Vec<ThreadEventRecord>, String> {
        Ok(self
            .read_all(root)?
            .into_iter()
            .filter(|record| record.thread_id == thread_id)
            .collect())
    }

    /// 读取启动链路所需的最小激活状态。
    fn read_thread_activation(
        &self,
        root: &Path,
        thread_id: &str,
    ) -> Result<ThreadActivationSnapshot, String> {
        Ok(ThreadActivationSnapshot::from_records(
            &self.read_thread(root, thread_id)?,
        ))
    }

    /// 获取指定 thread 的下一个事件序列号。
    fn next_sequence(&self, root: &Path, thread_id: &str) -> Result<u64, String> {
        Ok(self.read_thread_activation(root, thread_id)?.next_sequence)
    }
}
