//! 交互历史页的帧压缩与响应字节预算。
//!
//! 历史页是给界面重放用的读法，不是 durable 日志的镜像。两类帧原样下发会把单页
//! 撑到几十 MB：
//!
//! 1. 运行中工具结果的进度/输出快照：每个输出分片都携带一份完整状态，同一
//!    `partId` 在历史回放里只有最后一条有意义（界面按 `partId` 覆盖单元，完成回执
//!    另带最终摘要）。
//! 2. 单页总字节数：只有帧数上限挡不住单帧体积，响应可能越过客户端传输层的读体
//!    上限（ureq 默认 10 MiB）。历史页因此再叠一层字节预算，触达即提前封页，由
//!    `nextAfter` 续读补齐。

use axon_domain::{DaemonSessionId, InteractionId};
use axon_session::SessionEventRecord;
use serde::Deserialize;
use std::collections::HashMap;

/// 单页历史响应的估算字节预算。
///
/// 按响应 JSON 的序列化体积估算（含字符串转义余量），实际响应留有余量地落在
/// 客户端默认 10 MiB 读体上限之下：旧客户端连新服务端也不会再撞上限。
pub(super) const MAX_HISTORY_PAGE_BYTES: usize = 4 * 1024 * 1024;
/// 响应信封与末尾合成状态帧的固定预留。
pub(super) const HISTORY_PAGE_RESERVED_BYTES: usize = 4 * 1024;
/// 每条帧外层字段（eventType/cursor/replay 与分隔符）的保守估算。
const HISTORY_EVENT_ENVELOPE_BYTES: usize = 160;

/// 历史页组装共享的归属与尾锚点上下文。
#[derive(Clone, Copy)]
pub(super) struct HistoryPageContext<'a> {
    pub(super) session_id: &'a DaemonSessionId,
    pub(super) interaction_id: &'a InteractionId,
    pub(super) tail_sequence: u64,
}

/// 估算一条历史帧在响应 JSON 中的字节占用。
///
/// `payloadJson` 作为 JSON 字符串嵌进外层响应：其中每个引号都要转义，实测总膨胀
/// 约 16%。这里按 25% 计转义并叠加固定帧壳，宁可高估，也不让响应越出预算。
#[must_use]
pub(super) fn estimated_history_event_bytes(event_type_len: usize, payload_len: usize) -> usize {
    (event_type_len.saturating_add(payload_len).saturating_mul(5) / 4)
        .saturating_add(HISTORY_EVENT_ENVELOPE_BYTES)
}

/// 在当前已用字节上再加一条帧后，是否越出单页预算（含信封与终态帧预留）。
#[must_use]
pub(super) fn would_exceed_page_budget(used_bytes: usize, event_bytes: usize) -> bool {
    used_bytes
        .saturating_add(event_bytes)
        .saturating_add(HISTORY_PAGE_RESERVED_BYTES)
        > MAX_HISTORY_PAGE_BYTES
}

/// 记录历史页跳过的归档占位帧数，留痕供排障。
pub(super) fn warn_skipped_archived(
    session_id: &str,
    interaction_id: &str,
    scope: &str,
    missing_archives: usize,
) {
    if missing_archives == 0 {
        return;
    }
    axon_logger::warning(&format!(
        "[gateway-http] session={session_id} interaction={interaction_id} {scope}跳过 {missing_archives} 条缺失外置正文的事件"
    ));
}

#[derive(Deserialize)]
struct WireEventPeek {
    #[serde(default)]
    kind: Option<WireKindPeek>,
}

#[derive(Deserialize)]
struct WireKindPeek {
    #[serde(rename = "type", default)]
    kind_type: Option<String>,
    #[serde(default)]
    payload: Option<WireToolResultPeek>,
}

#[derive(Deserialize, Default)]
struct WireToolResultPeek {
    #[serde(rename = "partId", default)]
    part_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

/// 一条 `toolResult` 帧用于压缩判定的最小信息。
struct ToolResultProbe {
    part_id: String,
    running: bool,
}

/// 读取 wire 帧的 `kind.type == toolResult` 与 `partId`/`status`。
///
/// 只在载荷字面量出现 `toolResult` 时才尝试解析；解析失败或形态不符一律当作
/// 非候选跳过（不参与压缩，绝不会被误删）。其余字段由 serde 跳过，不为几万字节
/// 的预览文本保留副本。
fn probe_tool_result(event: &SessionEventRecord) -> Option<ToolResultProbe> {
    if event.event_type != "wire_event" || !event.payload_json.contains("toolResult") {
        return None;
    }
    let peek: WireEventPeek = serde_json::from_str(&event.payload_json).ok()?;
    let kind = peek.kind?;
    if kind.kind_type.as_deref() != Some("toolResult") {
        return None;
    }
    let payload = kind.payload?;
    let part_id = payload.part_id.filter(|id| !id.is_empty())?;
    Some(ToolResultProbe {
        part_id,
        running: payload.status.as_deref() == Some("running"),
    })
}

/// 压缩同一 `partId` 被后续帧覆盖的运行中 `toolResult` 快照。
///
/// 只丢弃 `status=running` 且同一 `partId` 在页内还有更晚 `toolResult` 的帧；
/// 完成/失败回执、其它事件类型与相对顺序原样保留。末尾没有更晚帧的运行中快照
/// 仍保留一条，进行中的轮次因此仍能显示当前工具状态。
pub(super) fn compact_superseded_tool_progress<'a>(
    records: &[&'a SessionEventRecord],
) -> Vec<&'a SessionEventRecord> {
    if records.len() <= 1 {
        return records.to_vec();
    }
    let mut probes: Vec<Option<ToolResultProbe>> = Vec::with_capacity(records.len());
    let mut last_result: HashMap<String, usize> = HashMap::new();
    let mut has_candidate = false;
    for (index, record) in records.iter().enumerate() {
        let probe = probe_tool_result(record);
        if let Some(probe) = probe.as_ref() {
            has_candidate = true;
            last_result.insert(probe.part_id.clone(), index);
        }
        probes.push(probe);
    }
    if !has_candidate {
        return records.to_vec();
    }
    records
        .iter()
        .enumerate()
        .filter_map(|(index, record)| {
            let superseded = probes[index].as_ref().is_some_and(|probe| {
                probe.running
                    && last_result
                        .get(&probe.part_id)
                        .is_some_and(|last| *last > index)
            });
            (!superseded).then_some(*record)
        })
        .collect()
}
