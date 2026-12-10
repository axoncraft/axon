//! 一页历史的事件面补帧：会话级事实定向取，逐轮事实有界尾扫加定向补。
//!
//! 投影表覆盖到的轮次完全不碰事件日志。剩下的按交互定向取自己的那几帧：帧索引里的
//! 交互指纹把解压范围收窄到这条交互，缺失的轮次全部命中即停，因此代价正比于这一页
//! 真正缺的那几条交互，与一条会话跑了多久无关。
//!
//! 会话级事实（计划快照、后台作业）不属于任何一轮，因此按事件类型从尾部定向取：倒着
//! 走，碰到最近一条计划就收，作业按标识各取最新一条，另给一个帧数上界兜住异常日志。
//! 尾窗依然扫一遍，它是窗口内逐轮事实的来源，也是定向取中途失败时的会话级兜底；两边
//! 按「定向优先、尾窗补缺」合并，同一个作业不会因为两条路径都读到而出现两行。

use std::collections::HashSet;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use axon_eventlog::{RuntimeEventKind, TurnMetrics};

use super::runtime_store;
use super::{
    PageFacts, SessionJobFact, SessionPlanFact, TurnReadings, clamp_answer_text, collect_job_fact,
    plan_snapshot, tool_call_name,
};

/// 自愈回填的尝试记录上限：超过就整体清空，丢掉记录只意味着多试一次写库。
const BACKFILL_ATTEMPT_LIMIT: usize = 4096;

/// 已经尝试过冷读自愈回填的 `(数据根, 会话标识, 投影水位)`。
///
/// 回填是读路径上的写事务：同一会话在同一水位上重复尝试只会反复抢写锁，而 `GET` 侧
/// 还会把失败静默吞掉，表现为「每次都慢一下」。水位推进后允许再试一次。
static BACKFILL_ATTEMPTS: LazyLock<Mutex<HashSet<(std::path::PathBuf, String, u64)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// 登记一次回填尝试；同一键已经登记过时返回 `false`。
fn claim_backfill_attempt(axon_root: &Path, session_id: &str, watermark: u64) -> bool {
    let mut attempts = BACKFILL_ATTEMPTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = (axon_root.to_path_buf(), session_id.to_owned(), watermark);
    if attempts.len() >= BACKFILL_ATTEMPT_LIMIT && !attempts.contains(&key) {
        attempts.clear();
    }
    attempts.insert(key)
}

/// 会话级事实的兜底尾扫最多回看的帧数。
///
/// 权威来源是会话级事实投影（`session_plan` / `session_job`），这里只服务两种边缘：投影
/// 水位落后于事件水位，以及投影里还一条会话级事实都没有。两者都是「最近才发生过什么」的
/// 问题，因此与作业名册同一档窗口即可。旧口径是两万帧，那正是冷启动被拖成秒级的原因：
/// 停止条件要求两类作业各凑满 64 条，真实会话几乎凑不满，于是每次都扫满整个预算。
const SESSION_FACT_TAIL_FRAMES: usize =
    super::super::workbench_http_session_jobs::JOB_FACT_TAIL_FRAMES;

/// 补一页历史的事件面事实：会话级事实优先取投影，逐轮有界尾扫，再为仍然缺失的轮次定向补帧。
pub(super) fn fill(
    axon_root: &Path,
    session_id: &str,
    path: &Path,
    interaction_ids: &[&str],
    settled: &HashSet<&str>,
    tail_frames: usize,
    facts: &mut PageFacts,
) {
    let wanted: HashSet<&str> = interaction_ids.iter().copied().collect();
    /*
     * 会话级事实的权威来源是投影：一次主键查加一次按会话的区间查，代价与会话跑了多久无关。
     * 投影落后时不整体回源，只补它水位之后的那一段：运行中的会话每批事件都会让投影短暂
     * 落后，这条把「每次固定扫一个窗口」降到「扫刚写进去的几十帧」。
     */
    let projected = projected_session_facts(axon_root, session_id);
    let projection_current = projected.as_ref().is_some_and(|facts| facts.current);
    // 自愈回填的幂等键：同一会话在同一投影水位上只尝试一次写库。
    let projected_watermark = projected.as_ref().map_or(0, |facts| facts.watermark);
    /*
     * 没有水位行的存量会话也允许信任已 finalized 的轮次：这些标记只能来自冷读回填，
     * 继续为它们整窗回扫不会得到新事实。
     */
    let baseline_missing = projected.is_none();
    let projection_trusted = projection_current || baseline_missing;
    /*
     * 尾窗的两个产物（页内逐轮事实、会话级事实兜底）都已由投影给出时，扫这一段纯属重复
     * 劳动：一页冷开最贵的那一项就是它。页内有任何已收口轮次既未标记 `finalized` 又缺
     * 正文或读数时照旧扫，宁慢不缺。
     */
    let covered = projection_trusted && page_covered_by_projection(interaction_ids, settled, facts);
    let mut tail_plan: Option<SessionPlanFact> = None;
    let mut tail_jobs: Vec<SessionJobFact> = Vec::new();
    if !covered {
        collect_tail_window(
            path,
            tail_frames,
            &wanted,
            facts,
            &mut tail_plan,
            &mut tail_jobs,
        );
    }
    match projected {
        Some(projected) => {
            facts.plan = projected.plan;
            facts.jobs = projected.jobs;
            if !projected.current {
                // 只补水位之后：扫描量正比于落后多少，而不是固定窗口宽度。
                let mut suffix_plan: Option<SessionPlanFact> = None;
                let mut suffix_jobs: Vec<SessionJobFact> = Vec::new();
                collect_session_facts(
                    path,
                    &mut suffix_plan,
                    &mut suffix_jobs,
                    projected.watermark,
                );
                merge_suffix(facts, suffix_plan, suffix_jobs);
            }
        }
        None => collect_session_facts(path, &mut facts.plan, &mut facts.jobs, 0),
    }
    absorb_fallback(&mut facts.plan, &mut facts.jobs, tail_plan, tail_jobs);
    let (in_flight, directed_complete, missing) =
        collect_directed(axon_root, path, interaction_ids, projection_trusted, facts);
    if !covered
        && (projection_current || (baseline_missing && directed_complete))
        && claim_backfill_attempt(axon_root, session_id, projected_watermark)
    {
        persist_backfilled_finalized(
            axon_root,
            session_id,
            &missing,
            settled,
            &in_flight,
            directed_complete,
            facts,
        );
    }
}

/// 投影是否已经覆盖这一页：每一轮**已收口**的轮次都已标记 `finalized`，或同时有正文与读数。
///
/// 在途轮次天然没有收口正文与读数，拿它们当缺口会让每一次流式读都退回整段尾扫。
/// 历史注入消息与空回答轮在 `turn_activity` 里带 `finalized = true`，避免每次打开反复回扫。
pub(super) fn page_covered_by_projection(
    interaction_ids: &[&str],
    settled: &HashSet<&str>,
    facts: &PageFacts,
) -> bool {
    if interaction_ids.is_empty() {
        return false;
    }
    interaction_ids
        .iter()
        .filter(|interaction_id| settled.contains(*interaction_id))
        .all(|interaction_id| {
            facts.finalized.contains(*interaction_id)
                || (facts.answers.contains_key(*interaction_id)
                    && facts.readings.contains_key(*interaction_id))
        })
}

/// 会话级事实的投影基线。
struct ProjectedSessionFacts {
    plan: Option<SessionPlanFact>,
    jobs: Vec<SessionJobFact>,
    /// 已投影到的序号：回源只补它之后的那一段。
    watermark: u64,
    /// 投影是否已经追上事件水位。
    current: bool,
}

/// 会话级事实的投影读法；单次只读快照连接取齐水位、计划与作业。
fn projected_session_facts(axon_root: &Path, session_id: &str) -> Option<ProjectedSessionFacts> {
    let store = runtime_store(axon_root);
    let id = axon_domain::DaemonSessionId::new(session_id.to_owned()).ok()?;
    let snapshot = store.session_facts_snapshot(&id).ok().flatten()?;
    /*
     * 没有水位行就整体回源：既可能是这一份库还没投影过，也可能水位行与事实行不一致。
     * 两种情况下都找不到「从哪儿补起」的界，按整窗扫是唯一正确的选择。
     */
    let watermark = snapshot.watermark?;
    /*
     * 水位为 0 且仍有历史事件且两类行都空：说明这一份库还没补回填，整体回源。
     * 水位 > 0 或本身无事件（last_event_sequence == 0）时，空清单就是真实事实，不再回扫日志。
     */
    if snapshot.plan.is_none()
        && snapshot.jobs.is_empty()
        && watermark == 0
        && snapshot.last_event_sequence > 0
    {
        return None;
    }
    Some(ProjectedSessionFacts {
        plan: snapshot.plan,
        jobs: snapshot.jobs,
        watermark,
        current: snapshot.current,
    })
}

/// 把水位之后的会话级事实并进基线：水位之后读到的更新，因此以它们为准。
fn merge_suffix(
    facts: &mut PageFacts,
    suffix_plan: Option<SessionPlanFact>,
    suffix_jobs: Vec<SessionJobFact>,
) {
    if suffix_plan.is_some() {
        facts.plan = suffix_plan;
    }
    for row in suffix_jobs {
        match facts
            .jobs
            .iter_mut()
            .find(|known| known.job_id == row.job_id)
        {
            Some(known) => *known = row,
            None => facts.jobs.push(row),
        }
    }
}

/// 尾部窗口：窗口内顺带读到的逐轮事实，外加定向取没给出的会话级事实。
///
/// `max_frames` 是硬上限。页内还有未收口的轮次时这里也不放大：那些轮次的答案与读数
/// 由定向补帧负责。会话级事实只往 `plan` 与 `jobs` 里写，由调用方按「定向优先」合并，
/// 因此尾窗读到同一份事实时只会补空缺字段，不会覆盖定向取已经给出的结论。
fn collect_tail_window(
    path: &Path,
    max_frames: usize,
    wanted: &HashSet<&str>,
    facts: &mut PageFacts,
    plan: &mut Option<SessionPlanFact>,
    jobs: &mut Vec<SessionJobFact>,
) {
    /*
     * 只扫到「本页最早那一轮」为止：代价正比于这一页真实占用的帧数，与日志总长无关。
     */
    let mut current: Option<String> = None;
    let mut covered: HashSet<String> = HashSet::new();
    let mut tail_tools: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let _ = axon_eventlog::read_tail_scan(path, max_frames, |record| {
        match record.event_type.as_str() {
            "turn_completed" => {
                let Some(interaction_id) = record
                    .payload
                    .get("interactionId")
                    .and_then(serde_json::Value::as_str)
                else {
                    current = None;
                    return true;
                };
                // 已经覆盖完整页、又遇到更早的一轮：这一页到此为止。
                if wanted.contains(interaction_id) {
                    covered.insert(interaction_id.to_owned());
                } else if !covered.is_empty() {
                    return false;
                }
                current = Some(interaction_id.to_owned());
                if let Some(answer) = record
                    .payload
                    .get("response")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                {
                    facts
                        .answers
                        .entry(interaction_id.to_owned())
                        .or_insert_with(|| clamp_answer_text(answer));
                }
                if let Some(names) = payload_tool_names(&record.payload)
                    && !names.is_empty()
                {
                    facts
                        .tool_names
                        .entry(interaction_id.to_owned())
                        .or_insert(names);
                }
            }
            "turn_metrics" => {
                // `turn_metrics` 在日志中紧跟在 `turn_completed` 之后；倒序扫描时它会先于所属轮次的
                // `turn_completed` 到达，绝不能按 `current` 归属（否则会错挂到更新的一轮）。
                let owner = record
                    .interaction_id
                    .as_deref()
                    .or_else(|| {
                        record
                            .payload
                            .get("interactionId")
                            .or_else(|| record.payload.get("turnId"))
                            .and_then(serde_json::Value::as_str)
                    })
                    .map(str::trim)
                    .filter(|value| !value.is_empty() && wanted.contains(value));
                let Some(owner) = owner else {
                    return true;
                };
                let Ok(metrics) = serde_json::from_value::<TurnMetrics>(record.payload.clone())
                else {
                    return true;
                };
                facts
                    .readings
                    .entry(owner.to_owned())
                    .or_insert_with(|| TurnReadings::from_metrics(&metrics));
            }
            "wire_event" => {
                /*
                 * 计划是会话级事实：反向扫描遇到的第一个 `planUpdate` 就是最新那一份，
                 * 取到即止。热路径只做一次 `kind.type` 比较，非计划帧不反序列化、不分配。
                 */
                if plan.is_none()
                    && let Some(snapshot) = plan_snapshot(&record.payload)
                {
                    *plan = Some(snapshot);
                }
                let owner = record
                    .interaction_id
                    .as_deref()
                    .or_else(|| {
                        record
                            .payload
                            .get("interactionId")
                            .and_then(serde_json::Value::as_str)
                    })
                    .or(current.as_deref());
                let (Some(owner), Some(name)) = (owner, tool_call_name(&record.payload)) else {
                    return true;
                };
                if !wanted.contains(owner) {
                    return true;
                }
                let names = tail_tools.entry(owner.to_owned()).or_default();
                if !names.iter().any(|known| known == &name) {
                    names.push(name);
                }
            }
            "job_started" | "job_completed" => {
                // 作业是会话级事实：它不属于某一轮，因此在收口边界之外单独收集。
                collect_job_fact(record, jobs);
            }
            _ => {}
        }
        true
    });
    // 反向攒出来的工具名翻回模型真实动作顺序，仅补投影缺失的轮次。
    for (owner, mut names) in tail_tools {
        names.reverse();
        facts.tool_names.entry(owner).or_insert(names);
    }
}

/// 会话级事实的兜底回源：从尾部倒着走，计划取最近一条，作业按标识各取最新一类事实。
///
/// 只有投影落后或投影里一条都没有时才会走到这里。窗口是 [`SESSION_FACT_TAIL_FRAMES`]，
/// 与作业名册同一档，因此代价是毫秒级、与会话总长度无关。
///
/// 不再设「凑满 64 条作业就收工」的提前停止：那条件在真实会话里几乎不会成立，实际效果
/// 永远是扫满整个预算，把一次翻页拖成上万帧解压。窗口本身已经是有效上界，提前停止只会
/// 让代码读起来像是省了事。读失败（索引缺失、帧解码失败）时保留已经拿到的部分，
/// 不报错，也不清空。
pub(super) fn collect_session_facts(
    path: &Path,
    plan: &mut Option<SessionPlanFact>,
    jobs: &mut Vec<SessionJobFact>,
    floor_seq: u64,
) {
    let mut started: HashSet<String> = HashSet::new();
    let mut completed: HashSet<String> = HashSet::new();
    let _ = axon_eventlog::read_tail_scan(path, SESSION_FACT_TAIL_FRAMES, |record| {
        /*
         * 水位之前的事实已经在投影里了：倒扫到水位就收工，扫描量因此正比于「落后多少」，
         * 而不是每次都重扫一个固定窗口。水位为 0 表示没有可用水位，按整窗扫。
         */
        if floor_seq > 0 && record.sequence <= floor_seq {
            return false;
        }
        match record.event_type.as_str() {
            "wire_event" => {
                // 计划只认最近一条：倒扫里第一次读到的就是最新那一份，不必再往后走。
                if plan.is_none()
                    && let Some(snapshot) = plan_snapshot(&record.payload)
                {
                    *plan = Some(snapshot);
                }
            }
            "job_started" | "job_completed" => {
                /*
                 * 同一作业的同一类事实只认最近一条：倒扫里先到的是较新的记录，重试留下
                 * 的旧记录不再覆盖它。启动与收口各留一份，`collect_job_fact` 按标识合并
                 * 成一行，与尾窗路径完全同一套规则。
                 */
                let Some(job_id) = record
                    .payload
                    .get("jobId")
                    .and_then(serde_json::Value::as_str)
                else {
                    return true;
                };
                let seen = if record.event_type.as_str() == "job_completed" {
                    &mut completed
                } else {
                    &mut started
                };
                if seen.insert(job_id.to_owned()) {
                    collect_job_fact(record, jobs);
                }
            }
            _ => {}
        }
        true
    });
}

/// 尾窗兜底：定向取已经给出的作业行与字段保持原样，尾窗只补它没读到的部分。
///
/// 定向取中途失败（索引缺失、帧解码失败）时，尾窗是唯一还能给出会话级事实的来源，
/// 因此不能因为它排在后面就整体丢弃；反过来，定向取读到的值更权威，不能被更旧的
/// 尾窗记录覆盖，否则同一个作业会凭旧记录改写终态。
fn absorb_fallback(
    plan: &mut Option<SessionPlanFact>,
    jobs: &mut Vec<SessionJobFact>,
    tail_plan: Option<SessionPlanFact>,
    tail_jobs: Vec<SessionJobFact>,
) {
    if plan.is_none() {
        *plan = tail_plan;
    }
    for row in tail_jobs {
        match jobs.iter_mut().find(|known| known.job_id == row.job_id) {
            Some(known) => {
                if known.kind.is_empty() {
                    known.kind = row.kind;
                }
                if known.started_at_ms.is_none() {
                    known.started_at_ms = row.started_at_ms;
                }
                if known.status.is_none() {
                    known.status = row.status;
                }
                if known.elapsed_ms.is_none() {
                    known.elapsed_ms = row.elapsed_ms;
                }
                if known.exit_code.is_none() {
                    known.exit_code = row.exit_code;
                }
            }
            None => jobs.push(row),
        }
    }
}

/// 按缺失的交互定向补帧：只碰这些交互自己的帧。
///
/// 只有已收口的轮次才写下 `turn_completed` 与 `turn_metrics`，在途轮次一定还没有这两条
/// 事件；把它们一并交给索引倒推，只会让索引把这条交互的帧解到自己的帧预算上，因此先
/// 按在途表排除。定向读取读失败时保持已经拿到的部分，不回退到整段尾扫。
fn collect_directed(
    axon_root: &Path,
    path: &Path,
    interaction_ids: &[&str],
    projection_trusted: bool,
    facts: &mut PageFacts,
) -> (HashSet<String>, bool, Vec<String>) {
    let missing: Vec<&str> = interaction_ids
        .iter()
        .copied()
        .filter(|id| {
            !(projection_trusted && facts.finalized.contains(*id))
                && (!facts.answers.contains_key(*id) || !facts.readings.contains_key(*id))
        })
        .collect();
    if missing.is_empty() {
        return (HashSet::new(), true, Vec::new());
    }
    let missing_ids: Vec<String> = missing.iter().map(|id| (*id).to_owned()).collect();
    let in_flight = in_flight_interactions(axon_root, &missing);
    let wanted: Vec<&str> = missing
        .iter()
        .copied()
        .filter(|id| !in_flight.contains(*id))
        .collect();
    if wanted.is_empty() {
        return (in_flight, true, missing_ids);
    }
    // 单趟同时取回 `turn_completed` 与 `turn_metrics`，避免对历史日志扫描两遍。
    let mut kinds: Vec<&str> = Vec::with_capacity(2);
    if wanted.iter().any(|id| !facts.answers.contains_key(*id)) {
        kinds.push(RuntimeEventKind::TurnCompleted.as_str());
    }
    if wanted.iter().any(|id| !facts.readings.contains_key(*id)) {
        kinds.push(RuntimeEventKind::TurnMetrics.as_str());
    }
    let (entries, scan_complete) =
        match axon_eventlog::read_latest_per_interaction_kinds_report(path, &wanted, &kinds) {
            Ok((entries, complete)) => (entries, complete),
            Err(_) => (Vec::new(), false),
        };
    for entry in entries {
        match entry.record.event_type {
            RuntimeEventKind::TurnCompleted => {
                if let Some(names) = payload_tool_names(&entry.record.payload)
                    && !names.is_empty()
                {
                    facts
                        .tool_names
                        .entry(entry.interaction_id.clone())
                        .or_insert(names);
                }
                let Some(answer) = entry
                    .record
                    .payload
                    .get("response")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                else {
                    continue;
                };
                // 投影行已经在里面时保留投影值：事件日志只兜底，绝不覆盖投影的结论。
                facts
                    .answers
                    .entry(entry.interaction_id)
                    .or_insert_with(|| clamp_answer_text(answer));
            }
            RuntimeEventKind::TurnMetrics => {
                let Ok(metrics) = serde_json::from_value::<TurnMetrics>(entry.record.payload)
                else {
                    continue;
                };
                facts
                    .readings
                    .entry(entry.interaction_id)
                    .or_insert_with(|| TurnReadings::from_metrics(&metrics));
            }
            _ => {}
        }
    }
    (in_flight, scan_complete, missing_ids)
}

/// 从 `turn_completed` 载荷中读取去重工具名列表。
fn payload_tool_names(payload: &serde_json::Value) -> Option<Vec<String>> {
    payload
        .get("toolNames")
        .and_then(serde_json::Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(serde_json::Value::as_str)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect()
        })
}

/// 将冷读回源完成的历史已收口轮次一次性回填为 `finalized = true`，
/// 避免存量注入消息、空回答或无指标历史轮次在后续打开时反复触发事件日志回扫。
///
/// 回填只标记 `finalized`，永不改写正文、工具名与读数：读侧取到的正文是给当前页展示的
/// 裁剪版本，写回会把库里的完整原文替换成截断结果。只有投影行已经自带该字段，或者本轮
/// 定向扫描完整且确实没有这些事实时，才允许标记，避免把尚未落库的事实永久固化为空。
fn persist_backfilled_finalized(
    axon_root: &Path,
    session_id: &str,
    processed: &[String],
    settled: &HashSet<&str>,
    in_flight: &HashSet<String>,
    directed_complete: bool,
    facts: &mut PageFacts,
) {
    let now_ms = axon_time::unix_now_ms();
    let mut batch = Vec::new();
    for interaction_id in processed {
        if !settled.contains(interaction_id.as_str())
            || facts.finalized.contains(interaction_id)
            || in_flight.contains(interaction_id)
        {
            continue;
        }
        // 读侧事实只在投影行没有该字段时才会补进来，这类事实尚未落库；回填时不能只写
        // finalized 就完事，否则下一次打开会把它们读成空。留给后续冷读继续补，扫描本身
        // 不会改写库里的任何原文。
        if facts.answers.contains_key(interaction_id)
            && !facts.projected_answers.contains(interaction_id)
        {
            continue;
        }
        if facts.readings.contains_key(interaction_id)
            && !facts.projected_readings.contains(interaction_id)
        {
            continue;
        }
        if facts
            .tool_names
            .get(interaction_id)
            .is_some_and(|names| !names.is_empty())
            && !facts.projected_tool_names.contains(interaction_id)
        {
            continue;
        }
        let has_both = facts.answers.contains_key(interaction_id)
            && facts.readings.contains_key(interaction_id);
        if !directed_complete && !has_both {
            continue;
        }
        batch.push(axon_session::TurnActivity {
            session_id: session_id.to_owned(),
            interaction_id: interaction_id.clone(),
            received_at_ms: now_ms,
            answer_text: None,
            tool_names: Vec::new(),
            metrics_json: None,
            finalized: true,
            first_seq: None,
            last_seq: None,
        });
        facts.finalized.insert(interaction_id.clone());
    }
    if !batch.is_empty() {
        let _ = runtime_store(axon_root).upsert_turn_activities_batch(&batch, now_ms);
    }
}

/// 还在途（排队或运行中）的轮次。
///
/// 在途表只放排队与运行中的行，终态行搬进历史表，因此在这里读到一行就说明这一轮还没
/// 收口，不需要再看任何状态词表。
fn in_flight_interactions(axon_root: &Path, interaction_ids: &[&str]) -> HashSet<String> {
    if interaction_ids.is_empty() {
        return HashSet::new();
    }
    let store = runtime_store(axon_root);
    let Ok(in_flight) = store.with_snapshot_connection(|connection| {
        let placeholders = vec!["?"; interaction_ids.len()].join(",");
        let sql = format!("SELECT inbox_id FROM work_items WHERE inbox_id IN ({placeholders})");
        let mut statement = connection.prepare(&sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(interaction_ids.iter()), |row| {
                row.get::<_, Option<String>>(0)
            })?;
        let mut in_flight = HashSet::new();
        for interaction_id in rows.flatten().flatten() {
            in_flight.insert(interaction_id);
        }
        Ok(in_flight)
    }) else {
        return HashSet::new();
    };
    in_flight
}
