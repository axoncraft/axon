//! Thread 结构化历史到 runtime 模型消息的投影。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use axon_agent_runtime::{
    AgentModelLocalFileRef, AgentModelLocalImageRef, AgentModelMessage, AgentModelMessageKind,
    AgentModelMessageSource, AgentRunToolOutputPolicy, AgentRunToolResultReceipt,
    AgentRuntimeNoteKind, ProviderToolCall, UpdatePlanToolExecutionReceipt,
    agent_run_tool_calls_message, agent_run_tool_result_messages,
};
use axon_session::{
    ThreadCompaction, ThreadCompactionBoundary, ThreadDetail, ThreadHistoryFileRef,
    ThreadHistoryImageRef, ThreadHistoryItem, ThreadHistoryStatus, Turn,
};

fn thread_history_json(detail: &ThreadDetail) -> Result<String, String> {
    let mut messages = serde_json::from_str::<Vec<serde_json::Value>>(&model_messages_from_turns(
        &detail.turns,
        &detail.folded_tool_call_ids,
    )?)
    .map_err(|error| format!("模型历史 JSON 无效：{error}"))?;
    ensure_active_plan_in_history(detail, &mut messages);
    serde_json::to_string(&messages).map_err(|error| format!("历史序列化失败：{error}"))
}

pub(crate) fn thread_model_history_json(detail: &ThreadDetail) -> Result<String, String> {
    let Some(compaction) = detail.compacted_history.as_ref() else {
        return thread_history_json(detail);
    };
    let raw_messages = serde_json::from_str::<Vec<serde_json::Value>>(&compaction.history_json)
        .map_err(|error| format!("压缩历史 JSON 无效：{error}"))?;
    let mut messages = raw_messages
        .into_iter()
        .skip_while(|value| {
            serde_json::from_value::<AgentModelMessage>(value.clone())
                .map(|message| axon_agent_runtime::is_stable_prefix_context_message(&message))
                .unwrap_or(false)
        })
        .collect::<Vec<_>>();
    let recent = visible_turn_messages(detail, compaction);
    // 换窗可能发生在多步 turn 中途：那一轮的 user 消息已经落过 thread，交接摘要的尾部
    // 也带了同一条输入。拼接前剔除重复的一条，否则重启恢复后模型会把同一句话看两次。
    let recent = drop_repeated_leading_user(&messages, recent);
    messages.extend(
        recent
            .into_iter()
            .filter_map(|message| model_message_history_value(&message).ok()),
    );
    ensure_active_plan_in_history(detail, &mut messages);
    serde_json::to_string(&messages).map_err(|error| format!("历史序列化失败：{error}"))
}

/// 存量已换窗会话的恢复兜底：可见窗口里没有最新 `update_plan` 快照时，
/// 从 `detail.turns` 的落盘回执补一条 ContinuationRestore runtime note。
///
/// 只在会话恢复装配历史时调用，不进入每轮请求路径；插在可见 `<active-plan>` 块之后
/// （无块则 checkpoint 之后，再无则最前），使逆序取最新快照时新补的快照优先；
/// 快照一致时跳过，保证同 detail 重复调用逐字节一致、不扰动前缀缓存。
fn ensure_active_plan_in_history(detail: &ThreadDetail, messages: &mut Vec<serde_json::Value>) {
    let Some(plan) = latest_plan_receipt_from_detail(detail) else {
        return;
    };
    let visible = messages
        .iter()
        .rev()
        .filter(|value| message_may_carry_active_plan(value))
        .find_map(|value| {
            serde_json::from_value::<AgentModelMessage>(value.clone())
                .ok()
                .and_then(|message| axon_agent_runtime::latest_active_plan(&[message]))
        });
    if visible.as_ref().is_some_and(|current| *current == plan) {
        return;
    }
    let Ok(note) = model_message_history_value(&AgentModelMessage::runtime_note(
        AgentRuntimeNoteKind::ContinuationRestore,
        axon_agent_runtime::active_plan_note_text(&plan),
    )) else {
        return;
    };
    let insert_at: usize = messages
        .iter()
        .rposition(|value| {
            value
                .get("content")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|content| content.contains(axon_agent_runtime::ACTIVE_PLAN_OPEN))
        })
        .or_else(|| {
            messages.iter().position(|value| {
                serde_json::from_value::<AgentModelMessage>(value.clone())
                    .map(|message| message.kind == AgentModelMessageKind::ConversationCheckpoint)
                    .unwrap_or(false)
            })
        })
        .map_or(0, |index| index + 1);
    messages.insert(insert_at, note);
}

/// 逆序找最新可见计划前的字面量快筛，避免对每条大消息做整条反序列化。
pub(super) fn message_may_carry_active_plan(value: &serde_json::Value) -> bool {
    value
        .get("content")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|content| content.contains(axon_agent_runtime::ACTIVE_PLAN_OPEN))
        || value
            .get("provider_metadata")
            .and_then(|metadata| metadata.get("tool_result"))
            .and_then(|result| result.get("output"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|output| output.contains("update_plan"))
}

/// 逆序扫 `detail.turns` 的落盘 ToolResult 回执元数据，取最近一次有效 `update_plan` 快照。
fn latest_plan_receipt_from_detail(
    detail: &ThreadDetail,
) -> Option<UpdatePlanToolExecutionReceipt> {
    for turn in detail.turns.iter().rev() {
        for item in turn.history_items.iter().rev() {
            if let ThreadHistoryItem::ToolResult {
                tool_name,
                receipt: Some(receipt),
                ..
            } = item
                && (tool_name == "update_plan" || tool_name == "builtin.update_plan")
                && let Some(metadata) = receipt.metadata.as_ref()
                && let Some(plan) = axon_agent_runtime::active_plan_from_metadata(metadata)
            {
                return Some(plan);
            }
        }
    }
    None
}

/// 换窗后活动窗口投影缺失：不读归档分片、不加载任何旧轮次，直接按空历史开启当前窗口。
///
/// 返回的空窗口投影会把已有轮次全部排除在可见历史之外：有轮次时用最后一轮的完整
/// 轮内断点封住整轮（更早轮次本就不在断点分支里重放），之后新追加的轮次照常可见。
pub(crate) fn missing_projection_empty_compaction(detail: &ThreadDetail) -> ThreadCompaction {
    let (through_sequence, boundary) = match detail.turns.last() {
        Some(last) => (
            last.sequence,
            Some(ThreadCompactionBoundary {
                turn_id: last.turn_id.clone(),
                item_count: u64::try_from(last.history_items.len()).unwrap_or(u64::MAX),
                provider_turn_id: last
                    .history_items
                    .iter()
                    .filter_map(|item| item.provider_turn_id())
                    .max(),
            }),
        ),
        None => (0, None),
    };
    ThreadCompaction {
        history_json: "[]".to_owned(),
        through_sequence,
        checkpoint_text: "窗口投影缺失：按空历史开启当前窗口，未加载归档与旧轮次".to_owned(),
        recorded_at_ms: axon_time::unix_now_ms(),
        boundary,
    }
}

/// 快照之后仍属于当前窗口的轮次消息。
///
/// 换窗可能发生在轮次中途（长任务工具循环的常态），只按 `through_sequence` 的轮级边界
/// 过滤会把整轮重放：换窗前该轮积累的多个窗口历史全部回到上下文（真机：1.31M tokens
/// 超过 1M 窗口）。有轮内断点时按断点续接：`turn_id` 定位轮次，`provider_turn_id` /
/// `item_count` 定位断点；旧快照没有断点才退回整轮口径。
fn visible_turn_messages(
    detail: &ThreadDetail,
    compaction: &ThreadCompaction,
) -> Vec<AgentModelMessage> {
    let through_sequence = effective_through_sequence(detail, compaction);
    if let Some(boundary) = compaction.boundary.as_ref()
        && let Some(index) = detail
            .turns
            .iter()
            .position(|turn| turn.turn_id == boundary.turn_id)
    {
        let turn = &detail.turns[index];
        if boundary_matches_snapshot(turn, boundary, through_sequence) {
            let mut messages = model_messages_from_turn_after(turn, boundary);
            if !detail.folded_tool_call_ids.is_empty() {
                axon_agent_runtime::fold_tool_results_by_call_ids(
                    &mut messages,
                    &detail.folded_tool_call_ids,
                );
            }
            let later = collect_turn_model_messages(
                detail.turns[index.saturating_add(1)..].iter(),
                &detail.folded_tool_call_ids,
            );
            messages.extend(later);
            return messages;
        }
        // 断点与快照不一致（损坏、错配或越界）时退回整轮口径，不让空窗/重放悄悄发生。
        axon_logger::warning(&format!(
            "窗口轮转轮内断点与轮次快照不一致，已回退整轮口径：thread={} turn={} through_sequence={} boundary_item_count={} turn_items={} boundary_provider_turn_id={:?} turn_max_provider_turn_id={:?}",
            detail.thread.thread_id,
            boundary.turn_id,
            through_sequence,
            boundary.item_count,
            turn.history_items.len(),
            boundary.provider_turn_id,
            turn.history_items
                .iter()
                .filter_map(|item| item.provider_turn_id())
                .max(),
        ));
    }
    // `through_sequence` 是**首个仍然可见的轮次**：换窗那轮自己留在窗口里（它的回复在换窗
    // 之后才产生，压缩摘要里不可能有），此前的轮次已经并入摘要。因此边界取包含。
    let recent_turns = detail
        .turns
        .iter()
        .filter(|turn| turn.sequence >= through_sequence);
    collect_turn_model_messages(recent_turns, &detail.folded_tool_call_ids)
}

/// 断点必须落在合法范围内：轮次没有早于窗口边界、项数不越界、轮号不超过实际最大值。
fn boundary_matches_snapshot(
    turn: &Turn,
    boundary: &ThreadCompactionBoundary,
    through_sequence: u64,
) -> bool {
    let item_count = u64::try_from(turn.history_items.len()).unwrap_or(u64::MAX);
    let max_provider_turn_id = turn
        .history_items
        .iter()
        .filter_map(|item| item.provider_turn_id())
        .max();
    if turn.sequence < through_sequence || boundary.item_count > item_count {
        return false;
    }
    match (boundary.provider_turn_id, max_provider_turn_id) {
        (Some(covered), Some(max)) => covered <= max,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

/// 解析真正生效的窗口边界，修正两类会让历史装配失真的快照。
///
/// 一是 0：可能是这次换窗就发生在第一轮（那时它是唯一可见轮次，0 正确），也可能是旧写入
/// 把起跑占位轮次的 0 当成了边界。仅凭快照字段分不出来，但换窗时刻本身是证据：换窗那轮
/// 在换窗之前就已起跑（`started_at_ms <= recorded_at_ms`），它必须留在窗口里，更早的轮次
/// 已经并入摘要。按这个口径反推既不误伤合法的 0，也不会把已归档轮次整段装回模型视图
/// （真机现场：710 条约 1.05M tokens，而 Provider 实测只有 143K）。
///
/// 二是边界越过全部轮次：边界按「本轮收口后会拿到的轮序」写入，若那轮最终没有收口
/// （被中断、进程被杀、或换窗后直接结束），这个号码从未落到任何轮次上。照它过滤会把整条
/// 历史清空，只剩上一个窗口的 checkpoint，模型于是丢掉最近所有动作、把已经做过的事重做
/// 一遍（真机现场：边界 40 而最大轮序 39，可见轮次 0 条）。这种情况下回退到最新已收口轮，
/// 宁可多带一轮，也不让窗口交接到空的历史上。
fn effective_through_sequence(detail: &ThreadDetail, compaction: &ThreadCompaction) -> u64 {
    let declared = compaction.through_sequence;
    let boundary = if declared > 0 {
        declared
    } else {
        let rebuilt = detail
            .turns
            .iter()
            .filter(|turn| turn.started_at_ms <= compaction.recorded_at_ms)
            .map(|turn| turn.sequence)
            .max()
            .unwrap_or(0);
        if rebuilt > 0 {
            axon_logger::warning(&format!(
                "窗口轮转边界为 0 但换窗时已有更早轮次，已按换窗那轮的轮序 {rebuilt} 修正：thread={} turns={}",
                detail.thread.thread_id,
                detail.turns.len()
            ));
        }
        rebuilt
    };
    if boundary == 0 || detail.turns.is_empty() {
        return boundary;
    }
    if detail.turns.iter().any(|turn| turn.sequence >= boundary) {
        return boundary;
    }
    let fallback = detail
        .turns
        .iter()
        .map(|turn| turn.sequence)
        .max()
        .unwrap_or(0);
    axon_logger::warning(&format!(
        "窗口轮转边界 {boundary} 越过全部轮次，已回退到最新轮 {fallback}：换窗那轮没有收口，thread={} turns={}",
        detail.thread.thread_id,
        detail.turns.len()
    ));
    fallback
}

/// 收集若干轮次投影出的模型消息，并重放已持久化的折叠。
///
/// 会话内历史**只追加**：不再按 4 轮分桶折叠老轮次。跨轮折叠每跨一个 epoch 就把历史中段
/// 改写一次，那一轮整段前缀缓存随之作废；而它省下的是工具回执正文（读价 0.1 倍），代价是
/// 全量重写（写价 1.25 倍）。换窗时历史本来就要重写，压实放在那里做才不额外损失命中。
///
/// `folded_tool_call_ids` 是换窗压实与旧会话留下的折叠事实：按 `call_id` 原样重放，
/// 保证同一份历史跨轮逐字节一致。
fn collect_turn_model_messages<'a>(
    turns: impl IntoIterator<Item = &'a Turn>,
    folded_tool_call_ids: &BTreeSet<String>,
) -> Vec<AgentModelMessage> {
    let mut messages = Vec::new();
    for turn in turns {
        let mut turn_messages = model_messages_from_turn(turn);
        if !folded_tool_call_ids.is_empty() {
            axon_agent_runtime::fold_tool_results_by_call_ids(
                &mut turn_messages,
                folded_tool_call_ids,
            );
        }
        messages.extend(turn_messages);
    }
    messages
}

/// 丢弃续接部分里与已装配历史尾部重复的那一段。
///
/// 换窗可能发生在多步 turn 中途：那一轮的注入块与 user 消息已经进了交接摘要的尾部，
/// 而换窗那轮自己仍留在窗口里，重新投影就会把同一段再发一遍。判重分两档：
///
/// 1. 首条 user 之前带运行时注入块时，要求「注入块 + user」整段与已装配历史尾部逐字节
///    一致才整段剔除。注入块按轮重放、时间戳每次都会变，先按整段比对可避免误删新注入。
/// 2. 没有前导注入块时沿用原有保守口径：只比较纯文本 user 内容。
///
/// 两种情形都不碰多模态、空内容或内容不同的提问：宁可留一次重复，也不误删用户输入。
fn drop_repeated_leading_user(
    previous: &[serde_json::Value],
    recent: Vec<AgentModelMessage>,
) -> Vec<AgentModelMessage> {
    let Some(first_user) = recent.iter().position(|message| message.role == "user") else {
        return recent;
    };
    if first_user == 0 {
        return drop_repeated_user_text(previous, recent);
    }
    // 首条 user 之前只允许是运行时重放的注入块；出现真正的对话消息就保持原样。
    if !recent[..first_user].iter().all(is_leading_injected_context) {
        return recent;
    }
    let segment_len = first_user + 1;
    if previous.len() < segment_len {
        return recent;
    }
    let duplicated = recent[..segment_len]
        .iter()
        .zip(previous[previous.len() - segment_len..].iter())
        .all(|(message, stored)| {
            model_message_history_value(message).is_ok_and(|value| &value == stored)
        });
    if !duplicated {
        return recent;
    }
    recent.into_iter().skip(segment_len).collect()
}

/// 首条消息就是 user 时的保守判定：只比较纯文本 user 内容。
fn drop_repeated_user_text(
    previous: &[serde_json::Value],
    recent: Vec<AgentModelMessage>,
) -> Vec<AgentModelMessage> {
    let Some(first) = recent.first() else {
        return recent;
    };
    let Ok(current) = model_message_history_value(first) else {
        return recent;
    };
    let Some(text) = current
        .get("content")
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.trim().is_empty())
    else {
        return recent;
    };
    let last_user_text = previous
        .iter()
        .rev()
        .find(|value| value.get("role").and_then(serde_json::Value::as_str) == Some("user"))
        .and_then(|value| value.get("content"))
        .and_then(serde_json::Value::as_str);
    if last_user_text != Some(text) {
        return recent;
    }
    recent.into_iter().skip(1).collect()
}

/// 运行时每轮重放的注入块：随轮变化，且不属于用户输入。
fn is_leading_injected_context(message: &AgentModelMessage) -> bool {
    message.kind == AgentModelMessageKind::InjectedContext
        || message.source == AgentModelMessageSource::Context
}

fn model_messages_from_turns(
    turns: &[Turn],
    folded_tool_call_ids: &BTreeSet<String>,
) -> Result<String, String> {
    let mut messages = Vec::new();
    append_turn_model_messages(&mut messages, turns.iter(), folded_tool_call_ids);
    serde_json::to_string(&messages).map_err(|error| format!("历史序列化失败：{error}"))
}

fn append_turn_model_messages<'a>(
    messages: &mut Vec<serde_json::Value>,
    turns: impl IntoIterator<Item = &'a Turn>,
    folded_tool_call_ids: &BTreeSet<String>,
) {
    for message in collect_turn_model_messages(turns, folded_tool_call_ids) {
        if let Ok(value) = model_message_history_value(&message) {
            messages.push(value);
        }
    }
}

pub(super) fn model_message_history_value(
    message: &AgentModelMessage,
) -> Result<serde_json::Value, serde_json::Error> {
    serde_json::to_value(message)
}

fn model_messages_from_turn(turn: &Turn) -> Vec<AgentModelMessage> {
    model_messages_from_turn_filtered(turn, |_, _| true)
}

/// 只重放边界轮中快照尚未覆盖的项：带 `provider_turn_id` 的按轮号切（同一轮号的所有项
/// 一起进出，避免把 tool-call 批次切散），其余（注入上下文、用户/助手文本）按位置切。
fn model_messages_from_turn_after(
    turn: &Turn,
    boundary: &ThreadCompactionBoundary,
) -> Vec<AgentModelMessage> {
    model_messages_from_turn_filtered(turn, |index, item| {
        item_is_after_boundary(index, item, boundary)
    })
}

fn item_is_after_boundary(
    index: usize,
    item: &ThreadHistoryItem,
    boundary: &ThreadCompactionBoundary,
) -> bool {
    match item.provider_turn_id() {
        Some(provider_turn_id) => boundary
            .provider_turn_id
            .is_none_or(|covered| provider_turn_id > covered),
        None => u64::try_from(index).unwrap_or(u64::MAX) >= boundary.item_count,
    }
}

fn model_messages_from_turn_filtered(
    turn: &Turn,
    include: impl Fn(usize, &ThreadHistoryItem) -> bool,
) -> Vec<AgentModelMessage> {
    let batches = collect_tool_batches_filtered(turn, &include);
    let mut emitted_batches = HashSet::new();
    let mut messages = Vec::new();
    for (index, item) in turn.history_items.iter().enumerate() {
        if !include(index, item) {
            continue;
        }
        // 注入上下文按原序原字节回放：它决定跨轮消息前缀能否命中 Provider 缓存。
        if let ThreadHistoryItem::InjectedContext { message_json, .. } = item {
            if let Ok(message) = serde_json::from_str::<AgentModelMessage>(message_json) {
                messages.push(message);
            }
            continue;
        }
        if let Some(provider_turn_id) = item.provider_turn_id() {
            let Some(batch) = batches.get(&provider_turn_id) else {
                continue;
            };
            if batch.call_indices.is_empty() {
                // 无工具轮次的推理块不回放成 assistant 正文：轮内它从未作为正文发给
                // Provider，重建出来就是每轮凭空多一条消息，直接击穿前缀缓存。
                continue;
            }
            if !emitted_batches.insert(provider_turn_id) {
                continue;
            }
            messages.extend(project_tool_batch(turn, batch));
            continue;
        }
        match item {
            ThreadHistoryItem::UserMessage {
                content,
                local_images,
                local_files,
                ..
            } if !content.trim().is_empty()
                || !local_images.is_empty()
                || !local_files.is_empty() =>
            {
                messages.push(user_message_from_history(
                    content,
                    local_images,
                    local_files,
                ));
            }
            ThreadHistoryItem::AssistantMessage { content, .. } if !content.trim().is_empty() => {
                messages.push(AgentModelMessage::text("assistant", content));
            }
            ThreadHistoryItem::UserMessage { .. } | ThreadHistoryItem::AssistantMessage { .. } => {}
            ThreadHistoryItem::InjectedContext { .. } => {
                unreachable!("注入上下文已在进入批次匹配前按原序回放")
            }
            ThreadHistoryItem::Reasoning { .. }
            | ThreadHistoryItem::ToolCall { .. }
            | ThreadHistoryItem::ToolResult { .. } => {
                unreachable!("带 provider_turn_id 的结构化 item 必须进入工具批次路径")
            }
        }
    }
    messages
}

fn user_message_from_history(
    content: &str,
    images: &[ThreadHistoryImageRef],
    files: &[ThreadHistoryFileRef],
) -> AgentModelMessage {
    AgentModelMessage::text("user", content)
        .with_local_images(images.iter().map(model_image_ref).collect())
        .with_local_files(files.iter().map(model_file_ref).collect())
}

fn model_image_ref(image: &ThreadHistoryImageRef) -> AgentModelLocalImageRef {
    AgentModelLocalImageRef {
        path: image.path.clone(),
        mime_type: image.mime_type.clone(),
        byte_len: image.byte_len,
        sha256: image.sha256.clone(),
        archive_ref: image.archive_ref.clone(),
        source_ref: image.source_ref.clone(),
    }
}

fn model_file_ref(file: &ThreadHistoryFileRef) -> AgentModelLocalFileRef {
    AgentModelLocalFileRef {
        name: file.name.clone(),
        path: file.path.clone(),
        mime_type: file.mime_type.clone(),
        preview: file.preview.clone(),
        byte_len: file.byte_len,
        sha256: file.sha256.clone(),
        archive_ref: file.archive_ref.clone(),
        source_ref: file.source_ref.clone(),
    }
}

#[derive(Default)]
struct ToolBatch {
    call_indices: Vec<usize>,
    result_by_part_id: HashMap<String, usize>,
    reasoning_indices: Vec<usize>,
}

fn collect_tool_batches_filtered(
    turn: &Turn,
    include: &impl Fn(usize, &ThreadHistoryItem) -> bool,
) -> BTreeMap<u64, ToolBatch> {
    let mut batches = BTreeMap::new();
    for (index, item) in turn.history_items.iter().enumerate() {
        if !include(index, item) {
            continue;
        }
        match item {
            ThreadHistoryItem::ToolCall {
                provider_turn_id, ..
            } => batches
                .entry(*provider_turn_id)
                .or_insert_with(ToolBatch::default)
                .call_indices
                .push(index),
            ThreadHistoryItem::ToolResult {
                provider_turn_id,
                part_id,
                ..
            } => {
                batches
                    .entry(*provider_turn_id)
                    .or_insert_with(ToolBatch::default)
                    .result_by_part_id
                    .insert(part_id.clone(), index);
            }
            ThreadHistoryItem::Reasoning {
                provider_turn_id, ..
            } => batches
                .entry(*provider_turn_id)
                .or_insert_with(ToolBatch::default)
                .reasoning_indices
                .push(index),
            ThreadHistoryItem::UserMessage { .. }
            | ThreadHistoryItem::AssistantMessage { .. }
            | ThreadHistoryItem::InjectedContext { .. } => {}
        }
    }
    batches
}

fn project_tool_batch(turn: &Turn, batch: &ToolBatch) -> Vec<AgentModelMessage> {
    let calls = batch
        .call_indices
        .iter()
        .filter_map(|index| match &turn.history_items[*index] {
            ThreadHistoryItem::ToolCall {
                provider_call_id,
                tool_name,
                input,
                ..
            } => Some(ProviderToolCall::new(
                provider_call_id.clone(),
                tool_name.clone(),
                input.clone(),
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    if calls.is_empty() {
        return Vec::new();
    }
    let reasoning = batch
        .reasoning_indices
        .iter()
        .filter_map(|index| match &turn.history_items[*index] {
            ThreadHistoryItem::Reasoning { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .filter(|content| !content.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let reasoning = (!reasoning.is_empty()).then_some(reasoning.as_str());
    let mut settled_calls = Vec::new();
    let mut settled_receipts = Vec::new();
    for (call_index, call) in batch.call_indices.iter().zip(calls.iter()) {
        let ThreadHistoryItem::ToolCall { part_id, .. } = &turn.history_items[*call_index] else {
            continue;
        };
        let Some(result_index) = batch.result_by_part_id.get(part_id) else {
            continue;
        };
        let Some(ThreadHistoryItem::ToolResult {
            receipt: Some(receipt),
            ..
        }) = turn.history_items.get(*result_index)
        else {
            continue;
        };
        settled_calls.push(call.clone());
        settled_receipts.push(AgentRunToolResultReceipt {
            provider_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            status: history_status_name(receipt.status),
            summary: receipt.summary.clone(),
            metadata: receipt.metadata.clone(),
            output_ref: receipt.output_ref.clone(),
            error_type: receipt.error_type.clone(),
            remote_trigger_allowed: receipt.remote_trigger_allowed,
            filesystem_write_performed: receipt.filesystem_write_performed,
        });
    }
    let mut projected = vec![agent_run_tool_calls_message(&calls, reasoning)];
    if settled_calls.is_empty() {
        return projected;
    }
    if let Ok(mut result_messages) = agent_run_tool_result_messages(
        &settled_calls,
        &settled_receipts,
        None,
        AgentRunToolOutputPolicy::default(),
    ) {
        result_messages.remove(0);
        projected.extend(result_messages);
    }
    projected
}

fn history_status_name(status: ThreadHistoryStatus) -> String {
    match status {
        ThreadHistoryStatus::InProgress => "in_progress",
        ThreadHistoryStatus::Completed => "completed",
        ThreadHistoryStatus::Failed => "failed",
        ThreadHistoryStatus::Interrupted => "interrupted",
        ThreadHistoryStatus::Rejected => "rejected",
    }
    .to_owned()
}

#[cfg(test)]
#[path = "run_thread_model_history_plan_tests.rs"]
mod active_plan_tests;
#[cfg(test)]
#[path = "run_thread_model_history_tests.rs"]
mod tests;
