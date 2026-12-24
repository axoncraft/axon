//! Thread 维护型操作：全量投影扫描与子会话来源标注。
//!
//! 与主流程分开成文件，是因为它们不参与一轮对话的写入路径：扫描服务用量投影与
//! 保留策略，来源标注只决定界面名册列不列这条会话。

use std::path::Path;

use crate::{
    application::projection::project_threads,
    domain::{
        ThreadDetail, ThreadEvent, ThreadEventRecord, ThreadHistoryItem, ThreadId, TurnStatus,
    },
    infrastructure::JsonlThreadEventStore,
    ports::ThreadEventStore,
};

use super::thread_service::ThreadService;

impl ThreadService<JsonlThreadEventStore> {
    /// 投影全部 thread 详情；单个 shard 损坏时跳过它，不影响其他会话的只读投影。
    ///
    /// 用量投影与保留策略需要遍历所有轮次：一次扫描 + 一次投影，避免逐会话重复读盘。
    pub fn scan_threads(&self, root: &Path) -> Result<Vec<ThreadDetail>, String> {
        let scan = self.store.scan_all(root)?;
        Ok(project_threads(&scan.records))
    }

    /// 判定一条 thread 是否有重复落盘的历史 item 帧可合并（只读）。
    pub fn plan_thread_item_repack(
        &self,
        root: &Path,
        thread_id: &str,
    ) -> Result<ThreadItemRepackOutcome, String> {
        let (detail, _) = self.project_thread_with_tail(root, thread_id)?;
        if has_active_turn(&detail) {
            return Ok(ThreadItemRepackOutcome::SkippedActive);
        }
        let records = self.store.read_thread(root, thread_id)?;
        let Some((_, dropped)) = compress_turn_items_records(&records) else {
            return Ok(ThreadItemRepackOutcome::Clean);
        };
        Ok(ThreadItemRepackOutcome::Candidate(ThreadItemRepackPlan {
            records_before: records.len(),
            records_after: records.len().saturating_sub(dropped),
            dropped_item_events: dropped,
        }))
    }

    /// 合并同一 turn 重复落盘的 `TurnItemsAppended` 并原子重写分片；返回是否真的重写。
    ///
    /// 合并只允许改变事件形态：写前对重排前后的投影做逐字段比对，不等价就拒绝写入。
    /// 仍有 active turn 时跳过（避免与正在追加的写方互相覆盖）。
    pub fn repack_thread_items(&self, root: &Path, thread_id: &str) -> Result<bool, String> {
        let (detail, expected_sequence) = self.project_thread_with_tail(root, thread_id)?;
        if has_active_turn(&detail) {
            return Ok(false);
        }
        let records = self.store.read_thread(root, thread_id)?;
        let Some((compressed, dropped)) = compress_turn_items_records(&records) else {
            return Ok(false);
        };
        let projected = project_threads(&compressed)
            .into_iter()
            .find(|candidate| candidate.thread.thread_id == thread_id);
        if projected.as_ref() != Some(&detail) {
            return Err(format!(
                "thread {thread_id} 合并前后投影不一致（待合并帧 {dropped}），放弃重写"
            ));
        }
        self.store
            .rewrite_thread_with_records(root, thread_id, expected_sequence, &compressed)?;
        Ok(true)
    }
}

/// 历史 item 合并计划。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadItemRepackPlan {
    /// 合并前的记录条数。
    pub records_before: usize,
    /// 合并后的记录条数。
    pub records_after: usize,
    /// 被合并掉的 `TurnItemsAppended` 帧数。
    pub dropped_item_events: usize,
}

/// 单条 thread 的重排判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadItemRepackOutcome {
    /// 没有可合并的重复 item 帧。
    Clean,
    /// 仍有 active turn，跳过（避免与正在追加的写方互相覆盖）。
    SkippedActive,
    /// 存在可合并帧。
    Candidate(ThreadItemRepackPlan),
}

fn has_active_turn(detail: &ThreadDetail) -> bool {
    detail
        .turns
        .iter()
        .any(|turn| turn.status == TurnStatus::Active)
}

/// 合并同一 turn 的多次 `TurnItemsAppended`：每个 turn 只在最后一次的位置保留一条。
///
/// 合并口径与投影的按身份 upsert 完全一致（同身份原位替换、新身份追加）；输出记录按
/// 新顺序从 0 重新编号。没有可合并的重复帧时返回 `None`。
fn compress_turn_items_records(
    records: &[ThreadEventRecord],
) -> Option<(Vec<ThreadEventRecord>, usize)> {
    use std::collections::HashMap;

    let mut item_event_counts: HashMap<&str, usize> = HashMap::new();
    for record in records {
        if let ThreadEvent::TurnItemsAppended { turn_id, .. } = &record.event {
            *item_event_counts.entry(turn_id.as_str()).or_default() += 1;
        }
    }
    let dropped: usize = item_event_counts
        .values()
        .map(|count| count.saturating_sub(1))
        .sum();
    if dropped == 0 {
        return None;
    }

    let mut merged: HashMap<&str, Vec<ThreadHistoryItem>> = HashMap::new();
    for record in records {
        let ThreadEvent::TurnItemsAppended { turn_id, items } = &record.event else {
            continue;
        };
        let list = merged.entry(turn_id.as_str()).or_default();
        for item in items {
            if let Some(existing) = list
                .iter_mut()
                .find(|existing| existing.identity() == item.identity())
            {
                *existing = item.clone();
            } else {
                list.push(item.clone());
            }
        }
    }

    let last_positions: HashMap<&str, usize> = records
        .iter()
        .enumerate()
        .filter_map(|(index, record)| match &record.event {
            ThreadEvent::TurnItemsAppended { turn_id, .. } => Some((turn_id.as_str(), index)),
            _ => None,
        })
        .collect();

    let mut output = Vec::with_capacity(records.len().saturating_sub(dropped));
    for (index, record) in records.iter().enumerate() {
        match &record.event {
            ThreadEvent::TurnItemsAppended { turn_id, .. } => {
                if last_positions.get(turn_id.as_str()) != Some(&index) {
                    continue;
                }
                output.push(ThreadEventRecord {
                    sequence: 0,
                    recorded_at_ms: record.recorded_at_ms,
                    event: ThreadEvent::TurnItemsAppended {
                        turn_id: turn_id.clone(),
                        items: merged.remove(turn_id.as_str()).unwrap_or_default(),
                    },
                    ..record.clone()
                });
            }
            _ => output.push(record.clone()),
        }
    }
    for (sequence, record) in output.iter_mut().enumerate() {
        record.sequence = u64::try_from(sequence).unwrap_or(u64::MAX);
    }
    Some((output, dropped))
}

impl<S> ThreadService<S>
where
    S: ThreadEventStore,
{
    /// 标注子会话来源；重复标注以最后一次为准。
    pub fn annotate_child_origin(
        &self,
        root: &Path,
        command: AnnotateChildOriginCommand,
    ) -> Result<(), String> {
        self.read_thread(root, &command.thread_id)?;
        self.append_simple(
            root,
            &command.thread_id,
            command.recorded_at_ms,
            ThreadEvent::ThreadAnnotated {
                child_origin: Some(command.origin),
            },
        )
    }
}

/// 标注子会话来源的命令。
#[derive(Debug, Clone)]
pub struct AnnotateChildOriginCommand {
    /// Thread ID。
    pub thread_id: ThreadId,
    /// 记录时间。
    pub recorded_at_ms: u64,
    /// 来源标识：用户可见的委派还是运行侧内务。
    pub origin: String,
}
impl<S> ThreadService<S>
where
    S: ThreadEventStore,
{
    /// 追加 active turn 的增量历史 item；调用方已持有激活快照时用它省掉一次整读。
    pub fn append_turn_items_at_sequence(
        &self,
        root: &Path,
        thread_id: &str,
        turn_id: String,
        items: Vec<crate::domain::ThreadHistoryItem>,
        recorded_at_ms: u64,
        next_sequence: u64,
    ) -> Result<(), String> {
        let record = crate::domain::ThreadEventRecord {
            schema_version: crate::application::THREAD_EVENT_SCHEMA_VERSION,
            thread_id: thread_id.to_owned(),
            sequence: next_sequence,
            recorded_at_ms,
            event: ThreadEvent::TurnItemsAppended { turn_id, items },
        };
        self.store
            .append_at_expected_sequence(root, &record, next_sequence.saturating_sub(1))
    }

    /// 失败收口：补未落盘的 item（可选）并写失败终态，只做序号乐观校验、不再整读 thread。
    ///
    /// 只给已经握有完整 detail 的调用方用（失败收尾）：active turn 由调用方从 detail
    /// 确认，这里省掉 `append_turn_items` 与 `fail_turn` 各自的一次整读校验；写前仍用
    /// 激活快照的下一序号做乐观校验，期间有人追加就拒绝覆盖。
    pub fn fail_active_turn(
        &self,
        root: &Path,
        thread_id: &str,
        turn_id: &str,
        items: Vec<crate::domain::ThreadHistoryItem>,
        failure: axon_domain::RuntimeFailure,
        recorded_at_ms: u64,
    ) -> Result<(), String> {
        let mut sequence = self
            .store
            .read_thread_activation(root, thread_id)?
            .next_sequence;
        if !items.is_empty() {
            let record = crate::domain::ThreadEventRecord {
                schema_version: crate::application::THREAD_EVENT_SCHEMA_VERSION,
                thread_id: thread_id.to_owned(),
                sequence,
                recorded_at_ms,
                event: ThreadEvent::TurnItemsAppended {
                    turn_id: turn_id.to_owned(),
                    items,
                },
            };
            self.store
                .append_at_expected_sequence(root, &record, sequence.saturating_sub(1))?;
            sequence = sequence.saturating_add(1);
        }
        let record = crate::domain::ThreadEventRecord {
            schema_version: crate::application::THREAD_EVENT_SCHEMA_VERSION,
            thread_id: thread_id.to_owned(),
            sequence,
            recorded_at_ms,
            event: ThreadEvent::TurnFailed {
                turn_id: turn_id.to_owned(),
                failure,
            },
        };
        self.store
            .append_at_expected_sequence(root, &record, sequence.saturating_sub(1))
    }
}
