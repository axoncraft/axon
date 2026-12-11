//! 索引页的会话能力契约：三种会话类型都必须在同一页给出同形的 `session` 块。
//!
//! 断言的是契约本身（字段齐备、能力位取值、来源映射），不是某一次渲染的结果：
//! 前端删掉按渠道推断之后，唯一的依据就是这一块。

use std::path::PathBuf;

use axon_domain::{
    AudienceContext, AudienceKind, DaemonSessionId, DisclosurePolicy, InteractionId,
    InteractionRecord, InteractionSource, ReplyRoute, ScopeRef,
};
use axon_session::{InteractionStore as _, RuntimeStore as _, SqliteRuntimeStore};

use super::session_interactions_payload;

struct Fixture {
    root: PathBuf,
    store: SqliteRuntimeStore,
    session_id: String,
    interaction_id: String,
}

impl Fixture {
    fn new(kind: &str, channel: &str, client: Option<&str>) -> Self {
        let root = axon_test_support::test_temp_root()
            .join(format!("session-capability-{}", uuid::Uuid::new_v4()));
        let data_dir = root.join(axon_config::AXON_RUNTIME_DATA_DIR);
        std::fs::create_dir_all(&data_dir).expect("创建运行态目录");
        let store = SqliteRuntimeStore::from_root(&data_dir);
        store.initialize().expect("初始化运行态库");
        let session_id = axon_session::new_session_id().as_str().to_owned();
        store
            .create_session(
                &DaemonSessionId::new(session_id.clone()).expect("合法会话标识"),
                ".",
                1,
            )
            .expect("登记会话行");
        // 会话类型与最近模型事实：生产链路由各自的登记入口写入，这里直接落列。
        store
            .with_read_connection(|connection| {
                connection.execute(
                    "UPDATE sessions SET kind=?2, title=?3, provider=?4, model=?5, model_name=?6 \
                     WHERE session_id=?1",
                    rusqlite::params![
                        session_id,
                        kind,
                        "目标执行：补完整交互索引",
                        "fixture-provider",
                        "fixture-model",
                        "fixture-alias",
                    ],
                )
            })
            .expect("写入会话事实");
        let interaction_id = format!("interaction-{}", uuid::Uuid::new_v4());
        let mut source =
            InteractionSource::new(channel, format!("msg-{}", uuid::Uuid::new_v4())).expect("来源");
        if let Some(client) = client {
            source = source.with_client(client).expect("客户端");
        }
        let record = InteractionRecord::new(
            DaemonSessionId::new(session_id.clone()).expect("合法会话标识"),
            InteractionId::new(interaction_id.clone()).expect("合法交互标识"),
            source,
            ScopeRef::workspace(format!("ws-{}", uuid::Uuid::new_v4())).expect("作用域"),
            AudienceContext::new(AudienceKind::Private, DisclosurePolicy::PrivateOnly),
            ReplyRoute::new(channel, "terminal-fixture").expect("回复路由"),
            "把交互索引补成同形",
            7,
        )
        .expect("交互记录");
        store.append(&record).expect("交互入库");
        Self {
            root,
            store,
            session_id,
            interaction_id,
        }
    }

    fn payload(&self) -> serde_json::Value {
        session_interactions_payload(&self.root, &self.session_id, 10, None, false)
            .expect("索引载荷")
    }
}

#[test]
fn primary_session_capability_block_is_writable_and_answerable() {
    let fixture = Fixture::new("primary", "desktop", None);
    let payload = fixture.payload();
    let session = &payload["session"];
    assert_eq!(session["kind"], "primary");
    assert_eq!(session["origin"], "human");
    assert_eq!(session["writable"], true);
    assert_eq!(session["canAnswerQuestions"], true);
    assert_eq!(session["canInterrupt"], true, "主会话可被中断");
    assert_eq!(session["provider"], "fixture-provider");
    assert_eq!(session["model"], "fixture-model");
    assert_eq!(session["modelName"], "fixture-alias");
    assert_eq!(session["interactionCount"], 1);
    assert_eq!(session["latestInteractionId"], fixture.interaction_id);
}

#[test]
fn goal_session_capability_block_is_read_only() {
    let fixture = Fixture::new("goal", "agent", Some("goal"));
    let session = &fixture.payload()["session"];
    assert_eq!(session["kind"], "goal");
    assert_eq!(session["origin"], "goal");
    assert_eq!(session["writable"], false);
    assert_eq!(session["canAnswerQuestions"], false);
    assert_eq!(session["interactionCount"], 1);
}

#[test]
fn subagent_session_capability_block_allows_continuation() {
    let fixture = Fixture::new("subagent", "agent", None);
    let session = &fixture.payload()["session"];
    assert_eq!(session["kind"], "subagent");
    assert_eq!(session["origin"], "subagent");
    // 子代理会话可以续聊，但没有独立中断入口与问答端口。
    assert_eq!(session["writable"], true);
    assert_eq!(
        session["canInterrupt"], false,
        "子会话没有独立中断入口，必须如实给 false"
    );
    assert_eq!(session["canAnswerQuestions"], false);
}

#[test]
fn cron_session_capability_block_allows_continuation() {
    let fixture = Fixture::new("cron", "cron", Some("cron"));
    let session = &fixture.payload()["session"];
    assert_eq!(session["kind"], "cron");
    assert_eq!(session["writable"], true);
    // cron 轮与主会话轮同一条主 turn 管道、同一份取消令牌注册表，会话级中断因此可达。
    assert_eq!(
        session["canInterrupt"], true,
        "cron 轮由主 turn 调度器驱动，必须允许用户停止本次运行"
    );
    assert_eq!(session["canAnswerQuestions"], false);
}

#[test]
fn capability_block_contract_keeps_every_field() {
    let fixture = Fixture::new("primary", "desktop", None);
    let session = fixture.payload()["session"].clone();
    let object = session.as_object().expect("session 必须是对象");
    let mut fields: Vec<&str> = object.keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        vec![
            "canAnswerQuestions",
            "canInterrupt",
            "interactionCount",
            "kind",
            "latestInteractionId",
            "model",
            "modelName",
            "origin",
            "provider",
            "writable",
        ]
    );
}

#[test]
fn missing_session_row_yields_null_block_and_keeps_index_readable() {
    let fixture = Fixture::new("primary", "desktop", None);
    let orphan = axon_session::new_session_id().as_str().to_owned();
    let payload = session_interactions_payload(&fixture.root, &orphan, 10, None, false)
        .expect("未登记会话的索引页仍必须可读");
    assert!(payload["session"].is_null());
    assert_eq!(payload["interactions"].as_array().map(Vec::len), Some(0));
    let _ = &fixture.store;
}

/// 写一条 durable 的 `planUpdate` wire 帧。
fn append_plan_update(
    fixture: &Fixture,
    writer: &mut axon_eventlog::EventLogWriter,
    sequence: u64,
    steps: serde_json::Value,
) {
    let record = axon_eventlog::RuntimeEventRecord::new(
        sequence,
        1_000 + sequence,
        axon_eventlog::RuntimeEventKind::Other("wire_event".to_owned()),
        serde_json::json!({
            "interactionId": fixture.interaction_id,
            "kind": {
                "type": "planUpdate",
                "payload": { "partId": "plan:1", "title": "整理文档", "steps": steps },
            },
        }),
    )
    .with_interaction(fixture.interaction_id.clone());
    writer.append_batch(&[record]).expect("写入计划事件");
}

#[test]
fn index_carries_the_latest_plan_snapshot() {
    let fixture = Fixture::new("primary", "desktop", None);
    let session = DaemonSessionId::new(fixture.session_id.clone()).expect("合法会话标识");
    let mut writer = fixture
        .store
        .event_log(&session)
        .writer()
        .expect("事件日志写入");
    append_plan_update(
        &fixture,
        &mut writer,
        0,
        serde_json::json!([{ "step": "审计现状", "status": "completed" }]),
    );
    append_plan_update(
        &fixture,
        &mut writer,
        1,
        serde_json::json!([
            { "step": "审计现状", "status": "completed" },
            { "step": "改写章节", "status": "in_progress" },
            { "step": "补齐索引", "status": "pending" },
        ]),
    );

    let plan = &fixture.payload()["sessionPlan"];
    assert_eq!(plan["title"], "整理文档");
    assert_eq!(
        plan["steps"].as_array().map(Vec::len),
        Some(3),
        "取最近一次更新，不是最早那条"
    );
    assert_eq!(plan["steps"][1]["status"], "in_progress");
}

#[test]
fn plan_snapshot_truncates_steps_to_keep_the_index_small() {
    let fixture = Fixture::new("primary", "desktop", None);
    let session = DaemonSessionId::new(fixture.session_id.clone()).expect("合法会话标识");
    let mut writer = fixture
        .store
        .event_log(&session)
        .writer()
        .expect("事件日志写入");
    let steps: Vec<serde_json::Value> = (0..70)
        .map(|index| serde_json::json!({ "step": format!("第 {index} 步"), "status": "pending" }))
        .collect();
    append_plan_update(&fixture, &mut writer, 0, serde_json::json!(steps));

    let plan = &fixture.payload()["sessionPlan"];
    assert_eq!(
        plan["steps"].as_array().map(Vec::len),
        Some(64),
        "步骤数按上限截断，索引载荷不随计划失控"
    );
}

#[test]
fn plan_snapshot_is_null_when_the_window_has_none() {
    let fixture = Fixture::new("primary", "desktop", None);
    assert!(
        fixture.payload()["sessionPlan"].is_null(),
        "窗口里没有计划帧时如实给 null，界面据此不画计划坞"
    );
}

#[test]
fn brief_page_leaves_the_plan_snapshot_out() {
    let fixture = Fixture::new("primary", "desktop", None);
    let session = DaemonSessionId::new(fixture.session_id.clone()).expect("合法会话标识");
    let mut writer = fixture
        .store
        .event_log(&session)
        .writer()
        .expect("事件日志写入");
    append_plan_update(
        &fixture,
        &mut writer,
        0,
        serde_json::json!([{ "step": "审计现状", "status": "completed" }]),
    );

    let brief = session_interactions_payload(&fixture.root, &fixture.session_id, 1, None, true)
        .expect("翻页档载荷");
    assert!(
        brief.get("sessionPlan").is_none(),
        "翻页档不带计划快照：更早那一页的计划不能覆盖当前计划"
    );
}

/// 首页缓存：水位不动时整页复用，水位前进后立即换成新事实。
///
/// 断言的是缓存契约本身：不重复组装，且绝不发旧页；而不是某次缓存的实现细节。
#[test]
fn index_page_is_cached_until_the_event_watermark_advances() {
    let fixture = Fixture::new("primary", "desktop", None);
    fixture.seed_turn_answer("第一版结论");
    assert_eq!(
        fixture.payload()["interactions"][0]["answerText"],
        "第一版结论"
    );

    // 越过事件面改写同一行的答案：水位不动，因此必须命中缓存、仍是第一版。
    fixture.update_turn_answer("第二版结论");
    assert_eq!(
        fixture.payload()["interactions"][0]["answerText"],
        "第一版结论",
        "事件水位未变时必须命中缓存，不重新组装"
    );

    // 水位前进一格：缓存键变化，重新组装后读到的是新事实。
    fixture.advance_event_watermark();
    assert_eq!(
        fixture.payload()["interactions"][0]["answerText"],
        "第二版结论",
        "水位前进后必须重建，不能继续发旧页"
    );
}

/// 运行中追加的消息：注入成功之后不占一格历史。
///
/// 服务端必须先为它落一条 durable Interaction（进程崩了也不丢），再去注入活跃回合的安全
/// 边界；注入成功后那句话的正文与过程都写在父回合里，这一行再也没有自己的回答、工具行与
/// 读数。若仍然把它列成一轮，正文末尾就会把同一句话再画一遍。
#[test]
fn injected_steer_interaction_does_not_take_a_history_slot() {
    let fixture = Fixture::new("primary", "desktop", None);
    fixture.seed_turn_answer("父回合的结论");
    let injected = fixture.append_steered_away("路由信息在oms数据库", 8);

    let payload = fixture.payload();
    let listed: Vec<&str> = payload["interactions"]
        .as_array()
        .expect("索引页数组")
        .iter()
        .filter_map(|row| row["interactionId"].as_str())
        .collect();
    assert_eq!(
        listed,
        vec![fixture.interaction_id.as_str()],
        "注入轮不占历史位：真正跑过的那一轮仍在"
    );
    assert!(!listed.contains(&injected.as_str()));
}

#[test]
fn pagination_overfetches_past_injected_steers_and_reports_authoritative_cursor() {
    let fixture = Fixture::new("primary", "desktop", None);
    fixture.seed_turn_answer("第 1 轮结论");
    let injected_mid = fixture.append_steered_away("中间注入 1", 10);
    let injected_mid_2 = fixture.append_steered_away("中间注入 2", 11);
    let newest_id = fixture.append_visible_turn("最新一问", "最新结论", 12);

    // 请求 limit=1：跳过中间两条注入记录后仍必须报告 hasMore=true 并指向可见记录或游标
    let page1 = session_interactions_payload(&fixture.root, &fixture.session_id, 1, None, false)
        .expect("首页分页");
    assert_eq!(page1["hasMore"], true);
    let p1_items = page1["interactions"].as_array().expect("首页数组");
    assert_eq!(p1_items.len(), 1);
    assert_eq!(p1_items[0]["interactionId"], newest_id);

    let cursor_ms = page1["nextCursor"]["receivedAtMs"]
        .as_u64()
        .expect("游标时间");
    let cursor_id = page1["nextCursor"]["interactionId"]
        .as_str()
        .expect("游标标识");
    let cursor = axon_session::InteractionCursor {
        received_at_ms: cursor_ms,
        interaction_id: cursor_id.to_owned(),
    };
    let page2 =
        session_interactions_payload(&fixture.root, &fixture.session_id, 1, Some(&cursor), true)
            .expect("第二页分页");
    assert_eq!(page2["hasMore"], false);
    assert!(page2["nextCursor"].is_null());
    let p2_items = page2["interactions"].as_array().expect("第二页数组");
    assert_eq!(p2_items.len(), 1);
    assert_eq!(p2_items[0]["interactionId"], fixture.interaction_id);
    assert!(
        !p2_items
            .iter()
            .any(|item| item["interactionId"] == injected_mid)
    );
    assert!(
        !p2_items
            .iter()
            .any(|item| item["interactionId"] == injected_mid_2)
    );
}

#[test]
fn include_latest_tail_inlines_newest_turn_tail_page_on_first_page() {
    use axon_session::ports::EventLogStore as _;

    let fixture = Fixture::new("primary", "desktop", Some("desktop"));
    fixture.seed_turn_answer("最终答复");
    let host = fixture
        .store
        .claim_host(
            &axon_domain::RuntimeHostId::new("inline-tail-host").expect("合法宿主标识"),
            1,
            None,
            1,
            60_000,
        )
        .expect("宿主租约");
    let session_id = DaemonSessionId::new(fixture.session_id.clone()).expect("合法会话标识");
    let interaction_id = InteractionId::new(fixture.interaction_id.clone()).expect("合法交互标识");
    fixture
        .store
        .append_attributed_events(
            &session_id,
            &host,
            &interaction_id,
            &[
                (
                    "wire_event".to_owned(),
                    r#"{"type":"contentDelta","content":"你好"}"#.to_owned(),
                ),
                (
                    "turn_completed".to_owned(),
                    r#"{"answer":"最终答复"}"#.to_owned(),
                ),
            ],
            10,
        )
        .expect("写入交互事件");

    let without_inline_bytes = super::session_interactions_json_bytes(
        &fixture.root,
        &fixture.session_id,
        20,
        None,
        false,
        false,
    )
    .expect("不含内联");
    let without_inline: serde_json::Value =
        serde_json::from_slice(&without_inline_bytes).expect("解析无内联响应");
    assert!(
        without_inline.get("latestTailPage").is_none(),
        "未带 include_latest_tail 时保持原载荷不变"
    );

    let with_inline_bytes = super::session_interactions_json_bytes(
        &fixture.root,
        &fixture.session_id,
        20,
        None,
        false,
        true,
    )
    .expect("开启内联尾页");
    let with_inline: serde_json::Value =
        serde_json::from_slice(&with_inline_bytes).expect("解析含内联响应");
    let tail = with_inline
        .get("latestTailPage")
        .expect("首页带 include_latest_tail=1 时应内联最新轮尾页");
    assert_eq!(tail["interactionId"], fixture.interaction_id);
    assert_eq!(tail["hasEarlier"], false);
    let events = tail["events"].as_array().expect("事件数组");
    assert_eq!(events.len(), 2);
}

impl Fixture {
    /// 写入一条逐轮事实行：索引页的答案来自 `turn_activity` 投影。
    fn seed_turn_answer(&self, answer: &str) {
        self.store
            .with_read_connection(|connection| {
                connection.execute(
                    "INSERT INTO turn_activity (
                         session_id, interaction_id, received_at_ms, answer_text, tool_names_json,
                         metrics_json, updated_at_ms
                     ) VALUES (?1, ?2, 1, ?3, NULL, NULL, 1)
                     ON CONFLICT(session_id, interaction_id) DO UPDATE SET answer_text=?3",
                    rusqlite::params![self.session_id, self.interaction_id, answer],
                )
            })
            .expect("写入逐轮事实");
    }

    /// 越过事件面改写答案：不推进水位，用来证明缓存确实被复用。
    fn update_turn_answer(&self, answer: &str) {
        self.seed_turn_answer(answer);
    }

    /// 落一条「注入成功但从未自己跑过」的入站行，返回它的标识。
    ///
    /// 复刻服务端的真实顺序：先 durable 入库，再写注入成功的终态；整个过程不产生任何
    /// 属于它自己的事件，因此不会长出 `turn_activity` 投影行。
    fn append_steered_away(&self, content: &str, received_at_ms: u64) -> String {
        let interaction_id = format!("injected-{}", uuid::Uuid::new_v4());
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
        self.store
            .with_read_connection(|connection| {
                connection.execute(
                    "UPDATE inbox SET terminal_kind='understood' WHERE interaction_id=?1",
                    [&interaction_id],
                )
            })
            .expect("写入注入成功终态");
        interaction_id
    }

    /// 落一条带回复正文的真实可见历史轮，返回它的标识。
    fn append_visible_turn(&self, content: &str, answer: &str, received_at_ms: u64) -> String {
        let interaction_id = format!("visible-{}", uuid::Uuid::new_v4());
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
        self.store
            .with_read_connection(|connection| {
                connection.execute(
                    "UPDATE inbox SET terminal_kind='understood' WHERE interaction_id=?1",
                    [&interaction_id],
                )?;
                connection.execute(
                    "INSERT INTO turn_activity (
                         session_id, interaction_id, received_at_ms, answer_text, tool_names_json,
                         metrics_json, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, NULL, NULL, 1)",
                    rusqlite::params![
                        self.session_id,
                        interaction_id,
                        i64::try_from(received_at_ms).expect("毫秒时间戳"),
                        answer,
                    ],
                )
            })
            .expect("写入可见轮次");
        interaction_id
    }

    /// 推进事件水位一格：缓存键随之变化。
    fn advance_event_watermark(&self) {
        self.store
            .with_read_connection(|connection| {
                connection.execute(
                    "UPDATE sessions SET last_event_sequence = last_event_sequence + 1 \
                     WHERE session_id = ?1",
                    [&self.session_id],
                )
            })
            .expect("推进事件水位");
    }
}
