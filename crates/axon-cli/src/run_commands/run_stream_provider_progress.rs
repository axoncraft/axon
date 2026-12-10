//! Provider turn 的实时观察、文本批处理与权威收口投影。
#[path = "run_stream_backpressure.rs"]
mod run_stream_backpressure;

use std::path::Path;
use std::sync::{Arc, Mutex, mpsc::sync_channel};

use axon_agent_runtime::RunCancelToken;
use axon_protocol::wire::WireEventKind;
use axon_session_runtime::{
    ProviderTurnRequest, SubagentSessionSinkFactory, TurnEventSink, TurnPerformanceRecorder,
    TurnPerformanceStage,
};

use self::run_stream_backpressure::{StreamFrameCounters, StreamFrameSender};
use super::run_progress::RunProgressWireEvent;
use super::run_steer::RunSteerInbox;
use super::run_stream_event_batch::{channel_capacity, run_event_batch_worker};
use super::{CliRunResult, RunAgentIdentity, RunCommand, RunProgressOptions, RunStartupSnapshot};

const LIVE_PROJECTION_FAILURE_EXIT_CODE: u8 = 1;
const LIVE_PROJECTION_FAILURE_PREFIX: &str = "Daemon 实时事件持久化失败";
const LIVE_PROJECTION_WORKER_PANIC: &str = "Daemon 实时投影批处理 worker 异常退出";
/// 父 run 收口后子代理事件的通道状态原因。
///
/// 子代理的生命周期可以长于父 run：父 run 收口时发送端被摘除，此后每条尾随事件
/// 都会命中这个原因。它只表示父会话视图不再接收；事件不丢，由作业通道与子代理
/// 自己的会话流继续呈报。
pub(super) const PARENT_RUN_CLOSED_REASON: &str = "父 run 已收口，子代理事件转由作业通道呈报";

/// 执行 Provider turn，并把实时事件交给有界批处理 worker。
pub(super) fn run_with_progress(
    config_path: &Path,
    request: &ProviderTurnRequest,
    command: &RunCommand,
    startup_snapshot: Option<Arc<RunStartupSnapshot>>,
    sink: Option<&dyn TurnEventSink>,
    steer_inbox: RunSteerInbox,
    agent_identity: RunAgentIdentity,
    cancel_token: RunCancelToken,
    user_question_port: Option<std::sync::Arc<dyn axon_agent_runtime::UserQuestionPort>>,
) -> CliRunResult {
    let performance = sink.and_then(TurnEventSink::performance_recorder);
    let observed_performance = performance.clone();
    if let Some(sink) = sink {
        let (sender, receiver) = sync_channel(channel_capacity());
        let (run_result, projection_result) = std::thread::scope(|scope| {
            let worker = scope.spawn(|| run_event_batch_worker(receiver, sink));
            let counters = Arc::new(StreamFrameCounters::default());
            // 帧通道的发送侧统一走非阻塞策略：正文增量满时合并或丢弃，终态与工具边界帧
            // 保送，落盘变慢不再反压共享的 Provider runtime。
            let frames = Arc::new(StreamFrameSender::new(
                sender.clone(),
                Arc::clone(&counters),
            ));
            let run_result;
            {
                /*
                 * 通道断开后每一帧的发送都会失败。逐帧记 WARNING 会把日志刷爆（现场一轮
                 * 1169 条），把真正的首因淹掉；这里只记第一帧，后续按丢弃计数。
                 */
                let mut channel_broken = false;
                let mut dropped_frames = 0_u64;
                let mut observe = |event: RunProgressWireEvent| {
                    if let Some(performance) = &observed_performance
                        && first_visible_wire_event(&event.event.kind)
                    {
                        performance.record(TurnPerformanceStage::ProviderFirstDeltaParsed);
                    }
                    if let Err(error) = frames.send(event.event) {
                        dropped_frames = dropped_frames.saturating_add(1);
                        if !channel_broken {
                            channel_broken = true;
                            axon_logger::warning(&format!(
                                "Daemon 实时投影批处理通道已断开: {error}；后续帧将全部丢弃，收口时汇总"
                            ));
                        }
                    }
                };
                // 子代理进度总线闭包持有的发送端会随后台作业的终端保留窗（5 分钟）
                // 存活，令事件 worker 的 Disconnected 迟迟不到、runner 被迫等满保留窗。
                // 改为可摘取发送端：父 run 收口时立即摘除，尾随事件转由作业通道呈报。
                let bus_sender_cell: Arc<Mutex<Option<Arc<StreamFrameSender>>>> =
                    Arc::new(Mutex::new(Some(Arc::clone(&frames))));
                let bus_cell_for_closure = Arc::clone(&bus_sender_cell);
                let subagent_event_bus: Option<super::run_progress::RunProgressEventBus> =
                    Some(Arc::new(move |event| {
                        let frames = bus_cell_for_closure
                            .lock()
                            .expect("子代理进度总线锁")
                            .clone();
                        match frames {
                            Some(frames) => frames.send(event.event),
                            None => Err(PARENT_RUN_CLOSED_REASON.to_owned()),
                        }
                    }));
                // 问答事件与子代理进度共用同一条实时通道：进程级问答宿主按车道身份把
                // 事件投进这里，run 收口时与子代理总线一起摘除发送端。
                let question_registration = question_event_registration(request, &frames);
                run_result = super::run_run_with_progress(
                    command,
                    Some(config_path),
                    Some(Path::new(&request.cwd)),
                    provider_progress_options(
                        request,
                        &mut observe,
                        subagent_event_bus,
                        sink.subagent_session_sinks(),
                        startup_snapshot,
                        steer_inbox,
                        agent_identity,
                        performance,
                        cancel_token.clone(),
                        user_question_port.clone(),
                    ),
                );
                // 父 run 已收口：摘除总线发送端，事件通道随即断开，worker 排空后立即退出。
                bus_sender_cell.lock().expect("子代理进度总线锁").take();
                drop(question_registration);
                /*
                 * 丢弃帧必须可观测：通道断开后投影不再前进，历史页会回落到事件日志补帧，
                 * 因此这一轮的正确性仍以事件日志为准，但滞后量要留在日志里。
                 */
                if dropped_frames > 0 {
                    axon_logger::warning(&format!(
                        "实时投影通道本轮共丢弃 {dropped_frames} 帧，投影将滞后到下一次回源补帧"
                    ));
                }
            }
            if let Err(error) = frames.finish() {
                axon_logger::debug(&format!("流式帧通道收口补发失败: {error}"));
            }
            // 收口一次性输出发送侧计数：正常路径没有溢出与合并，不会打扰日志。
            counters.report(&request.session_id);
            // 摘掉最后一处发送端，事件 worker 才能看到 Disconnected 并在排空后退出。
            drop(frames);
            drop(sender);
            let projection_result = worker
                .join()
                .unwrap_or_else(|_| Err(LIVE_PROJECTION_WORKER_PANIC.to_owned()));
            axon_logger::debug(&format!(
                "事件批处理 worker join 完成: session={}",
                request.session_id
            ));
            (run_result, projection_result)
        });
        apply_projection_result(run_result, projection_result)
    } else {
        let mut observe = |_event: RunProgressWireEvent| {};
        super::run_run_with_progress(
            command,
            Some(config_path),
            Some(Path::new(&request.cwd)),
            provider_progress_options(
                request,
                &mut observe,
                None,
                sink.and_then(TurnEventSink::subagent_session_sinks),
                startup_snapshot,
                steer_inbox,
                agent_identity,
                performance,
                cancel_token,
                user_question_port.clone(),
            ),
        )
    }
}

fn apply_projection_result(
    mut run_result: CliRunResult,
    projection_result: Result<(), String>,
) -> CliRunResult {
    let Err(error) = projection_result else {
        return run_result;
    };
    let detail = format!("{LIVE_PROJECTION_FAILURE_PREFIX}: {error}");
    axon_logger::warning(&detail);
    if !run_result.stderr.is_empty() {
        run_result.stderr.push('\n');
    }
    run_result.stderr.push_str(&detail);
    if run_result.exit_code == 0 {
        run_result.exit_code = LIVE_PROJECTION_FAILURE_EXIT_CODE;
    }
    run_result
}

fn provider_progress_options<'a>(
    request: &ProviderTurnRequest,
    progress: &'a mut dyn FnMut(RunProgressWireEvent),
    subagent_event_bus: Option<super::run_progress::RunProgressEventBus>,
    subagent_session_sinks: Option<Arc<dyn SubagentSessionSinkFactory>>,
    startup_snapshot: Option<Arc<RunStartupSnapshot>>,
    steer_inbox: RunSteerInbox,
    agent_identity: RunAgentIdentity,
    performance: Option<Arc<dyn TurnPerformanceRecorder>>,
    cancel_token: RunCancelToken,
    user_question_port: Option<std::sync::Arc<dyn axon_agent_runtime::UserQuestionPort>>,
) -> RunProgressOptions<'a> {
    let client_channel = client_channel_of(request.transport_context.as_ref());
    // 本轮来源由服务端写入的 action 与 transport 共同决定；这里只做一次判定，
    // 装载、记账与投影都认这一个值。
    let turn_origin = axon_session_runtime::TurnOrigin::from_action(
        &request.action_kind,
        request.transport_context.as_ref(),
    );
    RunProgressOptions {
        client_channel,
        progress: Some(progress),
        subagent_event_bus,
        subagent_session_sinks,
        startup_snapshot,
        steer_inbox: Some(steer_inbox),
        quoted_message: request.quoted_message.clone(),
        transport_context: request.transport_context.clone(),
        external_stop_control: true,
        agent_identity,
        performance,
        // 网关中断与文件式 stop 控制共用同一个取消令牌：
        // 两者都只是把它置位，收口路径完全一致。
        cancel_token: Some(cancel_token),
        user_question_port,
        turn_origin,
        // 目标执行与用户轮一样，输入事实在入队时就已经落进 inbox：Daemon 启动目标时
        // 提交的那条 Interaction 就是本轮的入站事实，运行侧不再补写第二条。
        turn_input: super::run_turn_spec::TurnInput::Submitted,
    }
}

pub(super) fn first_visible_wire_event(kind: &WireEventKind) -> bool {
    match kind {
        WireEventKind::AssistantMessage(message) => message.delta && !message.content.is_empty(),
        WireEventKind::ReasoningDelta(reasoning) => !reasoning.delta.is_empty(),
        WireEventKind::ToolCall(call) => {
            !call.tool_name.is_empty()
                || call
                    .arguments_summary
                    .as_deref()
                    .is_some_and(|summary| !summary.is_empty())
        }
        _ => false,
    }
}

/// 本轮入口渠道的 transport 键：客户端优先、没有客户端退回来源渠道。
const ORIGIN_CHANNEL_KEY: &str = "originChannel";
/// 只给 User-Agent 用的入口渠道：外部事件在这里标成 webhook，具体来源仍留在渠道上。
const USER_AGENT_CHANNEL_KEY: &str = "userAgentChannel";
/// 车道渠道的 transport 键：旧载荷没有 `originChannel` 时退回它。
const CHANNEL_KEY: &str = "channel";
/// 语音子模态在 `originChannel` 上的标记：User-Agent 回落到宿主端 `channel`（desktop / app）。
const VOICE_ORIGIN_CHANNEL: &str = "voice";

/// 解析本轮入口渠道。
///
/// 这是对外 User-Agent 的取值来源：同一条会话被另一端续聊时，
/// `originChannel` 已经是续聊那一端，因此 UA 跟着换，而不是一直挂着会话所属渠道。
/// 外部事件另有 `userAgentChannel`（webhook），它只影响 UA，不改变来源标注；
/// 语音子模态保留 `originChannel=voice` 给运行时识别，UA 回到其宿主端渠道（`desktop` / `app`）。
pub(crate) fn client_channel_of(
    transport_context: Option<&serde_json::Value>,
) -> axon_client_identity::ClientChannel {
    let field = |key: &str| {
        transport_context
            .and_then(|context| context.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    if let Some(ua_channel) = field(USER_AGENT_CHANNEL_KEY) {
        return axon_client_identity::ClientChannel::parse(Some(ua_channel));
    }
    if let Some(origin) = field(ORIGIN_CHANNEL_KEY) {
        if let Some(channel) = axon_client_identity::ClientChannel::parse_explicit(Some(origin)) {
            return channel;
        }
        if origin == VOICE_ORIGIN_CHANNEL {
            return axon_client_identity::ClientChannel::parse(field(CHANNEL_KEY));
        }
        return axon_client_identity::ClientChannel::Cli;
    }
    axon_client_identity::ClientChannel::parse(field(CHANNEL_KEY))
}

/// 把本轮车道登记进问答事件路由，返回 RAII 注销句柄。
///
/// 进程级问答宿主按车道身份把事件投进这条通道；run 收口即摘除，尾随事件显式丢弃。
fn question_event_registration(
    request: &ProviderTurnRequest,
    frames: &Arc<StreamFrameSender>,
) -> super::run_question_projection::QuestionEventRegistration {
    let router = super::run_question_projection::global_question_event_router();
    let session_id = super::run_question_projection::run_session_id(
        request.transport_context.as_ref(),
        &request.session_id,
    );
    let sender_cell = Arc::new(Mutex::new(Some(Arc::clone(frames))));
    let bus: super::run_question_projection::QuestionEventBus = Arc::new(move |event| {
        let frames = sender_cell.lock().expect("问答事件通道锁").clone();
        match frames {
            Some(frames) => frames.send(event.event),
            None => Err("本轮 run 已收口，尾随问答事件已丢弃".to_owned()),
        }
    });
    router.register(&session_id, bus)
}

#[cfg(test)]
#[path = "run_app_channel_e2e_tests.rs"]
mod run_app_channel_e2e_tests;

#[cfg(test)]
mod tests {
    use super::client_channel_of;
    use axon_client_identity::ClientChannel;

    #[test]
    fn origin_channel_wins_over_the_lane_channel() {
        // 车道是 desktop，这一轮由 CLI 续聊：User-Agent 必须跟着续聊那一端走。
        let context = serde_json::json!({"channel": "desktop", "originChannel": "cli"});
        assert_eq!(client_channel_of(Some(&context)), ClientChannel::Cli);
        // 车道是 desktop，这一轮由移动端 App 续聊：User-Agent 必须跟着换成 axon-app。
        let app_context = serde_json::json!({"channel": "desktop", "originChannel": "app"});
        assert_eq!(client_channel_of(Some(&app_context)), ClientChannel::App);
    }

    #[test]
    fn every_background_entry_has_its_own_channel() {
        for (token, expected) in [
            ("webhook", ClientChannel::Webhook),
            ("cron", ClientChannel::Cron),
            ("goal", ClientChannel::Goal),
            ("tui", ClientChannel::Tui),
            ("desktop", ClientChannel::Desktop),
            ("app", ClientChannel::App),
            ("cli", ClientChannel::Cli),
        ] {
            let context = serde_json::json!({"channel": "desktop", "originChannel": token});
            assert_eq!(
                client_channel_of(Some(&context)),
                expected,
                "入口 {token} 必须解析成自己的渠道"
            );
        }
    }

    #[test]
    fn legacy_payload_falls_back_to_the_lane_channel() {
        let context = serde_json::json!({"channel": "tui"});
        assert_eq!(client_channel_of(Some(&context)), ClientChannel::Tui);
        assert_eq!(client_channel_of(None), ClientChannel::Cli);
    }

    #[test]
    fn external_event_turns_use_the_webhook_user_agent() {
        // 外部事件的来源渠道是具体厂商，来源标注保留它，但 UA 一律报 webhook 入口。
        let context = serde_json::json!({
            "channel": "github",
            "originChannel": "github",
            "userAgentChannel": "webhook",
        });
        assert_eq!(client_channel_of(Some(&context)), ClientChannel::Webhook);
    }

    #[test]
    fn voice_turns_fall_back_to_host_client_channel_instead_of_cli() {
        let desktop_voice = serde_json::json!({
            "channel": "desktop",
            "originChannel": "voice",
            "voice": true,
        });
        assert_eq!(
            client_channel_of(Some(&desktop_voice)),
            ClientChannel::Desktop
        );

        let app_voice = serde_json::json!({
            "channel": "app",
            "originChannel": "voice",
            "voice": true,
        });
        assert_eq!(client_channel_of(Some(&app_voice)), ClientChannel::App);

        let title_turn = serde_json::json!({
            "channel": "desktop",
            "originChannel": "axon-title",
        });
        assert_eq!(client_channel_of(Some(&title_turn)), ClientChannel::Cli);
    }
}
