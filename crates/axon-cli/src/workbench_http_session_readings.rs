//! 车道的会话读数：把「这条会话一共花了多少」和「每一轮花了多少」组装成协议载荷。
//!
//! 两类事实各有一个落点，且都不是车道表本身：
//! - **会话累计**：`session_metrics` 投影，按 `session_id` 一行。它是 `turn_metrics`
//!   与作业事件的投影，可由事件日志整体重建，因此读取只做一次主键查，
//!   不回放正文、不解析单轮记录。投影落后于事件水位时按日志补齐水位之后的那一段
//!   （有界，见 `SqliteRuntimeStore::session_metrics_with_fallback`），否则写返回后
//!   立刻读会读到上一批的旧值。
//! - **逐轮读数**：每条 Interaction 自己的 `turn_metrics` 事件。索引页要为十几轮各给
//!   一行读数（用时、token、首字、速率），逐轮整段回放会把一页正文全部解压一遍，因此
//!   投影覆盖不到的轮次按帧索引的交互指纹定向补，一条交互通常只解压它自己的最后几帧。
//! - **会话级事实**：计划快照与后台作业不属于任何一轮，按事件类型从日志尾部定向取，
//!   命中即停，另带一个帧数上界。
//!
//! 两个读数都不变量子化：会话累计与分页无关，逐轮读数只服务本页。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use axon_domain::DaemonSessionId;
use axon_eventlog::TurnMetrics;
use axon_session::JsonlThreadEventStore;

use super::runtime_store;

/// `latest_turn_facts` 4 MiB 尾窗回源的进程内缓存上限。
const LATEST_TURN_FACTS_CACHE_LIMIT: usize = 128;

type ThreadStamp = Option<(usize, u64, u128)>;
type LatestTurnFactsCacheEntry = (
    ThreadStamp,
    Option<crate::run_commands::run_thread_store::LatestTurnFacts>,
);

static LATEST_TURN_FACTS_CACHE: LazyLock<
    Mutex<HashMap<(PathBuf, String), LatestTurnFactsCacheEntry>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// 一页历史里每条 Interaction 的读数。
///
/// 字段与 `turn_metrics` 事件一一对应：未测得的事实保持为空，绝不用 0 冒充。
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct TurnReadings {
    /// 本轮墙钟用时（毫秒）。
    pub active_ms: Option<u64>,
    /// 本轮工具调用次数。
    pub tool_calls: u32,
    /// 首字延迟；未测得时为空。
    pub ttft_ms: Option<u64>,
    /// 生成速率（token/s）；未测得时为空。
    pub generation_speed_tps: Option<f64>,
    /// 未缓存输入。
    pub input_tokens: u64,
    /// 缓存读取。
    pub cache_read_tokens: u64,
    /// 缓存写入。
    pub cache_write_tokens: u64,
    /// 输出。
    pub output_tokens: u64,
    /// 推理输出。
    pub reasoning_tokens: u64,
}

impl TurnReadings {
    /// 由一条 `turn_metrics` 事件得到读数。
    fn from_metrics(metrics: &TurnMetrics) -> Self {
        Self {
            active_ms: Some(metrics.active_ms),
            tool_calls: metrics.tool_calls,
            ttft_ms: metrics.ttft_ms,
            generation_speed_tps: measured_or_derived_speed(metrics),
            input_tokens: metrics.input_tokens,
            cache_read_tokens: metrics.cache_read_tokens,
            cache_write_tokens: metrics.cache_write_tokens,
            output_tokens: metrics.output_tokens,
            reasoning_tokens: metrics.reasoning_tokens,
        }
    }

    /// 是否还有可展示的读数：一个事实都没有时整段不上屏，不画空指标行。
    pub(super) fn has_facts(&self) -> bool {
        self.active_ms.is_some_and(|value| value > 0)
            || self.ttft_ms.is_some()
            || self.generation_speed_tps.is_some()
            || self.input_tokens > 0
            || self.cache_read_tokens > 0
            || self.cache_write_tokens > 0
            || self.output_tokens > 0
            || self.reasoning_tokens > 0
    }
}

/// 生成速率：优先用 Provider 实测值，缺测时按本轮自己的解码窗口还原。
///
/// 有的轮次采不到 Provider 速率（CLI 直跑、遥测被关掉），但同一条事件里既有输出 token
/// 也有总耗时与首字延迟，解码窗口就是两者之差。不还原的话同一份历史里「有的轮有速率、
/// 有的轮没有」，读者只会把它读成读数丢了；还原值取自本轮实测计数，不掺任何别的轮次。
fn measured_or_derived_speed(metrics: &TurnMetrics) -> Option<f64> {
    if let Some(measured) = metrics.generation_speed_tps
        && measured.is_finite()
        && measured > 0.0
    {
        return Some(measured);
    }
    let emitted = metrics
        .output_tokens
        .saturating_add(metrics.reasoning_tokens);
    if emitted == 0 {
        return None;
    }
    let decode_ms = metrics
        .active_ms
        .saturating_sub(metrics.ttft_ms.unwrap_or(0));
    if decode_ms == 0 {
        return None;
    }
    let speed = (emitted as f64) * 1_000.0 / (decode_ms as f64);
    if speed.is_finite() && speed > 0.0 {
        Some(speed)
    } else {
        None
    }
}

/// 单条历史的正文上限（字符）。
///
/// 索引只为一页历史服务，单条正文再长也不该把整页载荷撑到几 MB：超出即截断并如实
/// 标注，想看全文的人可以点开过程回放那条记录。
const ANSWER_TEXT_LIMIT_CHARS: usize = 16 * 1024;

/// 会话级尾扫的帧数上限。
///
/// 窗口服务窗口内顺带读到的逐轮事实；计划与作业的权威来源是定向取，这里只在定向取
/// 中途失败时兜底。窗口之外缺失的轮次由定向补帧负责，因此页内是否还有未收口的轮次
/// 都不改变这个上限。
const SESSION_TAIL_MAX_FRAMES: usize = 2_000;

/// 一页历史的逐轮事实：读数、最终正文与动作摘要。
#[derive(Debug, Clone, Default)]
pub(super) struct PageFacts {
    /// 逐轮读数。
    pub readings: HashMap<String, TurnReadings>,
    /// 逐轮最终交付正文。
    pub answers: HashMap<String, String>,
    /// 逐轮用过的工具名，按出现顺序、已去重。
    pub tool_names: HashMap<String, Vec<String>>,
    /// 已由投影标记收口的轮次集合（含空回答、失败轮或注入消息），投影追齐时不再回扫日志。
    pub finalized: HashSet<String>,
    /// 投影行自带正文的轮次；读侧补进来的正文不在这里。
    pub(super) projected_answers: HashSet<String>,
    /// 投影行自带工具名的轮次。
    pub(super) projected_tool_names: HashSet<String>,
    /// 投影行自带读数的轮次。
    pub(super) projected_readings: HashSet<String>,
    /// 会话级后台作业清单：启动与终态各一条事件，属于整条会话而不是某一轮。
    pub jobs: Vec<SessionJobFact>,
    /// 会话级计划快照：这条会话当前那一份计划。
    pub plan: Option<SessionPlanFact>,
}

/// 会话级后台作业的一行事实与计划快照都由 `axon-session` 定义。
///
/// 形状由会话历史页与作业名册共用：两条路径读的是同一批事件（`job_started` /
/// `job_completed`）与同一张投影表，界面因此只需要一套字段与一份解析。
pub(super) use axon_session::{SessionJobFact, SessionPlanFact};

/// 读一页历史的逐轮事实：投影优先，缺的按交互定向补，会话级事实从尾部定向取。
///
/// 事件面花三段代价：一段固定上限的会话级定向扫，一段固定上限的尾窗，加上为缺失轮次
/// 各补它自己那几帧。页里有轮次还没收口时不再放大任何一段窗口。
pub(super) fn page_facts(
    axon_root: &Path,
    session_id: &str,
    interaction_ids: &[&str],
    settled: &std::collections::HashSet<&str>,
) -> PageFacts {
    page_facts_within(
        axon_root,
        session_id,
        interaction_ids,
        settled,
        SESSION_TAIL_MAX_FRAMES,
    )
}

/// 补帧本体；`tail_frames` 是会话级尾扫的帧数上限。
///
/// 生产唯一调用点是 [`page_facts`]，恒传 [`SESSION_TAIL_MAX_FRAMES`]；把窗口做成入参
/// 是为了让测试能把它压到 0，从而证明逐轮事实不再依赖窗口宽度。
fn page_facts_within(
    axon_root: &Path,
    session_id: &str,
    interaction_ids: &[&str],
    settled: &std::collections::HashSet<&str>,
    tail_frames: usize,
) -> PageFacts {
    let mut facts = PageFacts::default();
    if interaction_ids.is_empty() {
        return facts;
    }
    let store = runtime_store(axon_root);
    let Ok(session) = DaemonSessionId::new(session_id.to_owned()) else {
        return facts;
    };
    /*
     * 投影表优先：答案、工具名与逐轮读数都在 `turn_activity` 里，一次按会话的区间查询
     * 就能给整页，不必再为它们扫事件日志。
     */
    if let Ok(projected) = store.turn_activities_for(session_id, interaction_ids) {
        for interaction_id in interaction_ids {
            let Some(row) = projected.get(*interaction_id) else {
                continue;
            };
            if let Some(answer) = row.answer_text.as_deref() {
                facts
                    .answers
                    .entry((*interaction_id).to_owned())
                    .or_insert_with(|| clamp_answer_text(answer));
                facts.projected_answers.insert((*interaction_id).to_owned());
            }
            if !row.tool_names.is_empty() {
                facts
                    .tool_names
                    .insert((*interaction_id).to_owned(), row.tool_names.clone());
                facts
                    .projected_tool_names
                    .insert((*interaction_id).to_owned());
            }
            if let Some(metrics_json) = row.metrics_json.as_deref()
                && let Ok(metrics) = serde_json::from_str::<TurnMetrics>(metrics_json)
            {
                facts.readings.insert(
                    (*interaction_id).to_owned(),
                    TurnReadings::from_metrics(&metrics),
                );
                facts
                    .projected_readings
                    .insert((*interaction_id).to_owned());
            }
            if row.finalized {
                facts.finalized.insert((*interaction_id).to_owned());
            }
        }
    }
    let path = store.event_log(&session).path();
    if path.exists() {
        // 余下的事实只从事件面取：会话级走固定窗口，逐轮走定向补帧。
        event_repair::fill(
            axon_root,
            session_id,
            &path,
            interaction_ids,
            settled,
            tail_frames,
            &mut facts,
        );
    }
    // 没有指标事件的轮次（CLI 直跑、指标写入失败、老会话）只补用时：工作项的创建与
    // 终态时间差就是这一轮的墙钟，与指标事件里的 `activeMs` 同一口径。
    let missing: Vec<&str> = interaction_ids
        .iter()
        .copied()
        .filter(|id| !facts.readings.contains_key(*id))
        .collect();
    for (interaction_id, elapsed) in work_item_elapsed_ms(axon_root, &missing) {
        facts.readings.entry(interaction_id).or_default().active_ms = Some(elapsed);
    }
    facts
}

/// 从一帧 wire 事件里取计划快照；不是计划帧时返回空。
///
/// 解析只有一份实现（`axon_session::plan_fact_of`）：写路径的投影与读路径的回源共用它，
/// 协议改名时两边一起编译报错。
fn plan_snapshot(payload: &serde_json::Value) -> Option<SessionPlanFact> {
    axon_session::plan_fact_of(payload)
}

/// 收下一条作业事件；启动与终态合并成同一行。
///
/// 名册路径只把 `job_completed` 帧喂进来，因此拿到的是收口事实（状态、实测耗时、
/// 退出码），恰好就是「跑完之后这一行该显示什么」。
pub(super) fn collect_job_fact(
    record: &axon_eventlog::RuntimeEventRecord,
    jobs: &mut Vec<SessionJobFact>,
) {
    match record.event_type.as_str() {
        "job_started" => {
            let Ok(reference) =
                serde_json::from_value::<axon_eventlog::JobRef>(record.payload.clone())
            else {
                return;
            };
            let row = job_row(jobs, &reference.job_id);
            row.kind = reference.kind;
            row.started_at_ms = Some(reference.started_at_ms);
        }
        "job_completed" => {
            let Ok(outcome) =
                serde_json::from_value::<axon_eventlog::JobOutcome>(record.payload.clone())
            else {
                return;
            };
            let row = job_row(jobs, &outcome.job_id);
            row.status = Some(outcome.status);
            row.elapsed_ms = outcome.elapsed_ms;
            row.exit_code = outcome.exit_code;
        }
        _ => {}
    }
}

/// 取（必要时新建）某个作业标识对应的那一行。
fn job_row<'a>(jobs: &'a mut Vec<SessionJobFact>, job_id: &str) -> &'a mut SessionJobFact {
    if let Some(position) = jobs.iter().position(|row| row.job_id == job_id) {
        return &mut jobs[position];
    }
    jobs.push(SessionJobFact {
        job_id: job_id.to_owned(),
        ..SessionJobFact::default()
    });
    let last = jobs.len() - 1;
    &mut jobs[last]
}
/// 工作项终态时间差：没有指标事件时唯一还能如实给出的用时。
fn work_item_elapsed_ms(axon_root: &Path, interaction_ids: &[&str]) -> HashMap<String, u64> {
    if interaction_ids.is_empty() {
        return HashMap::new();
    }
    let store = runtime_store(axon_root);
    let Ok(map) = store.with_snapshot_connection(|connection| {
        let placeholders = vec!["?"; interaction_ids.len()].join(",");
        let sql = format!(
            "SELECT inbox_id, finished_at_ms - started_at_ms FROM work_item_history \
             WHERE kind='turn' AND inbox_id IN ({placeholders})"
        );
        let mut statement = connection.prepare(&sql)?;
        let rows =
            statement.query_map(rusqlite::params_from_iter(interaction_ids.iter()), |row| {
                let elapsed: i64 = row.get(1)?;
                Ok((row.get::<_, String>(0)?, elapsed))
            })?;
        let mut map = HashMap::new();
        for (interaction_id, value) in rows.flatten() {
            if let Ok(value) = u64::try_from(value) {
                map.insert(interaction_id, value);
            }
        }
        Ok(map)
    }) else {
        return HashMap::new();
    };
    map
}

/// 一帧里是否是一次工具调用；是则给出工具名。
fn tool_call_name(payload: &serde_json::Value) -> Option<String> {
    let kind = payload.get("kind")?;
    if kind.get("type").and_then(serde_json::Value::as_str) != Some("toolCall") {
        return None;
    }
    let call = kind.get("payload")?;
    let name = call
        .get("toolName")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())?;
    Some(name.to_owned())
}

/// 正文超出索引预算时截断，并留一句可执行的说明。
fn clamp_answer_text(text: &str) -> String {
    if text.chars().count() <= ANSWER_TEXT_LIMIT_CHARS {
        return text.to_owned();
    }
    let mut clamped: String = text.chars().take(ANSWER_TEXT_LIMIT_CHARS).collect();
    clamped.push_str("\n\n（这一轮的正文较长，这里只给到前段；点开过程可回放完整记录。）");
    clamped
}

/// 同一次读取返回会话累计用量与累计墙钟耗时，避免 `session_metrics_with_fallback` 重复调用两次。
pub(super) fn session_metrics_payloads(
    axon_root: &Path,
    session_id: &str,
) -> (serde_json::Value, serde_json::Value) {
    let Ok(session) = DaemonSessionId::new(session_id.to_owned()) else {
        return (serde_json::Value::Null, serde_json::Value::Null);
    };
    let store = runtime_store(axon_root);
    let metrics = match store.session_metrics_with_fallback(&session) {
        Ok(metrics) => metrics,
        Err(_) => return (serde_json::Value::Null, serde_json::Value::Null),
    };
    let elapsed = metrics.as_ref().map_or(serde_json::Value::Null, |row| {
        serde_json::Value::from(row.total_active_ms)
    });
    let usage = metrics.unwrap_or_default();
    let total_tokens = usage
        .total_input_tokens
        .saturating_add(usage.total_cache_read_tokens)
        .saturating_add(usage.total_cache_write_tokens)
        .saturating_add(usage.total_output_tokens)
        .saturating_add(usage.total_reasoning_tokens);
    let usage_payload = serde_json::json!({
        "totalTokens": total_tokens,
        "inputTokens": usage.total_input_tokens,
        "cacheReadTokens": usage.total_cache_read_tokens,
        "cacheWriteTokens": usage.total_cache_write_tokens,
        "outputTokens": usage.total_output_tokens,
        "reasoningTokens": usage.total_reasoning_tokens,
    });
    (usage_payload, elapsed)
}

#[cfg(test)]
pub(super) fn settled_elapsed_ms(axon_root: &Path, session_id: &str) -> Option<u64> {
    let session = DaemonSessionId::new(session_id.to_owned()).ok()?;
    runtime_store(axon_root)
        .session_metrics_with_fallback(&session)
        .ok()
        .flatten()
        .map(|metrics| metrics.total_active_ms)
}

#[cfg(test)]
pub(super) fn session_usage_payload(axon_root: &Path, session_id: &str) -> serde_json::Value {
    session_metrics_payloads(axon_root, session_id).0
}

/// 会话行上的车道身份事实：能力块与模型读数共用同一次读取。
pub(super) struct SessionRowFacts {
    /// 能力块载荷：可写性、可中断与可答问都由它承载。
    pub(super) capability: serde_json::Value,
    /// 该车道使用的 provider。
    pub(super) provider: String,
    /// 该车道使用的模型标识。
    pub(super) model: String,
    /// 该车道展示用的模型名。
    pub(super) model_name: String,
}

/// 最新一轮的 metadata 事实：一次尾窗轻读取回，供模型强度与反思提示共用。
///
/// 口径只有一条：只读最新一轮的 metadata，读不到就当没有（`None`），不回退整条 thread。
pub(super) fn latest_turn_facts(
    axon_root: &Path,
    session_id: &str,
) -> Option<crate::run_commands::run_thread_store::LatestTurnFacts> {
    let run_session_id = session_run_session_id(axon_root, session_id)?;
    /*
     * 侧车表优先：一次主键查询就能拿到三个标量，与历史长度无关。
     *
     * 缺行（老数据、写侧失败、还没跑过一轮）才回落 4 MiB 尾窗读：那条路径虽然恒定
     * 4 MiB，但比主键查询贵两个数量级，因此只作兜底。
     *
     * 行在但三项全空同样回落：轮后治理的反思提示是补写在 thread 上的独立事件，侧车
     * 那条补写可能失败（只记 warning）。行存在就直接返回，会让「提示」永久消失到
     * 下一轮，而尾窗里其实有真值。
     */
    if let Ok(Some(facts)) = runtime_store(axon_root).latest_thread_turn_facts(&run_session_id) {
        let empty = facts.model_name.is_none()
            && facts.reasoning_effort.is_none()
            && facts.reflection_notice.is_none();
        if !empty {
            return Some(crate::run_commands::run_thread_store::LatestTurnFacts {
                model_name: facts.model_name,
                reasoning_effort: facts.reasoning_effort,
                reflection_notice: facts.reflection_notice,
            });
        }
    }
    // 缺侧车行时的 4 MiB JSONL 尾窗兜底按末分片指纹缓存（含负缓存），避免反复整块读盘。
    let stamp = JsonlThreadEventStore::thread_tail_stamp(axon_root, &run_session_id);
    let cache_key = (axon_root.to_path_buf(), run_session_id.clone());
    {
        let cache = LATEST_TURN_FACTS_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((cached_stamp, cached_value)) = cache.get(&cache_key)
            && *cached_stamp == stamp
        {
            return cached_value.clone();
        }
    }
    let resolved = crate::run_commands::run_thread_store::latest_turn_facts_at_root(
        axon_root,
        &run_session_id,
    );
    let mut cache = LATEST_TURN_FACTS_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= LATEST_TURN_FACTS_CACHE_LIMIT && !cache.contains_key(&cache_key) {
        cache.clear();
    }
    cache.insert(cache_key, (stamp, resolved.clone()));
    resolved
}

/// 车道当前模型的权威事实。
///
/// provider 与模型标识取会话行（同一请求已经读过）；展示别名与思考强度只有最新一轮
/// metadata 里才有，取到就用它、取不到就退回会话行的名字或为空，绝不为此回读整条 thread。
pub(super) fn effective_model_payload(
    row: Option<&SessionRowFacts>,
    latest: Option<&crate::run_commands::run_thread_store::LatestTurnFacts>,
) -> serde_json::Value {
    let Some(row) = row else {
        return serde_json::Value::Null;
    };
    let name = latest
        .and_then(|facts| facts.model_name.clone())
        .unwrap_or_else(|| row.model_name.clone());
    serde_json::json!({
        "provider": row.provider,
        "model": row.model,
        "name": name,
        "reasoningEffort": latest.and_then(|facts| facts.reasoning_effort.clone()),
    })
}

/// 该车道最近一轮的记忆反思提示；读不到时返回 `Null`。
///
/// 反思是轮后异步治理写进轮次 metadata 的产物，只认最新那一轮；没有就是没有，
/// 不拿更早的轮次或整条 thread 来补。
pub(super) fn reflection_notice_payload(
    latest: Option<&crate::run_commands::run_thread_store::LatestTurnFacts>,
) -> serde_json::Value {
    latest
        .and_then(|facts| facts.reflection_notice.clone())
        .map_or(serde_json::Value::Null, serde_json::Value::from)
}

/// 车道的运行时 session 标识。
///
/// 只有「最新一轮记录」还留在运行会话名下（`sessions.current_run_id`）：模型事实与
/// 反思提示按它对 thread 反查。会话累计与逐轮读数不再经这一层，它们直接按车道键读
/// 投影与事件。
fn session_run_session_id(axon_root: &Path, session_id: &str) -> Option<String> {
    let store = runtime_store(axon_root);
    store
        .with_snapshot_connection(|connection| {
            connection.query_row(
                "SELECT current_run_id FROM sessions WHERE session_id = ?1",
                [session_id],
                |row| row.get::<_, String>(0),
            )
        })
        .ok()
}

#[path = "workbench_http_session_readings_repair.rs"]
mod event_repair;

#[cfg(test)]
#[path = "workbench_http_session_readings_tests.rs"]
mod tests;
