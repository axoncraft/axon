//! 语音会话的工作线程：命令队列、背压、桥接事件与对外 JSON。
//!
//! 上行音频进有界队列：满了丢最旧并计数（协议 §4.2 的 `backpressure`），
//! 控制命令（`stop`/`cancel`/`shutdown`）永不被丢弃，保证会话一定能收尾。

use super::gateway_voice_metrics::VoiceMetrics;
use super::gateway_voice_out_frames::{error_json, error_json_with_family, state_json};
#[cfg(test)]
use super::gateway_voice_provider::ProviderSession;
use super::gateway_voice_provider::{VoiceRuntime, open};
use axon_voice_bridge::{BridgeError, HostTransport, VoiceBridge};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc as tokio_mpsc;

/// 上行音频队列容量（帧）：每帧最多 256 ms，8 帧约 2 s 缓冲。
const AUDIO_QUEUE_CAPACITY: usize = 8;
/// 单帧音频上限（8 KiB + 1 字节帧头），与 PROTOCOL §2.2 一致。
pub(super) const MAX_AUDIO_FRAME_BYTES: usize = 8 * 1024 + 1;
/// 工作线程轮询步长。
const WORKER_TICK: Duration = Duration::from_millis(20);
/// 上行采样率与单样本字节数：实测 RTF 的音频时长按这两个常量折算。
const ASR_SAMPLE_RATE_HZ: f64 = 16_000.0;
const ASR_BYTES_PER_SAMPLE: f64 = 2.0;
/// 丢帧时最多每秒上报一次 `backpressure`，避免错误帧自己形成洪水。
const BACKPRESSURE_REPORT_INTERVAL: Duration = Duration::from_secs(1);
/// 连续超限的恢复间隔：超过这个时长没有新的丢帧才算恢复。
const OVERLOAD_RECOVERY_GAP: Duration = Duration::from_secs(2);

/// 会话开始后要处理的命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Command {
    /// 上行音频（零拷贝 `Bytes` 切片）。
    Audio(axum::body::Bytes),
    /// 结束当前句。
    Stop(u32),
    /// 取消当前轮；参数是合同原因值。
    Cancel(String),
    /// 下发一句朗读稿。
    Speak {
        /// 回合标识。
        turn_id: String,
        /// 轮次。
        epoch: u32,
        /// 句序号。
        seq: u32,
        /// 朗读稿。
        text: String,
        /// 可选的语气/情绪控制提示。
        style: Option<String>,
    },
    /// 通知 TTS 本轮文本已结束，等待所有音频产出完毕。
    FinishSpeak(u32),
    /// 触发一次慢工具口语 `cue`。
    CueSpeak {
        cue_id: u32,
        generation: u32,
        kind: String,
        text: String,
    },
    /// 收线。
    Shutdown,
}

/// 工作线程送往 WS 会话的输出。
#[derive(Debug)]
pub(super) enum VoiceOut {
    /// 直接下发的 JSON 文本帧。
    Text(String),
    /// 定稿转写：由会话负责提交 durable ingress。
    Final {
        /// 句序号。
        utterance_seq: u32,
        /// 定稿文本。
        text: String,
        /// 本句起点（提供方单调毫秒）。
        start_ms: u64,
        /// 端点判定时刻。
        end_ms: u64,
        /// 定稿产出时刻。
        finalize_ms: u64,
    },
    /// 对话音频：会话原样封装成 WS `0x02` 帧。
    Audio {
        /// 轮次。
        epoch: u32,
        /// 提供方包序号，原样透传。
        seq: u32,
        /// s16le 载荷。
        pcm: Vec<u8>,
    },
    /// 本轮流式 TTS 音频已全部产出完毕。
    AudioEnd {
        /// 轮次。
        epoch: u32,
    },
    /// 慢工具口语 `cue` 音频（16 kHz PCM）。
    CueAudio { cue_id: u32, seq: u32, pcm: Vec<u8> },
}

/// 工作线程往 WS 会话的有界发送端（音频超载丢新帧记指标，控制帧保证送达）。
#[derive(Clone)]
pub(super) struct VoiceOutSender {
    tx: tokio_mpsc::Sender<VoiceOut>,
    metrics: Arc<VoiceMetrics>,
}

impl VoiceOutSender {
    pub(super) fn new(tx: tokio_mpsc::Sender<VoiceOut>, metrics: Arc<VoiceMetrics>) -> Self {
        Self { tx, metrics }
    }

    pub(super) fn send_audio(&self, out: VoiceOut) -> bool {
        let bytes = match &out {
            VoiceOut::Audio { pcm, .. } | VoiceOut::CueAudio { pcm, .. } => pcm.len() as u64,
            _ => 0,
        };
        if self.tx.try_send(out).is_err() {
            self.metrics.record_downlink_drop(1, bytes);
            return false;
        }
        true
    }

    pub(super) fn send_control(&self, out: VoiceOut) {
        let _ = self.tx.blocking_send(out);
    }
}

/// 入队结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PushOutcome {
    /// 已入队。
    Queued,
    /// 队列已满，丢了最旧的一帧。
    Dropped {
        /// 本次丢的帧数（0 或 1）。
        frames: u64,
        /// 本次丢的字节数。
        bytes: u64,
    },
}

/// 有界命令队列。
#[derive(Debug)]
pub(super) struct CommandQueue {
    state: Mutex<QueueState>,
    capacity: usize,
    dropped_frames: AtomicU64,
    dropped_bytes: AtomicU64,
}

#[derive(Debug, Default)]
struct QueueState {
    commands: VecDeque<Command>,
    audio_count: usize,
    /// 首次丢帧的时刻；持续丢帧期间保持，恢复后清空。
    overload_since: Option<Instant>,
    /// 最近一次丢帧时刻。
    last_drop: Option<Instant>,
}

impl CommandQueue {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(QueueState::default()),
            capacity: capacity.max(1),
            dropped_frames: AtomicU64::new(0),
            dropped_bytes: AtomicU64::new(0),
        }
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, QueueState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 推入一帧音频；满则丢最旧的一帧（不关连接）。
    pub(super) fn push_audio(&self, bytes: axum::body::Bytes) -> PushOutcome {
        let mut state = self.guard();
        let mut dropped = PushOutcome::Queued;
        // 容量只约束音频帧：控制命令必须能进来，绝不因为音频挤占而被丢弃。
        while state.audio_count >= self.capacity {
            let Some(index) = state
                .commands
                .iter()
                .position(|command| matches!(command, Command::Audio(_)))
            else {
                state.audio_count = 0;
                break;
            };
            let Some(Command::Audio(oldest)) = state.commands.remove(index) else {
                continue;
            };
            state.audio_count = state.audio_count.saturating_sub(1);
            self.dropped_frames.fetch_add(1, Ordering::Relaxed);
            self.dropped_bytes
                .fetch_add(oldest.len() as u64, Ordering::Relaxed);
            state.overload_since.get_or_insert_with(Instant::now);
            state.last_drop = Some(Instant::now());
            dropped = PushOutcome::Dropped {
                frames: 1,
                bytes: oldest.len() as u64,
            };
        }
        state.audio_count += 1;
        state.commands.push_back(Command::Audio(bytes));
        dropped
    }

    pub(super) fn push_control(&self, command: Command) {
        let mut state = self.guard();
        state.commands.push_back(command);
    }

    /// 取走当前全部命令。
    ///
    /// 注意：排空不等于恢复。持续超限时每轮都会排空，若在这里清计时，
    /// 「连续 10 s 超限才断连」永远不可达，因此恢复判定按丢帧间隔做。
    pub(super) fn drain(&self) -> Vec<Command> {
        let mut state = self.guard();
        state.audio_count = 0;
        state.commands.drain(..).collect()
    }

    pub(super) fn depth(&self) -> u64 {
        self.guard().commands.len() as u64
    }

    /// 连续超限时长；未超限时为 `None`。
    pub(super) fn overload_for(&self) -> Option<Duration> {
        let mut state = self.guard();
        let last_drop = state.last_drop?;
        if last_drop.elapsed() >= OVERLOAD_RECOVERY_GAP {
            // 已经有一个恢复间隔没有新丢帧，视为恢复。
            state.overload_since = None;
            state.last_drop = None;
            return None;
        }
        state.overload_since.map(|since| since.elapsed())
    }

    pub(super) fn totals(&self) -> (u64, u64) {
        (
            self.dropped_frames.load(Ordering::Relaxed),
            self.dropped_bytes.load(Ordering::Relaxed),
        )
    }
}

/// 会话持有的工作句柄。
pub(super) struct VoiceWorker {
    queue: Arc<CommandQueue>,
    metrics: Arc<VoiceMetrics>,
    last_backpressure_at: Mutex<Option<Instant>>,
}

impl VoiceWorker {
    /// 构造句柄。
    pub(super) fn new(queue: Arc<CommandQueue>, metrics: Arc<VoiceMetrics>) -> Self {
        Self {
            queue,
            metrics,
            last_backpressure_at: Mutex::new(None),
        }
    }

    /// 推入一帧音频。
    pub(super) fn push_audio(&self, bytes: axum::body::Bytes) -> PushOutcome {
        let outcome = self.queue.push_audio(bytes);
        self.metrics.set_queue_depth(self.queue.depth());
        if let PushOutcome::Dropped { frames, bytes } = outcome {
            self.metrics.record_drop(frames, bytes);
        }
        outcome
    }

    /// 结束当前句。
    pub(super) fn stop(&self, utterance_seq: u32) {
        self.queue.push_control(Command::Stop(utterance_seq));
    }

    /// 取消当前轮。
    pub(super) fn cancel(&self, reason: &str) {
        self.queue.push_control(Command::Cancel(reason.to_owned()));
    }

    /// 下发一句朗读稿。
    pub(super) fn speak(
        &self,
        turn_id: &str,
        epoch: u32,
        seq: u32,
        text: &str,
        style: Option<&str>,
    ) {
        self.queue.push_control(Command::Speak {
            turn_id: turn_id.to_owned(),
            epoch,
            seq,
            text: text.to_owned(),
            style: style.map(str::to_owned),
        });
    }

    /// 通知合成通道本轮文本已下发完毕。
    pub(super) fn finish_speak(&self, epoch: u32) {
        self.queue.push_control(Command::FinishSpeak(epoch));
    }

    /// 请求下发一条慢工具口语 `cue`。
    pub(super) fn cue_speak(&self, cue_id: u32, generation: u32, kind: &str, text: &str) {
        self.queue.push_control(Command::CueSpeak {
            cue_id,
            generation,
            kind: kind.to_owned(),
            text: text.to_owned(),
        });
    }

    /// 收线。
    pub(super) fn shutdown(&self) {
        self.queue.push_control(Command::Shutdown);
    }

    /// 连续超限时长。
    pub(super) fn overload_for(&self) -> Option<Duration> {
        self.queue.overload_for()
    }

    /// 丢帧累计。
    pub(super) fn dropped_totals(&self) -> (u64, u64) {
        self.queue.totals()
    }

    /// 该不该在这一轮上报 `backpressure`：每秒最多一次。
    pub(super) fn should_report_backpressure(&self) -> bool {
        let Ok(mut slot) = self.last_backpressure_at.lock() else {
            return false;
        };
        let now = Instant::now();
        match *slot {
            Some(at) if now.duration_since(at) < BACKPRESSURE_REPORT_INTERVAL => false,
            _ => {
                *slot = Some(now);
                true
            }
        }
    }
}

/// 拉起工作线程；返回可推音频与收线的句柄。
pub(super) fn spawn_worker(
    session_id: &str,
    lang: &str,
    tts_enabled: bool,
    out: VoiceOutSender,
    warmup: Duration,
    metrics: Arc<VoiceMetrics>,
    runtime: Arc<VoiceRuntime>,
) -> Result<Arc<VoiceWorker>, (String, bool)> {
    if runtime.asr().is_none() {
        return Err((error_json("provider_unavailable", "arming"), false));
    }
    Ok(spawn_worker_from_source(
        WorkerSessionSource::OpenFromRuntime {
            runtime,
            tts_enabled,
        },
        session_id.to_owned(),
        lang.to_owned(),
        out,
        warmup,
        metrics,
    ))
}

/// 提供方传输的擦除类型：生产是云端提供方适配器，测试是进程内脚本提供方。
pub(super) type BoxedTransport = Box<dyn HostTransport + Send>;

/// 提供方传输工厂；测试用它把脚本提供方接进真实的 WS 会话循环。
#[cfg(test)]
pub(super) type HostLauncher = std::sync::Arc<dyn Fn() -> Result<BoxedTransport, ()> + Send + Sync>;

/// 用给定的提供方通道启动工作线程。
#[cfg(test)]
pub(super) fn spawn_worker_with(
    session: ProviderSession,
    session_id: String,
    out: VoiceOutSender,
    warmup: Duration,
    metrics: Arc<VoiceMetrics>,
) -> Arc<VoiceWorker> {
    spawn_worker_from_source(
        WorkerSessionSource::Ready(session),
        session_id,
        "zh".to_owned(),
        out,
        warmup,
        metrics,
    )
}

fn spawn_worker_from_source(
    source: WorkerSessionSource,
    session_id: String,
    lang: String,
    out: VoiceOutSender,
    warmup: Duration,
    metrics: Arc<VoiceMetrics>,
) -> Arc<VoiceWorker> {
    let queue = Arc::new(CommandQueue::new(AUDIO_QUEUE_CAPACITY));
    let worker = Arc::new(VoiceWorker::new(Arc::clone(&queue), Arc::clone(&metrics)));
    std::thread::spawn(move || {
        run_worker(
            WorkerConfig {
                source,
                session_id,
                lang,
            },
            queue,
            out,
            warmup,
            metrics,
        );
    });
    worker
}

impl super::GatewayHttpState {
    /// 按运行态拉起本会话的工作线程；测试可注入进程内脚本提供方。
    pub(super) fn spawn_voice_worker(
        &self,
        session_id: &str,
        lang: &str,
        tts_enabled: bool,
        out: VoiceOutSender,
        warmup: Duration,
        metrics: Arc<VoiceMetrics>,
    ) -> Result<Arc<VoiceWorker>, (String, bool)> {
        #[cfg(test)]
        if let Some(launcher) = self.voice_host.as_ref() {
            let transport =
                launcher().map_err(|()| (error_json("worker_unavailable", "arming"), false))?;
            return Ok(spawn_worker_with(
                ProviderSession {
                    transport,
                    family: "asr",
                    model: "scripted".to_owned(),
                },
                session_id.to_owned(),
                out,
                warmup,
                metrics,
            ));
        }
        let runtime = self.voice_runtime.snapshot();
        spawn_worker(session_id, lang, tts_enabled, out, warmup, metrics, runtime)
    }
}

enum WorkerSessionSource {
    #[cfg(test)]
    Ready(ProviderSession),
    OpenFromRuntime {
        runtime: Arc<VoiceRuntime>,
        tts_enabled: bool,
    },
}

struct WorkerConfig {
    source: WorkerSessionSource,
    session_id: String,
    lang: String,
}

fn run_worker(
    config: WorkerConfig,
    queue: Arc<CommandQueue>,
    out: VoiceOutSender,
    warmup: Duration,
    metrics: Arc<VoiceMetrics>,
) {
    let WorkerConfig {
        source,
        session_id,
        lang,
    } = config;
    let session = match source {
        #[cfg(test)]
        WorkerSessionSource::Ready(session) => session,
        WorkerSessionSource::OpenFromRuntime {
            runtime,
            tts_enabled,
        } => match open(&runtime, tts_enabled, Arc::clone(&metrics)) {
            Ok(session) => session,
            Err(code) => {
                metrics.record_error(code);
                out.send_control(VoiceOut::Text(error_json(code, "arming")));
                return;
            }
        },
    };
    let mut bridge = VoiceBridge::new(session.transport);
    match bridge.warmup(session.family, &session.model, warmup) {
        Ok(Some(warm)) => metrics.set_rtf(warm.rtf_p50),
        Ok(None) => {}
        Err(error) => {
            // 提供方回执里的 family 原样透传：预热失败可能是 tts/vad，不能一律记成 asr。
            let (code, family) = match &error {
                BridgeError::Host(host) => (
                    host.code.clone(),
                    host.detail
                        .as_ref()
                        .and_then(|detail| detail.family.clone()),
                ),
                _ => ("worker_unavailable".to_owned(), None),
            };
            metrics.record_error(&code);
            out.send_control(VoiceOut::Text(error_json_with_family(
                &code,
                "arming",
                family.as_deref(),
            )));
            bridge.shutdown();
            return;
        }
    }
    if bridge
        .start(&session_id, "full_duplex", &lang, &[])
        .is_err()
    {
        metrics.record_error("protocol_sequence");
        out.send_control(VoiceOut::Text(error_json("protocol_sequence", "arming")));
        bridge.shutdown();
        return;
    }
    out.send_control(VoiceOut::Text(state_json("listening")));

    // 实测 RTF：音频时长按 16 kHz/16 bit 单声道折算，处理耗时从「结束一句」算到定稿。
    let mut utterance_pcm_bytes: usize = 0;
    let mut utterance_wait_started: Option<std::time::Instant> = None;
    let mut speak_wait_started: Option<std::time::Instant> = None;
    let mut downlink_failure_epoch = 0u32;
    loop {
        for command in queue.drain() {
            let outcome = match command {
                Command::Audio(bytes) => {
                    utterance_pcm_bytes = utterance_pcm_bytes.saturating_add(bytes.len());
                    bridge.push_audio(&bytes)
                }
                Command::Stop(utterance_seq) => {
                    utterance_wait_started = Some(std::time::Instant::now());
                    bridge.end_utterance(utterance_seq)
                }
                Command::Cancel(reason) => {
                    // 取消的一句不产生定稿，计量状态必须清掉，避免串到下一句。
                    utterance_pcm_bytes = 0;
                    utterance_wait_started = None;
                    speak_wait_started = None;
                    bridge.cancel(&reason)
                }
                Command::Speak {
                    turn_id,
                    epoch,
                    seq,
                    text,
                    style,
                } => {
                    speak_wait_started.get_or_insert_with(std::time::Instant::now);
                    bridge.speak_with_style(&turn_id, epoch, seq, &text, style.as_deref())
                }
                Command::FinishSpeak(epoch) => bridge.finish_speak(epoch),
                Command::CueSpeak {
                    cue_id,
                    generation,
                    kind,
                    text,
                } => bridge.cue_speak(cue_id, generation, &kind, &text),
                Command::Shutdown => {
                    bridge.shutdown();
                    return;
                }
            };
            if let Err(error) = outcome {
                let code = match error {
                    BridgeError::Transport(_) => "provider_unavailable",
                    _ => "protocol_sequence",
                };
                metrics.record_error(code);
                out.send_control(VoiceOut::Text(error_json(code, "listening")));
                bridge.shutdown();
                return;
            }
        }
        metrics.set_queue_depth(queue.depth());
        match bridge.poll(WORKER_TICK) {
            Ok(Some(event)) => {
                let handle_started = std::time::Instant::now();
                if matches!(&event, axon_voice_bridge::VoiceEvent::Final(_)) {
                    if let Some(started) = utterance_wait_started.take() {
                        let audio_secs = utterance_pcm_bytes as f64
                            / (ASR_SAMPLE_RATE_HZ * ASR_BYTES_PER_SAMPLE);
                        if audio_secs > 0.0 {
                            metrics.set_rtf(started.elapsed().as_secs_f64() / audio_secs);
                        }
                    }
                    utterance_pcm_bytes = 0;
                } else if matches!(&event, axon_voice_bridge::VoiceEvent::Audio { .. })
                    && let Some(started) = speak_wait_started.take()
                {
                    let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                    metrics.record_first_audio(micros);
                }
                if let Some(voice_out) = event_out(event) {
                    if let VoiceOut::Audio { epoch, .. } = &voice_out {
                        let epoch = *epoch;
                        if !out.send_audio(voice_out) && epoch != downlink_failure_epoch {
                            downlink_failure_epoch = epoch;
                            metrics.record_error("tts_failed");
                            let text =
                                error_json_with_family("tts_failed", "speaking", Some("tts"));
                            out.send_control(VoiceOut::Text(text));
                        }
                    } else if matches!(voice_out, VoiceOut::CueAudio { .. }) {
                        let _ = out.send_audio(voice_out);
                    } else {
                        out.send_control(voice_out);
                    }
                }
                let frame_us =
                    u64::try_from(handle_started.elapsed().as_micros()).unwrap_or(u64::MAX);
                metrics.record_frame_latency(frame_us);
            }
            Ok(None) => {}
            Err(_) => {
                // 桥断了必须让客户端看见，不能静默等到超时。
                metrics.record_error("worker_crashed");
                out.send_control(VoiceOut::Text(error_json("worker_crashed", "worker")));
                break;
            }
        }
    }
    bridge.shutdown();
}

fn event_out(event: axon_voice_bridge::VoiceEvent) -> Option<VoiceOut> {
    use axon_voice_bridge::VoiceEvent;
    match event {
        VoiceEvent::Partial(partial) => Some(VoiceOut::Text(
            serde_json::json!({
                "type": "partial",
                "utteranceSeq": partial.utterance_seq,
                "text": partial.text,
            })
            .to_string(),
        )),
        VoiceEvent::Final(final_message) => Some(VoiceOut::Final {
            utterance_seq: final_message.utterance_seq,
            text: final_message.text,
            start_ms: final_message.start_ms,
            end_ms: final_message.end_ms,
            finalize_ms: final_message.finalize_ms,
        }),
        VoiceEvent::Audio { epoch, seq, audio } => Some(VoiceOut::Audio {
            epoch,
            seq,
            pcm: audio,
        }),
        VoiceEvent::AudioEnd { epoch } => Some(VoiceOut::AudioEnd { epoch }),
        VoiceEvent::CueAudio { cue_id, seq, audio } => Some(VoiceOut::CueAudio {
            cue_id,
            seq,
            pcm: audio,
        }),
        VoiceEvent::Error(error) => Some(VoiceOut::Text(error_json_with_family(
            &error.code,
            &error.stage,
            error
                .detail
                .as_ref()
                .and_then(|detail| detail.family.as_deref()),
        ))),
        VoiceEvent::CueStatus(_)
        | VoiceEvent::Heartbeat(_)
        | VoiceEvent::Warm(_)
        | VoiceEvent::Closed
        | VoiceEvent::Ignored(_) => None,
    }
}

#[cfg(test)]
#[path = "gateway_voice_worker_tests.rs"]
mod tests;
