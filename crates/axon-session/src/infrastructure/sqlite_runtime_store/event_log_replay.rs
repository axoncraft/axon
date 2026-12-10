//! 事件回源读取。
//!
//! ## 为什么不做分页限时
//!
//! 曾经在这里按块读取、累计到时间预算就提前收尾，理由来自 2026-12-02 事故里
//! `投影回源失败 耗时26011ms` 的长读。但实测否定了这个前提：
//!
//! - 事件面是**普通文件读**，不挂 SQLite 读事务，长读不会持有读标记、也不会阻止
//!   WAL 回写收敛。真正拖住回写的是 `hydrate_archived_page` 的归档查询，不是这里的
//!   解压。
//! - `read_after` 每次调用都重新 `index::load` 加载整份索引。分页把「一次调用读满」
//!   拆成「每 256 条一次」，单次 `replay_events` 的开销因此翻倍；而历史加载器本身
//!   就是每页 100 条循环（`HISTORY_REPLAY_PAGE_SIZE`），18272 条的会话要跑 183 轮，
//!   叠加后直接把 `/interactions` 端点推过网关全局超时（实测 >40 秒不返回，改造前
//!   峰值 13.5 秒）。
//!
//! 结论：这里的「一次读满」是正确语义，分页既没有换来读标记释放，又实打实地放大了
//! 索引加载次数。长读的治理应该在归档查询侧，不在这一层。

use axon_domain::{DaemonSessionId, InteractionId};
use axon_eventlog::RuntimeEventRecord;

use super::super::SqliteRuntimeStore;
use super::super::event_body_tiering;
use super::{from_runtime_record, log_error};
use crate::domain::runtime::SessionEventRecord;
use crate::ports::RuntimeStoreError;

/// 读取序号严格大于 `after_sequence` 的至多 `limit` 条事件。
pub(super) fn read_events(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    after_sequence: u64,
    limit: u32,
) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
    let path = store.event_log(session_id).path();
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    if limit == 0 || !path.exists() {
        return Ok(Vec::new());
    }
    let collected: Vec<RuntimeEventRecord> =
        axon_eventlog::read_after(&path, after_sequence, limit).map_err(log_error)?;
    // 整条会话回放同样要拿到正文：被分级的旧交互按归档回源，归档缺失时降级为占位。
    let records = event_body_tiering::hydrate_archived_page(store, session_id, collected);
    Ok(records
        .iter()
        .map(|record| from_runtime_record(session_id, record))
        .collect())
}

/// 读取某条 Interaction 在 `after_sequence` 之后的至多 `limit` 条事件。
pub(super) fn read_interaction_events(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    interaction_id: &InteractionId,
    after_sequence: u64,
    limit: u32,
) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
    let path = store.event_log(session_id).path();
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    if limit == 0 || !path.exists() {
        return Ok(Vec::new());
    }
    // 按键取帧并叠加 `turn_activity` 序号边界，跳过该轮范围之外的历史跨交互帧。
    let seq_bounds = store
        .turn_activity_seq_bounds(session_id.as_str(), interaction_id.as_str())
        .ok()
        .flatten();
    let collected: Vec<RuntimeEventRecord> = axon_eventlog::read_interaction_after_bounded(
        &path,
        interaction_id.as_str(),
        after_sequence,
        limit,
        seq_bounds,
    )
    .map_err(log_error)?;
    // 被分级的正文按需从归档回源；归档已回收时降级为占位记录。
    let records = event_body_tiering::hydrate_archived_records(
        store,
        session_id,
        interaction_id.as_str(),
        collected,
    );
    Ok(records
        .iter()
        .map(|record| from_runtime_record(session_id, record))
        .collect())
}

#[cfg(test)]
#[path = "event_log_replay_tests.rs"]
mod tests;
