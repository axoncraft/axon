//! Primary Turn 实时事件的瞬态投递与边界落库。
//!
//! 流式增量只走内存实时通道；落库只发生在语义边界（工具调用前后、流结束、轮次收口），
//! 边界上把累积正文压成一条快照事件，因此回放等价而写量从「每增量一行」降到「每边界一行」。
//! 用量帧同理：实时侧逐帧投递，落库只留每条 provider 流的最后一条。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axon_domain::{DaemonSessionId, InteractionId};
use axon_session::{DaemonHostRecord, RuntimeStore};
use axon_session_runtime::{
    AtomicTurnPerformanceRecorder, EventPublisher, RuntimeClock, RuntimeEvent,
    SubagentSessionSinkFactory, TurnEventSink, TurnPerformanceRecorder, TurnPerformanceStage,
};
use serde_json::Value;

use super::interaction_turn_generation_watch::TurnGenerationWatch;
use crate::application::egress_bridge::CommittedEventEgress;
use crate::application::event_stream_bridge::LiveStreamEvent;

#[path = "interaction_turn_event_frame_class.rs"]
mod frame_class;
#[path = "interaction_turn_event_replay_copy.rs"]
mod replay_copy;
#[path = "interaction_turn_event_signals.rs"]
mod signals;
#[path = "interaction_turn_event_tool_names.rs"]
mod tool_names;
#[path = "interaction_turn_event_usage.rs"]
mod usage;

use frame_class::{
    FrameClass, LivePartKind, annotate_live_event, assistant_part_key, classify_frame,
    live_part_text,
};
use replay_copy::PendingReplayCopy;
use signals::{compute_application_ttft_ms, is_turn_terminal};

/// 一个正在累积的正文 part。
struct LivePartState {
    kind: LivePartKind,
    /// 该 part 的首帧信封：快照只在正文位置上替换，其余字段与实时帧保持一致。
    envelope: Value,
    /// 已累积的正文。
    text: String,
}

/// 单个 Primary Turn 的实时 durable sink。
pub(super) struct RuntimeTurnEventSink<'a, S, P, C> {
    pub(super) store: &'a S,
    pub(super) event_egress: CommittedEventEgress<'a, P>,
    pub(super) publish_lock: Mutex<()>,
    /// 正在累积的正文 part；键带类型前缀，避免正文与推理的 partId 撞车。
    live_parts: Mutex<BTreeMap<String, LivePartState>>,
    pub(super) host: &'a DaemonHostRecord,
    pub(super) session_id: &'a DaemonSessionId,
    pub(super) interaction_id: &'a InteractionId,
    pub(super) lease_token: &'a str,
    pub(super) clock: &'a C,
    pub(super) performance: Option<Arc<AtomicTurnPerformanceRecorder>>,
    /// 子代理会话 sink 工厂：由宿主实现，运行侧据此把子代理逐字稿写进它自己的会话。
    pub(super) subagent_session_sinks: Arc<dyn SubagentSessionSinkFactory>,
    /// 本轮用量帧的原始载荷；收尾载荷按它保存与实时帧相同的形状。
    ///
    /// 数值不从这里取：整轮 token 由生成账本按流累加，这里只留形状与快照类字段。
    last_usage_payload: Mutex<Option<Value>>,
    /// 待落库的过程读数：同一条 provider 流只保留最后一条，收口时一次写入。
    pending_replay_copy: Mutex<Option<PendingReplayCopy>>,
    /// 本轮用过的工具名，按首次出现顺序去重。
    ///
    /// 工具调用帧在过程批里逐条到达，而逐轮事实投影只在收口批触发；过去靠「收口时把
    /// 这一轮自己解压一遍」凑工具名，等于把 O(轮长) 的读放进写路径。这里改成随帧累积，
    /// 收口时直接把结果塞进终态载荷，投影侧不必再回读事件日志。
    tool_names: Mutex<Vec<String>>,
    /// 已落库的用量快照：同值不再重复写，省掉一次事务。
    last_committed_usage: Mutex<Option<Value>>,
    /// 本轮生成账本：provider 流式窗口与累计输出。
    ///
    /// 它让在跑的这一轮不必等整轮收口就进会话级速率：每收口一条 provider 流，
    /// 就按实测值补一帧实时指标。
    generation_watch: Mutex<TurnGenerationWatch>,
    /// 本轮起始时刻，用于计算整轮墙钟。
    started_at_ms: u64,
    /// 本轮指标是否已落事件：每轮只写一条。
    turn_metrics_emitted: std::sync::atomic::AtomicBool,
    /// 收尾时已算好的整轮读数；为空表示还没算（失败路径不经过收尾观测）。
    turn_readout: Mutex<Option<TurnFinalReadout>>,
}

/// 收尾指标需要的用量快照。
///
/// 五个字段都是整轮按 provider 流累加的结果，不是「最后一条观测」：一轮里每条流都是
/// 一次真实请求，最后一条往往只是一段空响应。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TurnUsageSnapshot {
    pub(super) input_tokens: u64,
    pub(super) cached_input_tokens: u64,
    pub(super) cache_write_input_tokens: u64,
    /// 整轮生成输出：被速率口径丢弃的短窗口流也计在这里。
    pub(super) output_tokens: u64,
    /// 整轮推理输出。
    pub(super) reasoning_output_tokens: u64,
}

/// 收尾与实时帧共用的生成读数。
///
/// 这里的 token 只服务速率：解码窗口来自「窗口可测」的流，分子必须同样只数这些流，
/// 否则短窗口流的输出会让速率凭空变高。显示口径的 token 一律从用量账本取累加值。
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct TurnGenerationReadout {
    /// 首字耗时；未测得时为 None。
    pub(super) ttft_ms: Option<u64>,
    /// 解码窗口；没有可测样本时为 None。
    pub(super) decode_ms: Option<u64>,
    /// 窗口可测流的输出，仅用于速率分子。
    pub(super) output_tokens: u64,
    /// 窗口可测流的推理输出，仅用于速率分子。
    pub(super) reasoning_output_tokens: u64,
}

/// 一轮收口时的终态读数。
///
/// `turn_metrics` 与 `turn_completed.generation` 讲的是同一轮的两份读数，必须同源：
/// 各自再算一次会给出互相矛盾的结论（实测同一轮一处写 10.6K 输出，另一处只写 214），
/// 而 `session_metrics` 由前者派生，错的那一刻就固化进会话累计。
#[derive(Debug, Clone, Copy)]
pub(super) struct TurnFinalReadout {
    /// 整轮墙钟耗时：从这一轮真正开始跑算到收口，不是事件接收器的建造时刻。
    pub(super) active_ms: u64,
    /// 首字延迟。
    pub(super) ttft_ms: Option<u64>,
}

impl<'a, S, P, C> RuntimeTurnEventSink<'a, S, P, C> {
    pub(super) fn new(
        store: &'a S,
        event_egress: CommittedEventEgress<'a, P>,
        host: &'a DaemonHostRecord,
        session_id: &'a DaemonSessionId,
        interaction_id: &'a InteractionId,
        lease_token: &'a str,
        clock: &'a C,
        performance: Option<Arc<AtomicTurnPerformanceRecorder>>,
        subagent_session_sinks: Arc<dyn SubagentSessionSinkFactory>,
    ) -> Self {
        Self {
            store,
            event_egress,
            publish_lock: Mutex::new(()),
            live_parts: Mutex::new(BTreeMap::new()),
            host,
            session_id,
            interaction_id,
            lease_token,
            clock,
            performance,
            subagent_session_sinks,
            last_usage_payload: Mutex::new(None),
            pending_replay_copy: Mutex::new(None),
            tool_names: Mutex::new(Vec::new()),
            last_committed_usage: Mutex::new(None),
            generation_watch: Mutex::new(TurnGenerationWatch::default()),
            started_at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| {
                    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
                }),
            turn_metrics_emitted: std::sync::atomic::AtomicBool::new(false),
            turn_readout: Mutex::new(None),
        }
    }

    /// 记下这一轮收口时的整轮读数，供 `turn_metrics` 与终态载荷共用同一份事实。
    ///
    /// 只有收尾观测那一步知道整轮到底跑了多久、生成了多少 token；`turn_metrics` 在
    /// 终态批次里生成时复用它，两处不再各算一遍。
    pub(super) fn record_final_readout(&self, readout: TurnFinalReadout) {
        *self
            .turn_readout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(readout);
    }

    /// 发布本轮的收尾观测帧。
    ///
    /// 必须早于终态事件发布：客户端在轮次终态之后会丢弃迟到的观测帧，先发指标再收口，
    /// 才不会让首字与速率在界面上永远空着。
    pub(super) fn publish_turn_observation(
        &self,
        frame: &axon_domain::RuntimeObservationFrame,
    ) -> Result<(), String>
    where
        P: EventPublisher + Send + Sync,
    {
        self.event_egress.publish_observation(frame)
    }

    /// 本轮的应用层首字延迟；未测得时为 None。
    pub(super) fn application_ttft_ms(&self) -> Option<u64> {
        self.performance
            .as_deref()
            .and_then(compute_application_ttft_ms)
    }

    /// 本轮生成指标读数：首字、解码窗口与本轮实测输出。
    ///
    /// 窗口只由**窗口可测**的 provider 流构成，实测输出与它同进同出；
    /// `fallback_total_ms` 是观测不到任何流边界时的整轮墙钟回退口径，实时帧不给回退。
    pub(super) fn generation_readout(
        &self,
        fallback_total_ms: Option<u64>,
    ) -> TurnGenerationReadout {
        let ttft_ms = self.application_ttft_ms();
        let (decode_ms, output_tokens, reasoning_output_tokens) =
            self.generation_watch().readout(ttft_ms, fallback_total_ms);
        TurnGenerationReadout {
            ttft_ms,
            decode_ms,
            output_tokens,
            reasoning_output_tokens,
        }
    }

    /// 组装本轮指标事件；每轮只产出一次。
    ///
    /// 指标是终态事件的派生事实，因此不单独开一批写入：调用方把它并进终态批次，
    /// 每轮省掉一次控制面事务与一次 fsync，也不会出现「终态已落盘而指标丢失」。
    /// 序列化失败按派生事实处理：告警并返回 `None`，不阻断本轮投递。
    pub(super) fn turn_metrics_event(&self) -> Option<(String, String)>
    where
        C: RuntimeClock,
    {
        if self
            .turn_metrics_emitted
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return None;
        }
        let now_ms = self.clock.now_ms();
        let readout = self.generation_readout(None);
        // 整轮 token 一律取账本累加：一条空响应流就能把「最后一条」的读数抹成 0，
        // 而这一轮实际跑过的每一条流都付过 prompt。输入、缓存、输出、推理同源，
        // 不按流的解码窗口长短做二次筛选。
        let usage = self.usage_snapshot();
        /*
         * 整轮读数优先取收尾观测已定稿的那一份。
         *
         * 现算一遍的结果取决于此刻样本落齐到什么程度，而收尾观测是这一轮最后的
         * 机会；两者不一致时，界面上 `耗时` 与 `累计` 会各说一套。墙钟同理：事件
         * 接收器的建造时刻不是这一轮的开始时刻，进程重启或重派之后它会晚一大截。
         */
        let final_readout = *self
            .turn_readout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active_ms = final_readout.map_or_else(
            || now_ms.saturating_sub(self.started_at_ms),
            |final_| final_.active_ms,
        );
        let ttft_ms = final_readout
            .and_then(|final_| final_.ttft_ms)
            .or(readout.ttft_ms);
        let generate_ms = ttft_ms
            .unwrap_or(0)
            .saturating_add(readout.decode_ms.unwrap_or(0));
        // 速率的分子分母必须同源：解码窗口只覆盖窗口可测的流，分子也只能数这些流。
        // 显示口径的输出走下面的 usage 累加值，两者不混用。
        let rated_tokens = readout
            .output_tokens
            .saturating_add(readout.reasoning_output_tokens);
        let speed = if readout.decode_ms.unwrap_or(0) > 0 && rated_tokens > 0 {
            Some((rated_tokens as f64) * 1_000.0 / (readout.decode_ms.unwrap_or(1) as f64))
        } else {
            None
        };
        let metrics = axon_eventlog::TurnMetrics {
            turn_id: self.interaction_id.as_str().to_owned(),
            ttft_ms,
            active_ms,
            provider_duration_ms: generate_ms,
            tool_ms: active_ms.saturating_sub(generate_ms),
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            reasoning_tokens: usage.reasoning_output_tokens,
            cache_read_tokens: usage.cached_input_tokens,
            cache_write_tokens: usage.cache_write_input_tokens,
            generation_speed_tps: speed,
            background_jobs_started: 0,
            background_jobs_running: 0,
            outcome: axon_eventlog::TurnOutcome::Succeeded,
            tool_calls: 0,
        };
        match serde_json::to_string(&metrics) {
            Ok(payload) => Some(("turn_metrics".to_owned(), payload)),
            Err(error) => {
                axon_logger::warning(&format!("turn_metrics 序列化失败：{error}"));
                None
            }
        }
    }
    /// 边界收口：把累积的正文与待落库用量读数合并为单批快照事件落库。
    ///
    /// 空排空是常态（没有累积正文与读数），因此它不会产生任何写入。
    pub(super) fn flush(&self) -> Result<(), String>
    where
        S: RuntimeStore + Send + Sync,
        C: RuntimeClock,
    {
        let mut payloads = self.drain_live_part_snapshots()?;
        let replay = self.take_replay_copy_for_commit();
        if payloads.is_empty() {
            if let Some((payload, body)) = replay {
                match self.commit_durable_payloads(&[payload]) {
                    Ok(()) => self.mark_replay_copy_committed(body),
                    Err(error) => {
                        axon_logger::warning(&format!("用量帧持久化失败（不影响本轮）: {error}"));
                    }
                }
            }
            return Ok(());
        }
        let replay_body = if let Some((payload, body)) = replay {
            payloads.push(payload);
            body
        } else {
            None
        };
        self.commit_durable_payloads(&payloads)?;
        self.mark_replay_copy_committed(replay_body);
        Ok(())
    }

    /// 逐帧分派：实时帧立即投递，语义事件先落边界快照再落库。
    fn dispatch(&self, events: &[RuntimeEvent]) -> Result<(), String>
    where
        S: RuntimeStore + Send + Sync,
        P: EventPublisher + Send + Sync,
        C: RuntimeClock,
    {
        for event in events {
            self.observe_generation_event(event);
            self.observe_tool_name(event);
            match classify_frame(&event.payload_json) {
                FrameClass::LivePart { key, kind } => {
                    self.publish_live_frame(event, Some((key, kind)))?;
                }
                FrameClass::LiveOnly { remember } => {
                    let payload_json = self.publish_live_frame(event, None)?;
                    if remember {
                        self.remember_live_status(event, payload_json);
                    }
                }
                FrameClass::Snapshot => {
                    // 实时侧逐帧投递，落库只留这条流的最后一条：两条通道不是同一份投递。
                    // 复用已标注的那一份载荷，同一帧不必再解析一次 JSON。
                    let payload_json = self.publish_live_frame(event, None)?;
                    self.stage_replay_copy(event, payload_json);
                }
                FrameClass::Durable => {
                    // 边界：把已累积的正文快照、用量快照、本条语义事件与终态指标合进同一批落库，
                    // 把单个边界的三次独立事务与三次 zstd 帧压成一次，不引入任何人为等待。
                    self.retire_part_for(event);
                    let mut leading_durable = self.drain_live_part_snapshots()?;
                    let replay_body =
                        if let Some((payload, body)) = self.take_replay_copy_for_commit() {
                            leading_durable.push(payload);
                            body
                        } else {
                            None
                        };
                    let terminal = is_turn_terminal(event);
                    // 终态与它派生的指标同批落盘：一次控制面事务、一次 fsync。
                    let metrics = if terminal {
                        self.turn_metrics_event()
                    } else {
                        None
                    };
                    // 终态帧带上本轮累积的工具名，投影侧因此不再回扫这一轮的帧。
                    let committed = if terminal {
                        self.terminal_frame_with_tool_names(event)?
                    } else {
                        event.clone()
                    };
                    self.commit_and_publish_slice(
                        leading_durable,
                        std::slice::from_ref(&committed),
                        metrics,
                    )?;
                    self.mark_replay_copy_committed(replay_body);
                    if terminal {
                        // 轮次已收口：可补发的读数到此作废，留着只会被下一次订阅
                        // 补发出去，把上一轮的阶段当成新一轮的现状。
                        self.event_egress
                            .forget_live(self.session_id, self.interaction_id);
                    }
                }
            }
            if self.take_stream_settled() {
                // 流收口：这条流最后一条用量读数落一次库，再补一帧实时指标。
                self.flush_replay_copy();
                // 每收口一条 provider 流就补一帧实时指标，指标帧失败不影响本轮投递。
                super::interaction_turn_payloads::publish_stream_settled_generation(
                    self,
                    self.interaction_id,
                    self.clock.now_ms(),
                );
            }
        }
        Ok(())
    }

    /// 记录本帧里的工具名；累积与去重逻辑见 `tool_names` 模块。
    fn observe_tool_name(&self, event: &RuntimeEvent) {
        tool_names::observe(&self.tool_names, event);
    }

    /// 终态帧带上本轮工具名，供逐轮事实投影直接读取。
    fn terminal_frame_with_tool_names(&self, event: &RuntimeEvent) -> Result<RuntimeEvent, String> {
        tool_names::terminal_frame(&self.tool_names, event)
    }

    /// 投递一帧实时事件；正文增量同时进入累积缓冲。
    ///
    /// 返回带 `interactionId` 标注的载荷：瞬态读数要在投递之后再留一份补发副本，
    /// 复用同一个字符串就不必为它重新解析一遍 JSON。
    fn publish_live_frame(
        &self,
        event: &RuntimeEvent,
        part: Option<(String, LivePartKind)>,
    ) -> Result<String, String>
    where
        P: EventPublisher + Send + Sync,
    {
        let payload_json = annotate_live_event(&event.payload_json, self.interaction_id)?;
        self.event_egress.publish_live(&LiveStreamEvent {
            session_id: self.session_id.clone(),
            interaction_id: self.interaction_id.clone(),
            event_type: event.event_type.clone(),
            payload_json: payload_json.clone(),
        });
        if let Some((key, kind)) = part {
            self.accumulate_part(key, kind, &payload_json)?;
        }
        if let Some(performance) = &self.performance
            && !performance.has_recorded(TurnPerformanceStage::FirstEventPublished)
        {
            performance.record(TurnPerformanceStage::FirstEventPublished);
        }
        Ok(payload_json)
    }

    /// 留一份可补发的瞬态读数，供之后建立的订阅补看。
    ///
    /// 只有 provider 状态这类低频读数走到这里（每轮几十帧）；正文增量与用量
    /// 一律不记账，所以它不会挤进每 token 一帧的热路径。
    fn remember_live_status(&self, event: &RuntimeEvent, payload_json: String)
    where
        P: EventPublisher + Send + Sync,
        C: RuntimeClock,
    {
        self.event_egress.remember_live(
            &LiveStreamEvent {
                session_id: self.session_id.clone(),
                interaction_id: self.interaction_id.clone(),
                event_type: event.event_type.clone(),
                payload_json,
            },
            self.clock.now_ms(),
        );
    }

    /// 把一帧正文计入累积缓冲。
    fn accumulate_part(
        &self,
        key: String,
        kind: LivePartKind,
        payload_json: &str,
    ) -> Result<(), String> {
        let envelope: Value =
            serde_json::from_str(payload_json).map_err(|error| error.to_string())?;
        let text = live_part_text(&envelope, kind).unwrap_or_default();
        let mut parts = self
            .live_parts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match parts.get_mut(&key) {
            Some(state) => state.text.push_str(&text),
            None => {
                parts.insert(
                    key,
                    LivePartState {
                        kind,
                        envelope,
                        text,
                    },
                );
            }
        }
        Ok(())
    }

    /// 只落库、不投递实时帧：回放读得到，实时订阅者已经看过同一段增量。
    fn commit_durable_payloads(&self, payloads: &[(String, String)]) -> Result<(), String>
    where
        S: RuntimeStore + Send + Sync,
        C: RuntimeClock,
    {
        self.store
            .append_interaction_events(
                self.session_id,
                self.host,
                self.interaction_id,
                self.lease_token,
                payloads,
                self.clock.now_ms(),
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// 终态正文到达后丢掉同名累积：它的全文已经由这条事件承载，不必再写快照。
    fn retire_part_for(&self, event: &RuntimeEvent) {
        let Ok(envelope) = serde_json::from_str::<Value>(&event.payload_json) else {
            return;
        };
        let Some(kind) = envelope.get("kind") else {
            return;
        };
        if kind.get("type").and_then(Value::as_str) != Some("assistantMessage") {
            return;
        }
        let payload = kind.get("payload");
        if payload
            .and_then(|payload| payload.get("delta"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            return;
        }
        let Some(part_id) = payload
            .and_then(|payload| payload.get("partId"))
            .and_then(Value::as_str)
        else {
            return;
        };
        self.live_parts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&assistant_part_key(part_id));
    }

    /// 提交一批语义事件，并把其中可投递的部分推给订阅者。
    ///
    /// `leading_durable`（累积正文与用量快照）与 `trailing_durable`（终态轮次的 `turn_metrics`）
    /// 都只落库、不投递实时通道，与本次语义事件共享同一控制面事务与同一 zstd 帧。
    fn commit_and_publish_slice(
        &self,
        leading_durable: Vec<(String, String)>,
        events: &[RuntimeEvent],
        trailing_durable: Option<(String, String)>,
    ) -> Result<(), String>
    where
        S: RuntimeStore + Send + Sync,
        P: EventPublisher + Send + Sync,
        C: RuntimeClock,
    {
        if events.is_empty() {
            return Ok(());
        }
        let _publish_guard = self
            .publish_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let leading_count = leading_durable.len();
        let mut payloads = leading_durable;
        payloads.reserve(events.len() + usize::from(trailing_durable.is_some()));
        for event in events {
            let payload_json = annotate_live_event(&event.payload_json, self.interaction_id)?;
            payloads.push((event.event_type.clone(), payload_json));
        }
        let publishable = events.len();
        if let Some(durable) = trailing_durable {
            payloads.push(durable);
        }
        let persisted = self
            .store
            .append_interaction_events(
                self.session_id,
                self.host,
                self.interaction_id,
                self.lease_token,
                &payloads,
                self.clock.now_ms(),
            )
            .map_err(|error| error.to_string())?;
        if let Some(performance) = &self.performance
            && performance.has_recorded(TurnPerformanceStage::ProviderFirstDeltaParsed)
            && !performance.has_recorded(TurnPerformanceStage::FirstEventCommitted)
        {
            performance.record(TurnPerformanceStage::FirstEventCommitted);
        }
        // 只投递语义事件段：前置快照与尾部指标都只进持久面，不重复推给实时订阅者。
        for event in persisted.iter().skip(leading_count).take(publishable) {
            self.event_egress.publish_for_interaction(
                self.interaction_id,
                event,
                &event.cursor(),
            )?;
        }
        if let Some(performance) = &self.performance
            && performance.has_recorded(TurnPerformanceStage::FirstEventCommitted)
            && !performance.has_recorded(TurnPerformanceStage::FirstEventPublished)
        {
            performance.record(TurnPerformanceStage::FirstEventPublished);
            let ttft_ms = compute_application_ttft_ms(performance);
            let lsp_stats = axon_agent_runtime::LspClientPoolRuntime::stats_snapshot();
            let frame = axon_domain::RuntimeObservationFrame::new(
                self.clock.now_ms(),
                self.session_id.as_str(),
                self.interaction_id.as_str(),
            )
            .with_generation(axon_domain::GenerationMetrics {
                ttft_ms,
                ..Default::default()
            })
            .with_lsp(axon_domain::LspMetricsSnapshot {
                active_clients: lsp_stats.active_clients,
                pending_requests: 0,
                diagnostics_count: 0,
                last_latency_ms: 0,
            });
            let _ = self.event_egress.publish_observation(&frame);
        }
        Ok(())
    }
}

impl<S, P, C> TurnEventSink for RuntimeTurnEventSink<'_, S, P, C>
where
    S: RuntimeStore + Send + Sync,
    P: EventPublisher + Send + Sync,
    C: RuntimeClock,
{
    fn publish(&self, event: &RuntimeEvent) -> Result<(), String> {
        self.dispatch(std::slice::from_ref(event))
    }

    fn publish_batch(&self, events: &[RuntimeEvent]) -> Result<(), String> {
        self.dispatch(events)
    }

    fn tool_names(&self) -> Vec<String> {
        tool_names::snapshot(&self.tool_names)
    }

    fn performance_recorder(&self) -> Option<Arc<dyn TurnPerformanceRecorder>> {
        self.performance
            .as_ref()
            .map(|performance| Arc::clone(performance) as Arc<dyn TurnPerformanceRecorder>)
    }

    fn publish_observation(
        &self,
        frame: &axon_domain::RuntimeObservationFrame,
    ) -> Result<(), String> {
        self.event_egress.publish_observation(frame)
    }

    fn subagent_session_sinks(&self) -> Option<Arc<dyn SubagentSessionSinkFactory>> {
        Some(Arc::clone(&self.subagent_session_sinks))
    }
}

#[cfg(test)]
#[path = "interaction_turn_event_sink_tests.rs"]
mod tests;
