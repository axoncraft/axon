//! 车道历史索引页的载荷组装。
//!
//! 一页历史要给三样东西：这一页有哪几轮、每轮最后答了什么、每轮花了多少。三者都不得
//! 回放正文：轮次清单来自控制面索引，最终正文取自该轮的收口事件，逐轮读数取自该轮自己的
//! `turn_metrics` 事件。因此一次翻页是「若干行索引读取」，与轮次正文体量无关。

use std::path::Path;

use axon_domain::{InteractionRecord, InteractionStatus};
use axon_session::{InteractionCursor, InteractionQueryStore as _};

use super::runtime_store;
use super::session_readings;
use super::{
    HistoryCursorView, InteractionView, MAX_SESSION_INTERACTION_LIMIT, TurnMetricsView,
    interactions_cache,
};

/// 只在别人回合里出现过的入站行：已收口，却没有自己的逐字稿。
///
/// 运行中追加的消息必须先落一条 durable Interaction（进程崩了也不丢），再去注入活跃回合的
/// 安全边界；注入成功后那句话的正文与过程全部写在**父回合**里，这一行再不会有自己的回答、
/// 工具行与 `turn_metrics` 投影。它不是一轮：列进索引页，正文末尾就会把同一句话再画一遍，
/// 而所有按索引读回合的入口（桌面、TUI、CLI、网关）都会跟着错。
///
/// 判据只用「这一轮没跑过」的正面证据：仍在排队（`received` / `processing`）的照常显示，
/// 它随时会成为真正的一轮；跑过但失败的轮次状态不是 `understood`，也不受影响。
fn is_injected_elsewhere(
    record: &InteractionRecord,
    answer_text: &str,
    tool_names: &[String],
    reading: Option<&session_readings::TurnReadings>,
) -> bool {
    record.status == InteractionStatus::Understood
        && answer_text.trim().is_empty()
        && tool_names.is_empty()
        && reading.is_none_or(|reading| !reading.has_facts())
}

/// 会话行事实：能力块与车道模型读数共用同一次读取。
///
/// 会话行不存在时给 `None`（索引页本身仍可读，界面据此知道这是未登记会话）。
fn session_row_facts(
    axon_root: &Path,
    session_id: &str,
) -> Result<Option<session_readings::SessionRowFacts>, String> {
    use axon_session::SessionKind;
    use rusqlite::OptionalExtension as _;
    let row = runtime_store(axon_root)
        .with_snapshot_connection(|connection| {
            connection
                .query_row(
                    "SELECT s.kind, s.provider, s.model, s.model_name,
                            (SELECT COUNT(*) FROM inbox AS i
                              WHERE i.session_id = s.session_id AND i.kind = 'user_input'),
                            (SELECT i.interaction_id FROM inbox AS i
                              WHERE i.session_id = s.session_id AND i.kind = 'user_input'
                             ORDER BY i.received_at_ms DESC, i.interaction_id DESC LIMIT 1)
                     FROM sessions AS s WHERE s.session_id = ?1",
                    [session_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, Option<String>>(5)?,
                        ))
                    },
                )
                .optional()
        })
        .map_err(|error| format!("读取会话能力事实失败：{error:?}"))?;
    let Some((kind, provider, model, model_name, count, latest)) = row else {
        return Ok(None);
    };
    let Some(kind) = SessionKind::parse(&kind) else {
        return Err(format!("会话 kind 取值非法：{kind}"));
    };
    let primary = kind == SessionKind::Primary;
    // 可写性：用户可以直接续聊的会话类型。目标执行保持只读，它由目标契约驱动，
    // 取消也只能由来源会话调用目标工具发起；cron 与子代理会话允许用户追加消息。
    let writable = matches!(
        kind,
        SessionKind::Primary | SessionKind::Cron | SessionKind::Subagent
    );
    /*
     * 可中断性：由主 turn 调度器驱动的会话都在同一份进程内取消令牌注册表里，
     * 会话级中断因此对主会话与 cron 都可达（cron 轮本来就是主 turn 管道上的一轮）。
     *
     * 子代理不在这里：它不是独立主 turn，取消令牌按代理路径挂在父轮执行器内部，
     * 按会话标识查不到它，给 true 只会得到一个打不到任何东西的停止键。
     * 目标执行的取消也只能由来源会话调用 Goal 工具发起，同样保持 false。
     */
    let interruptible = matches!(kind, SessionKind::Primary | SessionKind::Cron);
    let provider = provider.unwrap_or_default();
    let model = model.unwrap_or_default();
    let model_name = model_name.unwrap_or_default();
    let capability = serde_json::json!({
        "kind": kind.as_str(),
        // 来源只由会话类型映射，禁止用 `source_channel` 猜：同一会话可能被别端续聊。
        "origin": origin_of_kind(kind),
        "writable": writable,
        // 后台链不注入用户提问端口，因此只有主会话能答问。
        "canAnswerQuestions": primary,
        // 主会话与 cron 的轮次都有进程内取消令牌（同一张注册表），因此会话级中断可达。
        "canInterrupt": interruptible,
        "provider": provider,
        "model": model,
        "modelName": model_name,
        "interactionCount": u64::try_from(count).unwrap_or(0),
        "latestInteractionId": latest.unwrap_or_default(),
    });
    Ok(Some(session_readings::SessionRowFacts {
        capability,
        provider,
        model,
        model_name,
    }))
}

/// 会话类型到来源的映射：一条会话只有一种来源，不随轮次变化。
fn origin_of_kind(kind: axon_session::SessionKind) -> &'static str {
    match kind {
        axon_session::SessionKind::Primary => "human",
        axon_session::SessionKind::Goal => "goal",
        axon_session::SessionKind::Cron => "cron",
        axon_session::SessionKind::Subagent => "subagent",
    }
}

/// 车道内 Interaction 列表载荷。
///
/// `before` 是反向分页游标：为空取最近一页，给出则取它之前的一页。
/// 客户端按「一次一条」向前翻，因此这里不需要额外的页号或总量。
///
/// 单测辅助出口：复用生产字节路径并反序列化为 `Value` 便于断言。
#[cfg(test)]
pub(super) fn session_interactions_payload(
    axon_root: &Path,
    session_id: &str,
    limit: u32,
    before: Option<&InteractionCursor>,
    brief: bool,
) -> Result<serde_json::Value, String> {
    let bytes =
        session_interactions_json_bytes(axon_root, session_id, limit, before, brief, false)?;
    serde_json::from_slice(&bytes).map_err(|error| format!("索引页反序列化失败：{error}"))
}

/// 预序列化 JSON 字节出口（供 HTTP 路由直接使用，缓存命中零克隆、零二次序列化）。
pub(super) fn session_interactions_json_bytes(
    axon_root: &Path,
    session_id: &str,
    limit: u32,
    before: Option<&InteractionCursor>,
    brief: bool,
    include_latest_tail: bool,
) -> Result<Vec<u8>, String> {
    let limit = limit.clamp(1, MAX_SESSION_INTERACTION_LIMIT);
    let Some(cursor) = before else {
        let bytes = interactions_cache::cached_page_bytes(
            axon_root,
            session_id,
            limit,
            brief,
            include_latest_tail,
            || {
                build_page(
                    axon_root,
                    session_id,
                    limit,
                    None,
                    brief,
                    include_latest_tail,
                )
            },
        )?;
        return Ok((*bytes).clone());
    };
    let payload = build_page(axon_root, session_id, limit, Some(cursor), brief, false)?;
    serde_json::to_vec(&payload).map_err(|error| format!("索引页序列化失败：{error}"))
}

/// 首页随响应内联最新一轮尾页的字节预算上限（256 KiB）；超出时省略由客户端按需拉取。
const INLINE_LATEST_TAIL_MAX_BYTES: usize = 256 * 1024;
/// 过度扫描过滤注入记录时的最大批次轮数，防止病态连续注入长流无限循环。
const MAX_OVERFETCH_ROUNDS: usize = 16;
/// 仅在首页或当前页命中注入过滤、需继续向上补齐时才使用的最小补扫批大小，常规无注入时首轮精确只多查 1 条判别 `hasMore`。
const MIN_OVERFETCH_RETRY_BATCH: usize = 8;

/// 过滤掉注入到父回合的记录后，组装本批可见历史轮次与原始读出事实。
fn collect_batch_views(
    axon_root: &Path,
    session_id: &str,
    records: &[InteractionRecord],
) -> (Vec<InteractionView>, session_readings::PageFacts) {
    let interaction_ids: Vec<&str> = records
        .iter()
        .map(|record| record.interaction_id.as_str())
        .collect();
    /*
     * 已收口的轮次：只有它们必须有正文与读数。在途轮次天然还没有收口事实，拿它们当缺口
     * 会让运行中的会话每次都退回整段尾扫，这一份判定因此由控制面记录给出，不靠猜。
     */
    let settled: std::collections::HashSet<&str> = records
        .iter()
        .filter(|record| record.status == InteractionStatus::Understood)
        .map(|record| record.interaction_id.as_str())
        .collect();
    // 逐轮事实（读数、最终正文、动作摘要）来自同一次有界的尾部读取：代价与会话总长度无关。
    let facts = session_readings::page_facts(axon_root, session_id, &interaction_ids, &settled);
    let views = records
        .iter()
        .filter_map(|record| {
            let interaction_id = record.interaction_id.as_str().to_owned();
            let reading = facts.readings.get(&interaction_id);
            let answer_text = facts
                .answers
                .get(&interaction_id)
                .cloned()
                .unwrap_or_default();
            let tool_names = facts
                .tool_names
                .get(&interaction_id)
                .cloned()
                .unwrap_or_default();
            // 注入到别处的追加消息没有自己的逐字稿，不占一格历史。
            if is_injected_elsewhere(record, &answer_text, &tool_names, reading) {
                return None;
            }
            Some(InteractionView {
                answer_text,
                tool_names,
                metrics: reading
                    .filter(|reading| reading.has_facts())
                    .map(|reading| TurnMetricsView {
                        active_ms: reading.active_ms.unwrap_or(0),
                        ttft_ms: reading.ttft_ms,
                        generation_speed_tps_x10: reading
                            .generation_speed_tps
                            .map(tokens_per_second_x10),
                        tool_calls: reading.tool_calls,
                        input_tokens: reading.input_tokens,
                        cache_read_tokens: reading.cache_read_tokens,
                        cache_write_tokens: reading.cache_write_tokens,
                        output_tokens: reading.output_tokens,
                        reasoning_tokens: reading.reasoning_tokens,
                    }),
                elapsed_ms: reading
                    .filter(|reading| !reading.has_facts())
                    .and_then(|reading| reading.active_ms),
                interaction_id,
                status: serde_json::to_value(record.status)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unknown".to_owned()),
                channel: record.source.channel().to_owned(),
                client: record.source.client().unwrap_or_default().to_owned(),
                received_at_ms: record.received_at_ms,
                content: record.content.clone(),
                attachments: record.attachments.clone(),
                // 索引只读记录本身：模型与强度是记录上的现成字段，取它们不必扫事件流。
                model: record.model.clone(),
                reasoning_effort: record.reasoning_effort.clone(),
            })
        })
        .collect();
    (views, facts)
}

/// 过度扫描收集一页可见历史，同时给出权威的是否还有更早记录标记与下一次游标。
fn collect_visible_page(
    axon_root: &Path,
    session_id: &str,
    limit: u32,
    before: Option<&InteractionCursor>,
) -> Result<
    (
        Vec<InteractionView>,
        bool,
        Option<HistoryCursorView>,
        session_readings::PageFacts,
    ),
    String,
> {
    let limit_usize = limit.clamp(1, MAX_SESSION_INTERACTION_LIMIT) as usize;
    let target_plus_one = limit_usize.saturating_add(1);
    let mut scan_cursor = before.cloned();
    let mut collected: Vec<InteractionView> = Vec::new();
    let mut session_facts: Option<session_readings::PageFacts> = None;
    let mut db_exhausted = false;
    for round in 0..MAX_OVERFETCH_ROUNDS {
        let remaining_needed = target_plus_one.saturating_sub(collected.len());
        let batch_limit_usize = if round == 0 {
            remaining_needed.min(MAX_SESSION_INTERACTION_LIMIT as usize)
        } else {
            remaining_needed
                .max(MIN_OVERFETCH_RETRY_BATCH)
                .min(MAX_SESSION_INTERACTION_LIMIT as usize)
        };
        let batch_limit = u32::try_from(batch_limit_usize).unwrap_or(MAX_SESSION_INTERACTION_LIMIT);
        let records = runtime_store(axon_root)
            .interactions_for_session(session_id, batch_limit, scan_cursor.as_ref())
            .map_err(|error| format!("读取车道 Interaction 失败：{error:?}"))?;
        if records.is_empty() {
            db_exhausted = true;
            break;
        }
        let (batch_views, facts) = collect_batch_views(axon_root, session_id, &records);
        if session_facts.is_none() {
            session_facts = Some(facts);
        }
        if !batch_views.is_empty() {
            // 本批比之前收集的更早，拼在前面以维持整页按时间升序。
            let mut merged = batch_views;
            merged.append(&mut collected);
            collected = merged;
        }
        if records.len() < batch_limit_usize {
            db_exhausted = true;
            break;
        }
        let oldest = &records[0];
        scan_cursor = Some(InteractionCursor {
            received_at_ms: oldest.received_at_ms,
            interaction_id: oldest.interaction_id.as_str().to_owned(),
        });
        if collected.len() >= target_plus_one {
            break;
        }
    }
    let (interactions, has_more, next_cursor) = if collected.len() > limit_usize {
        let kept = collected.split_off(collected.len() - limit_usize);
        let cursor = kept.first().map(|item| HistoryCursorView {
            received_at_ms: item.received_at_ms,
            interaction_id: item.interaction_id.clone(),
        });
        (kept, true, cursor)
    } else if !db_exhausted {
        let cursor = scan_cursor.map(|cursor| HistoryCursorView {
            received_at_ms: cursor.received_at_ms,
            interaction_id: cursor.interaction_id,
        });
        (collected, cursor.is_some(), cursor)
    } else {
        (collected, false, None)
    };
    Ok((
        interactions,
        has_more,
        next_cursor,
        session_facts.unwrap_or_default(),
    ))
}

/// 组装一页索引载荷；缓存层只负责决定要不要调用它。
fn build_page(
    axon_root: &Path,
    session_id: &str,
    limit: u32,
    before: Option<&InteractionCursor>,
    brief: bool,
    include_latest_tail: bool,
) -> Result<serde_json::Value, String> {
    let (interactions, has_more, next_cursor, facts) =
        collect_visible_page(axon_root, session_id, limit, before)?;
    // 翻页档到此为止：历史轮次已经足够，剩下的键都要再读一遍车道级投影。
    if brief {
        let total = interactions.len();
        return Ok(serde_json::json!({
            "sessionId": session_id,
            "interactions": interactions,
            "totalRecords": total,
            "hasMore": has_more,
            "nextCursor": next_cursor,
        }));
    }
    let (session_usage, session_elapsed_ms) =
        session_readings::session_metrics_payloads(axon_root, session_id);
    /*
     * 会话级计划快照：日志尾部最近一次 `update_plan`。
     *
     * 计划坞是会话级事实，不能只靠「回放刚好读到那一帧」才出现；随索引一起下发之后，
     * 打开会话首屏就能立起当前进度。定向取从尾部倒着走，碰到最近一条即停，因此计划
     * 落在两千帧之前也照样下发。
     */
    let session_plan = facts.plan.as_ref().map_or(serde_json::Value::Null, |plan| {
        serde_json::to_value(plan).unwrap_or(serde_json::Value::Null)
    });
    /*
     * 会话行事实(能力块 + 车道模型)读一次；metadata 一侧只读最新一轮。
     *
     * 思考强度与记忆反思只存在于轮次 metadata：只认最新那一轮，尾窗读不到就当没有，
     * 既不回退整条 thread，也不拿更早的轮次顶替。
     */
    let row_facts = session_row_facts(axon_root, session_id)?;
    let latest_turn = session_readings::latest_turn_facts(axon_root, session_id);
    // 首页可选内联最新一轮尾页：与前端 `newestExpandable` 选择同一目标轮次，把打开首屏压成 1-RTT。
    let latest_tail_page = if include_latest_tail {
        let target = interactions
            .iter()
            .rev()
            .find(|item| {
                let has_answer = !item.answer_text.trim().is_empty();
                let is_audit =
                    item.channel == "agent" && item.status == "understood" && !has_answer;
                !is_audit && (has_answer || item.status != "understood")
            })
            .or_else(|| interactions.last());
        target.and_then(|item| {
            super::interaction_events::inline_latest_tail_json(
                axon_root,
                &item.interaction_id,
                super::DEFAULT_INTERACTION_EVENTS_LIMIT,
                INLINE_LATEST_TAIL_MAX_BYTES,
            )
        })
    } else {
        None
    };
    let mut payload = serde_json::json!({
        "sessionId": session_id,
        // 会话能力与身份事实：界面只读这一块，不再按渠道推断只读与可写。
        "session": row_facts.as_ref().map(|facts| facts.capability.clone()),
        "interactions": interactions,
        "totalRecords": interactions.len(),
        "hasMore": has_more,
        "nextCursor": next_cursor,
        // 重开会话时据此还原标题栏的作业读数。
        "jobs": facts.jobs,
        "sessionUsage": session_usage,
        "sessionElapsedMs": session_elapsed_ms,
        "sessionPlan": session_plan,
        // 车道当前模型的权威事实：provider 与模型取会话行，强度取最新一轮 metadata。
        "effectiveModel": session_readings::effective_model_payload(
            row_facts.as_ref(),
            latest_turn.as_ref(),
        ),
        // 最近一次记忆反思的提示文本：桌面端据此显示「上一次记忆动作」。
        "reflectionNotice": session_readings::reflection_notice_payload(latest_turn.as_ref()),
    });
    if let Some(tail) = latest_tail_page {
        // 最新一轮可内联尾页：客户端命中时零额外往返即可首屏展开最新一轮。
        payload["latestTailPage"] = tail;
    }
    Ok(payload)
}

/// 生成速率换成 0.1 tok/s 的整数刻度。
///
/// 协议只用整数：浮点会让载荷失去 `Eq`，而界面的显示口径本来就是一位小数。
fn tokens_per_second_x10(value: f64) -> u64 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    let scaled = (value * 10.0).round();
    if scaled >= u64::MAX as f64 {
        u64::MAX
    } else {
        scaled as u64
    }
}

#[cfg(test)]
#[path = "workbench_http_session_interactions_tests.rs"]
mod tests;
