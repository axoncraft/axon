//! 一页历史的补帧契约：投影优先，投影覆盖不到的轮次由事件日志定向补，会话级事实按
//! 事件类型从尾部定向取。
//!
//! 断言的是不变式而不是某一次扫描路径：页里有一轮还没收口时，其他轮次的答案与读数
//! 照样齐全；把尾扫窗口压到 0 之后它们依然齐全，说明这些事实来自按交互定向补帧，
//! 与窗口宽度无关，页内出现未收口的轮次不会把代价放大成整段回放。计划与作业同理：
//! 它们落在尾窗之外时仍必须读全，不能让长会话整段丢掉计划快照与后台作业清单。

use std::path::PathBuf;

use axon_domain::{
    AudienceContext, AudienceKind, DaemonSessionId, DisclosurePolicy, InteractionId,
    InteractionRecord, InteractionSource, ReplyRoute, ScopeRef,
};
use axon_eventlog::{RuntimeEventKind, RuntimeEventRecord};
use axon_session::{InteractionStore as _, RuntimeStore as _, SqliteRuntimeStore};

use super::{
    SESSION_TAIL_MAX_FRAMES, page_facts, page_facts_within, session_usage_payload,
    settled_elapsed_ms,
};

struct Fixture {
    root: PathBuf,
    session_id: String,
    store: SqliteRuntimeStore,
    writer: axon_eventlog::EventLogWriter,
    next_received_at_ms: u64,
}

impl Fixture {
    fn new() -> Self {
        let root = axon_test_support::test_temp_root()
            .join(format!("session-readings-{}", uuid::Uuid::new_v4()));
        let data_dir = root.join(axon_config::AXON_RUNTIME_DATA_DIR);
        std::fs::create_dir_all(&data_dir).expect("创建运行态目录");
        let store = SqliteRuntimeStore::from_root(&data_dir);
        store.initialize().expect("初始化运行态库");
        let session_id = axon_session::new_session_id().as_str().to_owned();
        let session = DaemonSessionId::new(session_id.clone()).expect("合法会话标识");
        store.create_session(&session, ".", 1).expect("登记会话行");
        let writer = store.event_log(&session).writer().expect("事件日志写入");
        Self {
            root,
            session_id,
            store,
            writer,
            next_received_at_ms: 1_000,
        }
    }

    /// 登记一条入站交互，返回它的标识。
    fn append_interaction(&mut self, content: &str) -> String {
        let interaction_id = format!("interaction-{}", uuid::Uuid::new_v4());
        let received_at_ms = self.next_received_at_ms;
        self.next_received_at_ms = self.next_received_at_ms.saturating_add(1);
        let record = InteractionRecord::new(
            DaemonSessionId::new(self.session_id.clone()).expect("合法会话标识"),
            InteractionId::new(interaction_id.clone()).expect("合法交互标识"),
            InteractionSource::new("desktop", format!("msg-{}", uuid::Uuid::new_v4()))
                .expect("来源"),
            ScopeRef::workspace(format!("ws-{}", uuid::Uuid::new_v4())).expect("作用域"),
            AudienceContext::new(AudienceKind::Private, DisclosurePolicy::PrivateOnly),
            ReplyRoute::new("desktop", "terminal-fixture").expect("回复路由"),
            content,
            received_at_ms,
        )
        .expect("交互记录");
        self.store.append(&record).expect("交互入库");
        interaction_id
    }

    /// 落一条投影行：索引页的答案与读数优先取自这里。
    fn seed_projection(&self, interaction_id: &str, answer: &str, active_ms: u64) {
        let metrics = turn_metrics_payload(interaction_id, active_ms, 1);
        self.store
            .with_read_connection(|connection| {
                connection.execute(
                    "INSERT INTO turn_activity (
                         session_id, interaction_id, received_at_ms, answer_text, tool_names_json,
                         metrics_json, updated_at_ms
                     ) VALUES (?1, ?2, 1, ?3, NULL, ?4, 1)",
                    rusqlite::params![
                        self.session_id,
                        interaction_id,
                        answer,
                        serde_json::to_string(&metrics).expect("指标序列化"),
                    ],
                )
            })
            .expect("写入投影行");
    }

    /// 落一轮的收口事实：最终正文与逐轮读数各一帧。
    fn append_completed(&mut self, interaction_id: &str, response: &str, active_ms: u64) {
        self.append(
            RuntimeEventKind::TurnCompleted,
            interaction_id,
            serde_json::json!({ "interactionId": interaction_id, "response": response }),
        );
        self.append(
            RuntimeEventKind::TurnMetrics,
            interaction_id,
            turn_metrics_payload(interaction_id, active_ms, 11),
        );
    }

    /// 落一帧运行中轮次的流式事件：有过程，没有收口。
    fn append_running_frame(&mut self, interaction_id: &str) {
        self.append(
            RuntimeEventKind::Other("wire_event".to_owned()),
            interaction_id,
            serde_json::json!({
                "interactionId": interaction_id,
                "kind": { "type": "textDelta", "payload": { "text": "还在写" } },
            }),
        );
    }

    /// 标记一条交互还在途：在途表只放排队与运行中的行。
    fn mark_in_flight(&self, interaction_id: &str) {
        self.store
            .with_read_connection(|connection| {
                connection.execute(
                    "INSERT INTO work_items (
                         execution_id, session_id, kind, attempt, priority, inbox_id, status,
                         created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, 'turn', 0, 0, ?3, 'running', 1, 1)",
                    rusqlite::params![
                        format!("work-{}", uuid::Uuid::new_v4()),
                        self.session_id,
                        interaction_id,
                    ],
                )
            })
            .expect("登记在途工作项");
    }

    /// 落一行会话累计投影：累计读数的默认来源。
    fn seed_session_metrics(
        &self,
        turn_count: u64,
        total_active_ms: u64,
        input_tokens: u64,
        output_tokens: u64,
    ) {
        self.store
            .with_read_connection(|connection| {
                connection.execute(
                    "INSERT INTO session_metrics(session_id,turn_count,total_active_ms,\
                     total_input_tokens,total_output_tokens,updated_at_ms) \
                     VALUES(?1,?2,?3,?4,?5,1) \
                     ON CONFLICT(session_id) DO UPDATE SET \
                         turn_count=excluded.turn_count, \
                         total_active_ms=excluded.total_active_ms, \
                         total_input_tokens=excluded.total_input_tokens, \
                         total_output_tokens=excluded.total_output_tokens",
                    rusqlite::params![
                        self.session_id,
                        turn_count as i64,
                        total_active_ms as i64,
                        input_tokens as i64,
                        output_tokens as i64,
                    ],
                )
            })
            .expect("写入累计投影");
    }

    /// 落投影水位与事件水位：两者的大小关系就是「投影落后」的判据。
    fn seed_watermarks(&self, last_projected_seq: u64, last_event_sequence: u64) {
        self.store
            .with_read_connection(|connection| {
                connection.execute(
                    "INSERT INTO projection_state(session_id,last_projected_seq,updated_at_ms) \
                     VALUES(?1,?2,1) \
                     ON CONFLICT(session_id) DO UPDATE SET \
                         last_projected_seq=excluded.last_projected_seq",
                    rusqlite::params![self.session_id, last_projected_seq as i64],
                )?;
                connection.execute(
                    "UPDATE sessions SET last_event_sequence=?1 WHERE session_id=?2",
                    rusqlite::params![last_event_sequence as i64, self.session_id],
                )
            })
            .expect("写入水位");
    }

    fn append(&mut self, kind: RuntimeEventKind, interaction_id: &str, payload: serde_json::Value) {
        let sequence = self.writer.next_sequence();
        let record = RuntimeEventRecord::new(sequence, 1_000 + sequence, kind, payload)
            .with_interaction(interaction_id);
        self.writer.append_batch(&[record]).expect("写入事件");
    }

    /// 落一条会话级事件：计划与作业都不属于任何一轮，因此不带交互归属。
    fn append_session_level(&mut self, kind: RuntimeEventKind, payload: serde_json::Value) {
        let sequence = self.writer.next_sequence();
        let record = RuntimeEventRecord::new(sequence, 1_000 + sequence, kind, payload);
        self.writer.append_batch(&[record]).expect("写入事件");
    }
}

/// 一份完整的 `turn_metrics` 载荷；缺字段会让反序列化整体失败。
fn turn_metrics_payload(
    interaction_id: &str,
    active_ms: u64,
    output_tokens: u64,
) -> serde_json::Value {
    serde_json::json!({
        "turnId": interaction_id,
        "activeMs": active_ms,
        "toolCalls": 2,
        "inputTokens": 5,
        "outputTokens": output_tokens,
        "reasoningTokens": 0,
        "cacheReadTokens": 0,
        "cacheWriteTokens": 0,
        "providerDurationMs": active_ms,
        "toolMs": 0,
        "backgroundJobsStarted": 0,
        "backgroundJobsRunning": 0,
    })
}

/// 页里有一轮还在跑时，其他轮次的答案与读数照样齐全，且不依赖放大的尾扫窗口。
#[test]
fn running_turn_keeps_the_page_facts_without_a_wider_window() {
    let mut fixture = Fixture::new();
    let projected = fixture.append_interaction("投影已经覆盖的轮次");
    let logged = fixture.append_interaction("只在事件日志里的轮次");
    let running = fixture.append_interaction("还在跑的轮次");
    // 投影行：答案与读数都不必再看事件日志。
    fixture.seed_projection(&projected, "投影里的结论", 900);
    // 事件日志里还留着同一轮更旧的结论：投影优先，不能被它覆盖。
    fixture.append_completed(&projected, "日志里被覆盖的结论", 700);
    // 只有事件日志的那一轮：定向补帧必须把答案与读数补上。
    fixture.append_completed(&logged, "日志里的结论", 650);
    // 在途轮次：没有 turn_completed，也没有 turn_metrics，只有一路流式帧。
    fixture.mark_in_flight(&running);
    for _ in 0..8 {
        fixture.append_running_frame(&running);
    }

    let ids = [projected.as_str(), logged.as_str(), running.as_str()];
    let facts = page_facts(&fixture.root, &fixture.session_id, &ids, &settled_of(&ids));

    assert_eq!(
        facts.answers.get(&projected).map(String::as_str),
        Some("投影里的结论"),
        "投影优先，事件日志里更旧的结论不得覆盖它"
    );
    assert_eq!(
        facts.answers.get(&logged).map(String::as_str),
        Some("日志里的结论"),
        "投影覆盖不到的一轮必须由事件日志补上"
    );
    assert!(
        !facts.answers.contains_key(&running),
        "还没收口的轮次没有最终正文"
    );
    assert_eq!(
        facts.readings.get(&projected).map(|row| row.active_ms),
        Some(Some(900)),
        "投影里的读数原样上屏"
    );
    assert_eq!(
        facts.readings.get(&logged).map(|row| row.output_tokens),
        Some(11),
        "定向补帧要补上逐轮读数"
    );
    assert!(
        !facts.readings.contains_key(&running),
        "在途轮次不参与定向补帧"
    );

    /*
     * 尾扫窗口压到 0：逐轮答案与读数必须一条不少，它们只能来自按交互定向补帧，
     * 与尾扫窗口的宽度无关。这条会话本来就没有计划帧，因此计划快照照旧为空。
     */
    let no_window = page_facts_within(
        &fixture.root,
        &fixture.session_id,
        &ids,
        &settled_of(&ids),
        0,
    );
    assert!(
        no_window.plan.is_none(),
        "这条会话没有计划帧，计划快照恒为空"
    );
    assert_eq!(
        no_window.answers.get(&logged).map(String::as_str),
        Some("日志里的结论"),
        "窗口为 0 时答案仍在，说明它来自定向补帧"
    );
    assert_eq!(
        no_window.readings.get(&logged).map(|row| row.output_tokens),
        Some(11),
        "窗口为 0 时读数仍在，说明它来自定向补帧"
    );
    assert_eq!(
        no_window.answers.get(&projected).map(String::as_str),
        Some("投影里的结论")
    );
}

/// 落一帧计划更新：`planUpdate` 是 wire 帧，载荷按协议类型解析。
fn append_plan_update(fixture: &mut Fixture, interaction_id: &str, title: &str) {
    fixture.append_session_level(
        RuntimeEventKind::Other("wire_event".to_owned()),
        serde_json::json!({
            "interactionId": interaction_id,
            "kind": {
                "type": "planUpdate",
                "payload": {
                    "partId": "plan:1",
                    "title": title,
                    "steps": [{ "step": "审计现状", "status": "completed" }],
                },
            },
        }),
    );
}

/// 测试用的已收口集合：除最后一轮外都视为已收口。
///
/// 与生产同源：控制面记录里 `understood` 的才是已收口，页内最后一轮常常还在跑。
fn settled_of<'a>(ids: &[&'a str]) -> std::collections::HashSet<&'a str> {
    ids.iter()
        .copied()
        .take(ids.len().saturating_sub(1))
        .collect()
}
/// 落一条作业启动事件。
fn append_job_started(fixture: &mut Fixture, job_id: &str, kind: &str, started_at_ms: u64) {
    fixture.append_session_level(
        RuntimeEventKind::JobStarted,
        serde_json::json!({
            "jobId": job_id,
            "kind": kind,
            "owner": "fixture-owner",
            "startedAtMs": started_at_ms,
        }),
    );
}

/// 落一条作业收口事件。
fn append_job_completed(
    fixture: &mut Fixture,
    job_id: &str,
    status: &str,
    elapsed_ms: u64,
    exit_code: i32,
) {
    fixture.append_session_level(
        RuntimeEventKind::JobCompleted,
        serde_json::json!({
            "jobId": job_id,
            "status": status,
            "elapsedMs": elapsed_ms,
            "exitCode": exit_code,
        }),
    );
}

/// 垫一段远超尾窗宽度的过程帧，把此前写入的会话级事实推出任何固定尾窗。
fn pad_beyond_the_tail_window(fixture: &mut Fixture, interaction_id: &str) {
    for _ in 0..(SESSION_TAIL_MAX_FRAMES + 64) {
        fixture.append_running_frame(interaction_id);
    }
}

/// 会话级事实投影的水位：写路径把事实与水位放在同一次提交里，种子路径也必须成对写入。
fn seed_facts_watermark(fixture: &Fixture) {
    fixture
        .store
        .with_read_connection(|connection| {
            connection.execute(
                "INSERT INTO projection_state (session_id, last_projected_seq, updated_at_ms) VALUES (?1, 1, 1) ON CONFLICT(session_id) DO UPDATE SET last_projected_seq = 1",
                rusqlite::params![fixture.session_id],
            )
        })
        .expect("写入投影水位");
}

/// 落一行会话级计划快照投影。
fn seed_plan_projection(fixture: &Fixture, title: &str) {
    let steps = serde_json::json!([{ "step": "第一步", "status": "completed" }]);
    fixture
        .store
        .with_read_connection(|connection| {
            connection.execute(
                "INSERT INTO session_plan (session_id, title, steps_json, event_seq, updated_at_ms)
                 VALUES (?1, ?2, ?3, 1, 1)",
                rusqlite::params![
                    fixture.session_id,
                    title,
                    serde_json::to_string(&steps).expect("步骤序列化")
                ],
            )
        })
        .expect("写入计划投影");
    seed_facts_watermark(fixture);
}

/// 落一行会话级作业投影。
fn seed_job_projection(
    fixture: &Fixture,
    job_id: &str,
    kind: &str,
    started_at_ms: Option<u64>,
    status: Option<&str>,
) {
    fixture
        .store
        .with_read_connection(|connection| {
            connection.execute(
                "INSERT INTO session_job (
                     session_id, job_id, kind, started_at_ms, status, elapsed_ms, exit_code,
                     start_seq, completion_seq, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 4200, 0, 1, 2, 1)",
                rusqlite::params![
                    fixture.session_id,
                    job_id,
                    kind,
                    started_at_ms.map(|value| i64::try_from(value).unwrap_or(i64::MAX)),
                    status,
                ],
            )
        })
        .expect("写入作业投影");
    seed_facts_watermark(fixture);
}

/// 计划与作业由会话级事实投影给全：离尾部再远也不丢，且不再扫事件日志。
#[test]
fn session_facts_come_from_the_projection_however_far_behind_the_tail_window() {
    let mut fixture = Fixture::new();
    let projected = fixture.append_interaction("投影已经覆盖的轮次");
    fixture.seed_projection(&projected, "投影里的结论", 900);
    // 会话级事实只落在投影表里：事件日志里一条都不放，证明读路径确实没有回源。
    seed_plan_projection(&fixture, "整理历史页");
    seed_job_projection(&fixture, "job-7", "shell", Some(1_500), Some("completed"));
    pad_beyond_the_tail_window(&mut fixture, &projected);
    let tail = fixture.append_interaction("尾部轮次");
    fixture.append_completed(&tail, "尾部结论", 500);

    let ids = [projected.as_str(), tail.as_str()];
    let facts = page_facts(&fixture.root, &fixture.session_id, &ids, &settled_of(&ids));

    assert_eq!(
        facts.plan.as_ref().map(|plan| plan.title.as_str()),
        Some("整理历史页"),
        "计划快照由投影给全，不因为落在两千帧之前就整段丢失"
    );
    let job = facts
        .jobs
        .iter()
        .find(|row| row.job_id == "job-7")
        .expect("作业必须出现在会话级清单里");
    assert_eq!(job.kind, "shell", "启动态给出作业类型");
    assert_eq!(job.started_at_ms, Some(1_500), "启动态给出启动时刻");
    assert_eq!(job.status.as_deref(), Some("completed"), "终态必须取到");
    assert_eq!(job.elapsed_ms, Some(4_200), "终态给出后端实测耗时");
    assert_eq!(job.exit_code, Some(0), "终态给出退出码");
}

/// 投影里还没有这两类行时（旧库尚未补回填）按有界尾扫回源：同一作业仍合成一行。
#[test]
fn missing_session_facts_fall_back_to_the_bounded_tail_scan() {
    let mut fixture = Fixture::new();
    let projected = fixture.append_interaction("投影已经覆盖的轮次");
    fixture.seed_projection(&projected, "投影里的结论", 900);
    append_plan_update(&mut fixture, &projected, "回源的计划");
    append_job_started(&mut fixture, "job-9", "subagent", 2_500);
    append_job_completed(&mut fixture, "job-9", "timeout", 9_000, 124);

    let ids_one = [projected.as_str()];
    let facts = page_facts(
        &fixture.root,
        &fixture.session_id,
        &ids_one,
        &settled_of(&ids_one),
    );
    assert_eq!(
        facts.plan.as_ref().map(|plan| plan.title.as_str()),
        Some("回源的计划"),
        "投影缺行时计划仍要由回源给出"
    );
    let matched: Vec<_> = facts
        .jobs
        .iter()
        .filter(|row| row.job_id == "job-9")
        .collect();
    assert_eq!(matched.len(), 1, "同一作业只能出现一行");
    let job = matched[0];
    assert_eq!(job.kind, "subagent", "启动态类型由回源补上");
    assert_eq!(job.started_at_ms, Some(2_500), "启动时刻同样来自回源");
    assert_eq!(
        job.status.as_deref(),
        Some("timeout"),
        "终态与启动态合并成同一行"
    );
    assert_eq!(job.elapsed_ms, Some(9_000));
    assert_eq!(job.exit_code, Some(124));
}

/// 累计用量与累计耗时：投影落后时按事件日志补齐，追平后完全走投影。
#[test]
fn session_usage_reads_the_log_only_while_the_projection_lags() {
    let mut fixture = Fixture::new();
    let projected = fixture.append_interaction("投影已覆盖的轮次");
    let lagging = fixture.append_interaction("只在日志里的轮次");
    // 两条指标帧都落在日志里；投影只覆盖了第一条。
    fixture.append(
        RuntimeEventKind::TurnMetrics,
        &projected,
        turn_metrics_payload(&projected, 900, 11),
    );
    fixture.append(
        RuntimeEventKind::TurnMetrics,
        &lagging,
        turn_metrics_payload(&lagging, 400, 22),
    );
    fixture.seed_session_metrics(1, 900, 5, 11);
    fixture.seed_watermarks(0, 1);

    let usage = session_usage_payload(&fixture.root, &fixture.session_id);
    assert_eq!(
        usage["outputTokens"], 33,
        "落后时必须把日志里那一轮的输出补进来：{usage}"
    );
    assert_eq!(usage["inputTokens"], 10);
    assert_eq!(usage["totalTokens"], 43);
    assert_eq!(
        settled_elapsed_ms(&fixture.root, &fixture.session_id),
        Some(1_300),
        "累计墙钟同样要补上未投影的那一轮"
    );

    // 追平之后不再回源：投影里的 777 只可能来自投影本身。
    fixture.seed_session_metrics(1, 900, 777, 11);
    fixture.seed_watermarks(1, 1);
    let caught_up = session_usage_payload(&fixture.root, &fixture.session_id);
    assert_eq!(
        caught_up["inputTokens"], 777,
        "不落后时必须原样返回投影值：{caught_up}"
    );
    assert_eq!(caught_up["outputTokens"], 11);
    assert_eq!(
        settled_elapsed_ms(&fixture.root, &fixture.session_id),
        Some(900)
    );
}

/// 投影覆盖判据：全部齐了才跳过会话级尾窗，缺一轮就回落。
/// 投影覆盖判据：已收口的轮次全齐才算覆盖，在途轮次不算缺口。
///
/// 判据保守的边界只在「已收口」这一侧：少扫一次只是快一点，漏一轮是缺陷。
#[test]
fn the_page_counts_as_covered_only_when_every_settled_turn_has_text_and_readings() {
    use super::event_repair::page_covered_by_projection;

    fn settled<'a>(ids: &[&'a str]) -> std::collections::HashSet<&'a str> {
        ids.iter().copied().collect()
    }

    let mut facts = super::PageFacts::default();
    assert!(
        !page_covered_by_projection(&["i1"], &settled(&["i1"]), &facts),
        "空投影不得算覆盖"
    );
    assert!(
        !page_covered_by_projection(&[], &settled(&[]), &facts),
        "没有轮次的页不得算覆盖"
    );

    facts.answers.insert("i1".to_owned(), "答案".to_owned());
    assert!(
        !page_covered_by_projection(&["i1"], &settled(&["i1"]), &facts),
        "只有正文没有读数不得算覆盖"
    );

    facts
        .readings
        .insert("i1".to_owned(), super::TurnReadings::default());
    assert!(
        page_covered_by_projection(&["i1"], &settled(&["i1"]), &facts),
        "正文与读数齐了才算覆盖"
    );
    /*
     * 在途轮次不算缺口：它本来就还没有收口正文与读数。不这样放宽，运行中的会话每次读
     * 都要退回整段尾扫；缺失的那一轮仍由定向补帧按轮去补，那是逐轮有界读取。
     */
    assert!(
        page_covered_by_projection(&["i1", "inflight"], &settled(&["i1"]), &facts),
        "已收口轮次齐了即可覆盖，在途轮次不算缺口"
    );
    assert!(
        !page_covered_by_projection(&["i1", "i2"], &settled(&["i1", "i2"]), &facts),
        "已收口轮次里任何一轮没齐都不得算覆盖"
    );
    // 历史注入消息或空回答轮标记 finalized 后同样视为已覆盖，不再回扫日志。
    facts.finalized.insert("i2".to_owned());
    assert!(
        page_covered_by_projection(&["i1", "i2"], &settled(&["i1", "i2"]), &facts),
        "标记 finalized 的已收口轮次必须算作覆盖"
    );
}

/// 回源下界：投影水位之前的帧不得被回读，水位之后的照旧补。
///
/// 这条是目标项「回源只补水位之后」的可执行验收：同一个日志文件，给了水位就只看水位之后，
/// 不给水位才整窗扫。运行中的会话每批事件都会让投影短暂落后，靠这条把「每次固定扫一个
/// 窗口」降到「扫刚写进去的那几十帧」。
#[test]
fn the_bounded_fallback_stops_at_the_projection_watermark() {
    let mut fixture = Fixture::new();
    let interaction = fixture.append_interaction("水位之前的轮次");
    append_plan_update(&mut fixture, &interaction, "水位之前的计划");
    for _ in 0..4 {
        fixture.append_running_frame(&interaction);
    }
    let session = axon_domain::DaemonSessionId::new(fixture.session_id.clone()).expect("会话标识");
    let path = fixture.store.event_log(&session).path();

    // 给了水位：水位之前的计划读不到（它已经由投影负责）。
    let mut bounded_plan = None;
    let mut bounded_jobs = Vec::new();
    super::event_repair::collect_session_facts(&path, &mut bounded_plan, &mut bounded_jobs, 3);
    assert!(bounded_plan.is_none(), "有下界时不得回读水位之前的计划");

    // 不给水位：同一份日志必须能读到它，证明上面的空不是「日志里本来没有」。
    let mut full_plan = None;
    let mut full_jobs = Vec::new();
    super::event_repair::collect_session_facts(&path, &mut full_plan, &mut full_jobs, 0);
    assert!(
        full_plan.is_some(),
        "没有下界时同一份日志必须能读到这份计划"
    );
}

#[test]
fn backwards_tail_scan_attributes_turn_metrics_by_turn_id_without_cross_turn_shift() {
    let mut fixture = Fixture::new();
    let first = fixture.append_interaction("第一轮");
    let second = fixture.append_interaction("第二轮");
    // 生产真实顺序：每轮都是 turn_completed 在前、turn_metrics 紧随其后。
    fixture.append_completed(&first, "第一轮答复", 111);
    fixture.append_completed(&second, "第二轮答复", 222);

    let settled: std::collections::HashSet<&str> = [first.as_str(), second.as_str()].into();
    let facts = page_facts(
        &fixture.root,
        &fixture.session_id,
        &[first.as_str(), second.as_str()],
        &settled,
    );
    assert_eq!(
        facts.readings.get(&first).and_then(|r| r.active_ms),
        Some(111),
        "倒序尾扫必须把第一轮指标归属到第一轮，不得错挂给第二轮"
    );
    assert_eq!(
        facts.readings.get(&second).and_then(|r| r.active_ms),
        Some(222),
        "倒序尾扫必须准确读出最新一轮指标，不得因 current 尚未就位而丢失"
    );
}
