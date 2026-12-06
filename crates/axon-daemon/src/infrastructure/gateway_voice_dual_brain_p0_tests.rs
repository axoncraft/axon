//! P0-6 与 P0-12 语音双脑回归测试。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use axon_domain::{
    AudienceContext, AudienceKind, DaemonSessionId, DisclosurePolicy, InteractionRecord,
    InteractionSource, InteractionStatus, ReplyRoute, ScopeRef,
};
use axon_session::SqliteRuntimeStore;
use axon_session::ports::{DispatchTerminalKind, InteractionQueryStore, InteractionStore};

use super::super::gateway_voice_handoffs::SafeAnnouncement;
use super::super::gateway_voice_metrics::VoiceMetrics;
use super::super::gateway_voice_turn::TurnPhase;
use super::super::gateway_voice_turn_stream::TurnSignal;
use super::{DualBrainSession, HandoffEvent};

#[test]
fn handoff_failed_and_interrupted_events_update_registry_and_announcer() {
    let mut dual = DualBrainSession::new();
    let _ = dual
        .bind_session("01J8XQ7K3M4N5P6Q7R8S9T0V1W")
        .expect("绑定主会话标识");
    let stop_fail = Arc::new(AtomicBool::new(false));
    let stop_int = Arc::new(AtomicBool::new(false));
    dual.handoffs.register(
        "iid-fail".to_owned(),
        "跑全量单测".to_owned(),
        Arc::clone(&stop_fail),
        Instant::now(),
    );
    dual.handoffs.register(
        "iid-int".to_owned(),
        "分析运行日志".to_owned(),
        Arc::clone(&stop_int),
        Instant::now(),
    );

    dual.handle_handoff_event(
        HandoffEvent {
            interaction_id: "iid-fail".to_owned(),
            signal: TurnSignal::Failed {
                epoch: 1,
                reason: Some("构建失败".to_owned()),
            },
        },
        Instant::now(),
        &VoiceMetrics::default(),
    );
    assert!(stop_fail.load(Ordering::Relaxed));
    let announced = dual
        .announcer
        .pop_if_ready(TurnPhase::Listening, false, false)
        .expect("失败委派必须进入安全插话队列");
    let SafeAnnouncement::Failed {
        instruction,
        reason,
        ..
    } = announced.clone()
    else {
        panic!("预期 SafeAnnouncement::Failed 公告");
    };
    assert_eq!(instruction, "跑全量单测");
    assert_eq!(reason, "构建失败");
    assert!(announced.into_prompt_text().contains("构建失败"));

    dual.handle_handoff_event(
        HandoffEvent {
            interaction_id: "iid-int".to_owned(),
            signal: TurnSignal::Interrupted { epoch: 1 },
        },
        Instant::now(),
        &VoiceMetrics::default(),
    );
    assert!(
        stop_int.load(Ordering::Relaxed),
        "Interrupted 必须中止事件订阅循环"
    );
    assert!(
        dual.announcer
            .pop_if_ready(TurnPhase::Listening, false, false)
            .is_none(),
        "被打断委派不注入失败播报"
    );
}

#[test]
fn progress_sentences_queue_without_interrupting_and_rate_limit_drops_are_counted() {
    use std::time::Duration;

    let metrics = VoiceMetrics::default();
    let mut dual = DualBrainSession::new();
    let _ = dual
        .bind_session("01J8XQ7K3M4N5P6Q7R8S9T0V1W")
        .expect("绑定主会话标识");
    let stop = Arc::new(AtomicBool::new(false));
    let t0 = Instant::now();
    dual.handoffs
        .register("iid-progress".to_owned(), "查天气".to_owned(), stop, t0);

    dual.handle_handoff_event(
        HandoffEvent {
            interaction_id: "iid-progress".to_owned(),
            signal: TurnSignal::Delta {
                epoch: 1,
                text: "我看看高德天气的接口怎么调。".to_owned(),
            },
        },
        t0,
        &metrics,
    );
    assert!(
        dual.announcer
            .pop_if_ready(TurnPhase::Speaking, false, true)
            .is_none(),
        "正在播报或前脑忙碌时不得打断当前段落"
    );
    assert!(
        dual.announcer
            .pop_if_ready(TurnPhase::Listening, true, false)
            .is_none(),
        "用户正在说话时不得插播"
    );

    dual.handle_handoff_event(
        HandoffEvent {
            interaction_id: "iid-progress".to_owned(),
            signal: TurnSignal::Delta {
                epoch: 1,
                text: "看下天气，我调用高德和 Open-Meteo 两个源交叉核对。".to_owned(),
            },
        },
        t0 + Duration::from_secs(1),
        &metrics,
    );
    assert_eq!(metrics.snapshot()["announceDropped"], 1);

    let first = dual
        .announcer
        .pop_if_ready(TurnPhase::Listening, false, false)
        .expect("安静后应按到达顺序播报过程句");
    assert_eq!(
        first,
        SafeAnnouncement::Progress {
            text: "我看看高德天气的接口怎么调。".to_owned()
        }
    );

    for index in 0..4 {
        dual.handle_handoff_event(
            HandoffEvent {
                interaction_id: "iid-progress".to_owned(),
                signal: TurnSignal::Delta {
                    epoch: 1,
                    text: format!("进度句{index}。"),
                },
            },
            t0 + Duration::from_secs(2 + index * 2),
            &metrics,
        );
    }
    dual.handle_handoff_event(
        HandoffEvent {
            interaction_id: "iid-progress".to_owned(),
            signal: TurnSignal::Delta {
                epoch: 1,
                text: "第六条应当被同轮上限丢弃。".to_owned(),
            },
        },
        t0 + Duration::from_secs(10),
        &metrics,
    );
    assert_eq!(metrics.snapshot()["announceDropped"], 2);

    for _ in 0..4 {
        assert!(matches!(
            dual.announcer
                .pop_if_ready(TurnPhase::Listening, false, false),
            Some(SafeAnnouncement::Progress { .. })
        ));
    }
    assert!(
        dual.announcer
            .pop_if_ready(TurnPhase::Listening, false, false)
            .is_none()
    );
}

#[test]
fn voice_front_interaction_is_unclaimable_until_settled() {
    let dir = tempfile::tempdir().expect("创建临时目录");
    let store = SqliteRuntimeStore::new(dir.path().join("control.sqlite3"));
    let sid = DaemonSessionId::new("01J8XQ7K3M4N5P6Q7R8S9T0V1W".to_owned()).expect("sid");
    let iid = axon_session::new_interaction_id();
    let scope = ScopeRef::workspace("ws-p0-6".to_owned()).expect("scope");
    let source = InteractionSource::new("desktop", format!("voice-front:{}", iid.as_str()))
        .and_then(|src| src.with_client("voice"))
        .expect("source");
    let route = ReplyRoute::new("desktop", "desktop").expect("route");
    let record = InteractionRecord::new(
        sid,
        iid.clone(),
        source,
        scope,
        AudienceContext::new(AudienceKind::Private, DisclosurePolicy::PrivateOnly),
        route,
        "今天天气如何".to_owned(),
        1_000,
    )
    .expect("record");

    let receipt = store.append(&record).expect("写入 Received 交互");
    assert!(receipt.inserted);

    let claimed = store
        .claim_processing(10, 2_000, 60_000)
        .expect("claim 查询");
    assert!(
        claimed.is_empty(),
        "voice-front 前脑轻气泡即使在流式生成中保持 Received，主 Turn 调度器也绝不可抢占领取"
    );
    let stored = store
        .get_interaction(&iid)
        .expect("查询交互")
        .expect("交互存在");
    assert_eq!(stored.status, InteractionStatus::Received);

    store
        .settle_dispatch(&iid, DispatchTerminalKind::Understood, 3_000)
        .expect("定稿结算为 Understood");
    let settled = store
        .get_interaction(&iid)
        .expect("查询已结算交互")
        .expect("交互存在");
    assert_eq!(settled.status, InteractionStatus::Understood);
}

#[test]
fn stale_user_speaking_expires_and_answered_question_is_detected() {
    use std::time::Duration;

    let mut dual = DualBrainSession::new();
    let _ = dual.bind_session("01J8XQ7K3M4N5P6Q7R8S9T0V1W").unwrap();
    let t0 = Instant::now();
    dual.observe_worker_text(r#"{"type":"partial","text":"你好"}"#);
    assert!(dual.user_speaking_now(t0));
    assert!(!dual.user_speaking_now(t0 + Duration::from_secs(5)));

    let stop = Arc::new(AtomicBool::new(false));
    dual.handoffs
        .register("iid-q".to_owned(), "确认配置".to_owned(), stop, t0);
    dual.handoffs
        .mark_waiting_question("iid-q", "call-q1".to_owned(), "是否覆盖".to_owned());
    assert!(dual.handoffs.is_question_pending("call-q1"));
    assert!(
        dual.handoffs
            .mark_completed("iid-q", "已确认并执行".to_owned())
            .is_some()
    );
    assert!(!dual.handoffs.is_question_pending("call-q1"));
}
