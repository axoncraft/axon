//! 逐轮事实投影：收口那一批里把答案、读数、工具名与序号边界落成一行。
//!
//! 索引页原本每次都要扫事件日志尾部才凑出这三样；这里在收口时付一次成本，之后翻页是
//! 一次按会话的区间查询。
//!
//! 关键不变量：
//! - 显式携带 `"toolNames": []` 的 `turn_completed` 表示本轮确实未使用工具，不得再回扫日志；
//! - `turn_metrics` 在生产链路里通常晚于 `turn_completed` 独立成批落盘，必须支持按载荷里的
//!   `turnId` / `interactionId` 独立增量合并到对应 `turn_activity` 行；
//! - `turn_completed` / `turn_failed` 标记 `finalized = true`，避免读路径对空回答、失败轮
//!   或注入消息反复回扫日志；`turn_metrics` 只合并读数，不参与收口判定（指标批若先于终态
//!   落库，置位会让读侧在正文到达前认定「已覆盖」，该轮正文被永久略过）；
//! - `first_seq` / `last_seq` 记的是**本批覆盖到的序号区间**，跨批由 UPSERT 的 MIN / MAX
//!   合并成并集；读侧只用它裁剪无归属的跨交互帧，带本交互指纹的帧不受边界影响。

use std::collections::HashMap;

use axon_domain::DaemonSessionId;

use super::SqliteRuntimeStore;
use super::turn_activity_repository::{TurnActivity, upsert_activity};
use crate::ports::RuntimeStoreError;

/// 工具名扫描的帧上限：仅服务老记录（无 `toolNames` 字段），超出只取前面的部分。
const TOOL_SCAN_FRAME_LIMIT: u32 = 4_000;

struct PendingActivity {
    interaction_id: String,
    answer_text: Option<String>,
    /// `Some(vec)` 表示已明确（含零工具 `Some(vec![])`），`None` 仅表示老记录缺失该键。
    tool_names: Option<Vec<String>>,
    metrics_json: Option<String>,
    finalized: bool,
    /// 本批覆盖到的首个事件序号；跨批由写入侧的 MIN 合并。
    first_seq: Option<u64>,
    /// 本批覆盖到的末个事件序号；跨批由写入侧的 MAX 合并。
    last_seq: Option<u64>,
}

impl PendingActivity {
    fn new(interaction_id: String) -> Self {
        Self {
            interaction_id,
            answer_text: None,
            tool_names: Some(Vec::new()),
            metrics_json: None,
            finalized: false,
            first_seq: None,
            last_seq: None,
        }
    }

    /// 记下这一帧的序号：口径是**本批覆盖到的区间**，不是整轮的真实起止。
    ///
    /// 增量批次拿不到一轮开头那些帧的序号，因此只写本批看到的这一段；读侧只拿它裁剪
    /// 无归属（`interaction_tag == 0`）的跨交互帧，带本交互指纹的帧永不被裁，偏窄的
    /// 批区间因此不会让历史帧丢失；跨批由 UPSERT 的 MIN / MAX 合并成并集。
    fn observe_sequence(&mut self, sequence: u64) {
        self.first_seq = Some(self.first_seq.map_or(sequence, |known| known.min(sequence)));
        self.last_seq = Some(self.last_seq.map_or(sequence, |known| known.max(sequence)));
    }
}

/// 从事件载荷提取归属交互标识（兼容 `interactionId` 与 `TurnMetrics` 的 `turnId`）。
fn payload_interaction_id(payload: &serde_json::Value) -> Option<&str> {
    payload
        .get("interactionId")
        .or_else(|| payload.get("turnId"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// 准备一批事件里的逐轮事实。
///
/// 解析、缺工具名时的日志回扫都在这里完成；写事务里只做 upsert，不碰文件。一批里可能
/// 有多轮（重建会把连续的多轮读进同一批），也可能是拆开的 `turn_completed` /
/// `turn_metrics` / `turn_failed` 独立批次，均按交互标识归并。
///
/// 序号边界的口径：写的是**本批覆盖到的序号区间**，不是整轮的真实起止（增量批次拿不到
/// 一轮开头那些帧的序号）。离线整日志重排（`repack_event_log`）补的是全轮边界，两者在
/// UPSERT 里按 MIN / MAX 合并成并集。
pub(super) fn prepare_turn_activities(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    start_sequence: u64,
    events: &[(String, String)],
    now_ms: u64,
) -> Result<Vec<TurnActivity>, RuntimeStoreError> {
    let mut order: Vec<String> = Vec::new();
    let mut by_id: HashMap<String, PendingActivity> = HashMap::new();
    let mut last_terminal_id: Option<String> = None;

    for (offset, (event_type, payload_json)) in events.iter().enumerate() {
        // 一批帧的序号连续：批首序号加批内偏移就是这一帧的序号。
        let sequence = start_sequence.saturating_add(u64::try_from(offset).unwrap_or(u64::MAX));
        match event_type.as_str() {
            "turn_completed" => {
                let Ok(payload) = serde_json::from_str::<serde_json::Value>(payload_json) else {
                    continue;
                };
                let Some(interaction_id) = payload_interaction_id(&payload) else {
                    continue;
                };
                // 关键修复：显式携带 `"toolNames": []` 时保持 `Some(vec![])`，不回扫事件日志；
                // 只有老记录完全不含 `toolNames` 数组字段时才置为 `None` 触发兜底回扫。
                let tool_names = payload
                    .get("toolNames")
                    .and_then(serde_json::Value::as_array)
                    .map(|names| {
                        names
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .filter(|name| !name.is_empty())
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    });
                let answer_text = payload
                    .get("response")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned);
                let entry = upsert_pending(&mut order, &mut by_id, interaction_id);
                entry.observe_sequence(sequence);
                if answer_text.is_some() {
                    entry.answer_text = answer_text;
                }
                entry.tool_names = tool_names;
                entry.finalized = true;
                last_terminal_id = Some(interaction_id.to_owned());
            }
            "turn_failed" => {
                let Ok(payload) = serde_json::from_str::<serde_json::Value>(payload_json) else {
                    continue;
                };
                let Some(interaction_id) = payload_interaction_id(&payload) else {
                    continue;
                };
                let entry = upsert_pending(&mut order, &mut by_id, interaction_id);
                entry.observe_sequence(sequence);
                entry.finalized = true;
                last_terminal_id = Some(interaction_id.to_owned());
            }
            "turn_metrics" => {
                // `turn_metrics` 可能与 `turn_completed` 同批落盘，也可能独立成批（生产常态）：
                // 优先取载荷里的 `turnId` / `interactionId`，缺失时退回本批最近一条终态。
                let parsed_id = serde_json::from_str::<serde_json::Value>(payload_json)
                    .ok()
                    .and_then(|payload| payload_interaction_id(&payload).map(str::to_owned));
                let target_id = parsed_id.or_else(|| last_terminal_id.clone());
                let Some(interaction_id) = target_id else {
                    continue;
                };
                let entry = upsert_pending(&mut order, &mut by_id, &interaction_id);
                entry.observe_sequence(sequence);
                entry.metrics_json = Some(payload_json.clone());
                // 指标批不代表整轮收口：收口只由 `turn_completed` / `turn_failed` 判定。
                // 这里若也置 finalized，一旦发射顺序变化（指标先于终态落库），读侧会在正文
                // 到达前认定「已覆盖」，这一轮的正文被永久略过。
            }
            _ => {}
        }
    }

    let mut activities = Vec::with_capacity(order.len());
    for id in order {
        let Some(row) = by_id.remove(&id) else {
            continue;
        };
        // 老记录没有 toolNames 字段：退回按这一次交互的有界扫描（有上限、且要求索引可用）。
        let tool_names = row
            .tool_names
            .unwrap_or_else(|| tool_names_for(store, session_id, &row.interaction_id));
        activities.push(TurnActivity {
            session_id: session_id.as_str().to_owned(),
            interaction_id: row.interaction_id,
            // 排序不靠这一列（读侧按 interaction 主键取），落收口时刻便于排查。
            received_at_ms: now_ms,
            answer_text: row.answer_text,
            tool_names,
            metrics_json: row.metrics_json,
            finalized: row.finalized,
            first_seq: row.first_seq,
            last_seq: row.last_seq,
        });
    }
    Ok(activities)
}

fn upsert_pending<'a>(
    order: &mut Vec<String>,
    by_id: &'a mut HashMap<String, PendingActivity>,
    interaction_id: &str,
) -> &'a mut PendingActivity {
    if !by_id.contains_key(interaction_id) {
        order.push(interaction_id.to_owned());
        by_id.insert(
            interaction_id.to_owned(),
            PendingActivity::new(interaction_id.to_owned()),
        );
    }
    by_id
        .get_mut(interaction_id)
        .expect("刚插入的待投影项必存在")
}

/// 在调用方的事务里写入准备好的逐轮事实；与快照、累计指标共用一次提交。
pub(super) fn write_turn_activities(
    connection: &rusqlite::Connection,
    activities: &[TurnActivity],
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    for activity in activities {
        upsert_activity(connection, activity, now_ms)?;
    }
    Ok(())
}

/// 单测入口：准备并独立提交一批逐轮事实。
#[cfg(test)]
pub(super) fn project_turn_activity(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    events: &[(String, String)],
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    project_turn_activity_at(store, session_id, 1, events, now_ms)
}

/// 带起始序号的单测入口：验证跨批合并与序号边界维护。
#[cfg(test)]
pub(super) fn project_turn_activity_at(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    start_sequence: u64,
    events: &[(String, String)],
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    let activities = prepare_turn_activities(store, session_id, start_sequence, events, now_ms)?;
    let mut connection = store.connection()?;
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
    write_turn_activities(&transaction, &activities, now_ms)?;
    transaction
        .commit()
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))
}

/// 这一轮用过哪些工具：只扫它自己的帧，且有帧数上限。
fn tool_names_for(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    interaction_id: &str,
) -> Vec<String> {
    let path = store.event_log(session_id).path();
    if !path.exists() || !axon_eventlog::index_is_fresh(&path) {
        return Vec::new();
    }
    let Ok(records) = axon_eventlog::read_interaction_after(
        &path,
        interaction_id,
        0,
        TOOL_SCAN_FRAME_LIMIT as usize,
    ) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for record in records {
        let Some(name) = record
            .payload
            .get("kind")
            .and_then(|kind| kind.get("payload"))
            .filter(|_| {
                record
                    .payload
                    .get("kind")
                    .and_then(|kind| kind.get("type"))
                    .and_then(serde_json::Value::as_str)
                    == Some("toolCall")
            })
            .and_then(|call| call.get("toolName"))
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names
}
