//! 会话级双向流式 TTS 合成引擎（火山引擎 `BidirectionalTTS` + 阿里百炼 `duplex`）。
//!
//! 为 WS `/api/v1/voice` 连续对话提供边推句、边收 PCM、跨分片 24k -> 16k 流式降采样与
//! 热连接复用；同时支持即时打断（`generation` 原子代次立即作废旧流）与慢工具 `cue` 缓存。

#[path = "voice_tts_stream_backends.rs"]
mod backends;
#[path = "voice_tts_stream_queues.rs"]
mod queues;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use backends::{BackendEvent, BackendPool};
use queues::{
    StreamEmit, TtsCmdQueue, TtsCommand, TtsOutQueue, TtsSignal, recv_cmd, wait_cancelled,
    wait_shutdown,
};
use tokio::sync::{Notify, watch};

use super::gateway_voice_provider::VoiceTtsConfig;

/// 流式 TTS 空闲无进展超时：每次收到 PCM 分片或新句子均刷新，长回复不会在 30s 被截断。
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
/// 单轮合成绝对总时长上限，防止异常流无限占用。
const MAX_TURN_SYNTH_DURATION: Duration = Duration::from_secs(180);
/// 慢工具 `cue` 内存缓存条数上限，按 FIFO 淘汰旧项。
const MAX_CUE_CACHE_ENTRIES: usize = 16;

#[derive(Debug)]
pub(super) enum TtsStreamEvent {
    Audio { epoch: u32, seq: u32, pcm: Vec<u8> },
    CueAudio { cue_id: u32, seq: u32, pcm: Vec<u8> },
    AudioEnd { epoch: u32 },
    CueStatus { cached: u32 },
    Error { code: String, stage: &'static str },
}

/// 进程内流式 TTS 线程句柄（通过有界队列与可靠代次信号控制生命周期）。
pub(super) struct TtsStreamHandle {
    cmd_queue: Arc<Mutex<TtsCmdQueue>>,
    cmd_notify: Arc<Notify>,
    out_queue: Arc<TtsOutQueue>,
    signal_tx: watch::Sender<TtsSignal>,
    dropped_out: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl TtsStreamHandle {
    /// 启动流式 TTS 工作线程；按 `config` 在构造期绑定唯一后端。
    pub(super) fn spawn(config: VoiceTtsConfig) -> Self {
        let cmd_queue = Arc::new(Mutex::new(TtsCmdQueue::new()));
        let cmd_notify = Arc::new(Notify::new());
        let out_queue = Arc::new(TtsOutQueue::new());
        let (signal_tx, signal_rx) = watch::channel(TtsSignal {
            generation: 1,
            shutdown: false,
        });
        let dropped_out = Arc::new(AtomicU64::new(0));

        let q_worker = Arc::clone(&cmd_queue);
        let notify_worker = Arc::clone(&cmd_notify);
        let out_worker = Arc::clone(&out_queue);
        let dropped_worker = Arc::clone(&dropped_out);
        let thread = std::thread::spawn(move || {
            run_worker(
                config,
                q_worker,
                notify_worker,
                out_worker,
                signal_rx,
                dropped_worker,
            );
        });
        Self {
            cmd_queue,
            cmd_notify,
            out_queue,
            signal_tx,
            dropped_out,
            thread: Some(thread),
        }
    }

    /// 异步触发预热建连，返回接收建连耗时（ms）的通道；供 `DuplexVoiceTransport` 与 ASR 并行预热。
    pub(super) fn start_warmup(&self) -> Option<std::sync::mpsc::Receiver<Result<u64, ()>>> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let accepted = {
            let mut q = self
                .cmd_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.push_control(TtsCommand::Warmup(reply_tx))
        };
        if !accepted {
            return None;
        }
        self.cmd_notify.notify_one();
        Some(reply_rx)
    }

    /// 预热建连，返回建连耗时（ms）；失败不阻断 ASR，返回 `Err(())` 降级。
    #[cfg(test)]
    pub(super) fn warmup(&self, timeout: Duration) -> Result<u64, ()> {
        let Some(reply_rx) = self.start_warmup() else {
            return Err(());
        };
        reply_rx.recv_timeout(timeout).unwrap_or(Err(()))
    }

    /// 下发一句文本开始或继续本轮流式合成（首句可携带语气/情绪控制提示）。
    ///
    /// 返回 `false` 表示有界命令队列拒绝该句；调用方必须显式上报合成失败，不能静默等待。
    pub(super) fn speak(&self, epoch: u32, text: String, style: Option<String>) -> bool {
        let generation = self.signal_tx.borrow().generation;
        let accepted = {
            let mut q = self
                .cmd_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.push_bounded(TtsCommand::Speak {
                epoch,
                text,
                style,
                generation,
            })
        };
        if accepted {
            self.cmd_notify.notify_one();
        }
        accepted
    }

    /// 告知后台本轮文本句已全部推完，等待所有下行音频产出后发 `AudioEnd`。
    pub(super) fn finish_turn(&self, epoch: u32) -> bool {
        let generation = self.signal_tx.borrow().generation;
        let accepted = {
            let mut q = self
                .cmd_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.push_control(TtsCommand::FinishTurn { epoch, generation })
        };
        if accepted {
            self.cmd_notify.notify_one();
        }
        accepted
    }

    /// 请求合成或从内存缓存发送一条慢工具口语 `cue`。
    pub(super) fn cue_speak(&self, cue_id: u32, kind: String, text: String) {
        let generation = self.signal_tx.borrow().generation;
        let accepted = {
            let mut q = self
                .cmd_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.push_bounded(TtsCommand::CueSpeak {
                cue_id,
                kind,
                text,
                generation,
            })
        };
        if accepted {
            self.cmd_notify.notify_one();
        }
    }

    /// 立即作废当前轮次并通知后台中断合成。
    pub(super) fn cancel(&self) {
        let mut next_gen = 0u64;
        self.signal_tx.send_modify(|signal| {
            signal.generation = signal.generation.wrapping_add(1);
            next_gen = signal.generation;
        });
        {
            let mut q = self
                .cmd_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.purge_stale(next_gen);
            let _ = q.push_control(TtsCommand::Cancel);
        }
        self.out_queue.clear_pending();
        self.cmd_notify.notify_one();
    }

    /// 非阻塞拉取一帧下行事件。
    pub(super) fn try_recv(&self) -> Option<TtsStreamEvent> {
        self.out_queue.try_recv()
    }

    /// 带超时等待一帧下行事件。
    pub(super) fn recv_timeout(&self, timeout: Duration) -> Option<TtsStreamEvent> {
        self.out_queue.recv_timeout(timeout)
    }

    fn shutdown_inner(&mut self) {
        // 下行队列因满载丢弃的块数只在收口时落一次日志：这是判断背压是否影响播放的观测口径。
        let dropped = self.dropped_out.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            axon_logger::warning(&format!("语音下行队列满载丢弃 {dropped} 块音频"));
        }
        self.signal_tx.send_modify(|signal| {
            signal.generation = signal.generation.wrapping_add(1);
            signal.shutdown = true;
        });
        {
            let mut q = self
                .cmd_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.closed = true;
            q.items.clear();
            q.speak_count = 0;
        }
        self.cmd_notify.notify_one();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }

    /// 关闭后台线程并回收资源。
    pub(super) fn shutdown(mut self) {
        self.shutdown_inner();
    }
}

impl Drop for TtsStreamHandle {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

struct WorkerState {
    pool: BackendPool,
    cue_cache: HashMap<String, Vec<u8>>,
    cue_order: VecDeque<String>,
    cmd_queue: Arc<Mutex<TtsCmdQueue>>,
    cmd_notify: Arc<Notify>,
    signal_rx: watch::Receiver<TtsSignal>,
    emit: StreamEmit,
    stashed: Option<TtsCommand>,
    aborted_epoch: Option<u32>,
}

fn run_worker(
    config: VoiceTtsConfig,
    cmd_queue: Arc<Mutex<TtsCmdQueue>>,
    cmd_notify: Arc<Notify>,
    out_queue: Arc<TtsOutQueue>,
    signal_rx: watch::Receiver<TtsSignal>,
    dropped_out: Arc<AtomicU64>,
) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        out_queue.close();
        return;
    };
    let mut state = WorkerState {
        pool: BackendPool::new(config),
        cue_cache: HashMap::new(),
        cue_order: VecDeque::new(),
        cmd_queue,
        cmd_notify,
        signal_rx,
        emit: StreamEmit::new(Arc::clone(&out_queue), dropped_out),
        stashed: None,
        aborted_epoch: None,
    };
    runtime.block_on(async {
        loop {
            let cmd = match state.stashed.take() {
                Some(cmd) => Some(cmd),
                None => {
                    let mut sig = state.signal_rx.clone();
                    recv_cmd(&state.cmd_queue, &state.cmd_notify, &mut sig).await
                }
            };
            let Some(cmd) = cmd else { break };
            match cmd {
                TtsCommand::Warmup(reply) => {
                    let result = state.pool.warmup(&mut state.signal_rx).await;
                    let _ = reply.send(result);
                }
                TtsCommand::Speak {
                    epoch,
                    text,
                    style,
                    generation,
                } => {
                    if state.signal_rx.borrow().shutdown
                        || generation != state.signal_rx.borrow().generation
                        || state.aborted_epoch == Some(epoch)
                    {
                        continue;
                    }
                    state.aborted_epoch = None;
                    let (keep_running, early_aborted) =
                        run_turn(&mut state, epoch, generation, text, style).await;
                    if early_aborted {
                        state.aborted_epoch = Some(epoch);
                    }
                    if !keep_running {
                        break;
                    }
                }
                TtsCommand::FinishTurn { epoch, generation } => {
                    if state.aborted_epoch == Some(epoch) {
                        continue;
                    }
                    let cur = *state.signal_rx.borrow();
                    if !cur.shutdown && generation == cur.generation {
                        state.emit.send_control(TtsStreamEvent::AudioEnd { epoch });
                    }
                }
                TtsCommand::CueSpeak {
                    cue_id,
                    kind,
                    text,
                    generation,
                } => {
                    let cur = *state.signal_rx.borrow();
                    if cur.shutdown || generation != cur.generation {
                        continue;
                    }
                    handle_cue(&mut state, cue_id, &kind, &text, generation).await;
                }
                TtsCommand::Cancel => {}
            }
        }
        state.pool.close().await;
    });
    out_queue.close();
}

async fn run_turn(
    state: &mut WorkerState,
    epoch: u32,
    generation: u64,
    first_text: String,
    first_style: Option<String>,
) -> (bool, bool) {
    state.emit.reset();
    let mut session = match state
        .pool
        .open_turn(
            &first_text,
            first_style.as_deref(),
            generation,
            &mut state.signal_rx,
        )
        .await
    {
        Ok(session) => session,
        Err("cancelled") => {
            state.emit.send_control(TtsStreamEvent::AudioEnd { epoch });
            return (!state.signal_rx.borrow().shutdown, true);
        }
        Err(code) => {
            state.emit.send_error_once(code, "speaking");
            state.emit.send_control(TtsStreamEvent::AudioEnd { epoch });
            return (!state.signal_rx.borrow().shutdown, true);
        }
    };

    let now = tokio::time::Instant::now();
    let max_deadline = now + MAX_TURN_SYNTH_DURATION;
    let mut idle_deadline = (now + STREAM_IDLE_TIMEOUT).min(max_deadline);
    let mut text_finished = false;
    let mut seq = 0u32;
    let mut keep_running = !state.signal_rx.borrow().shutdown;
    let mut reusable = false;
    let mut early_aborted = true;
    let mut cancel_rx = state.signal_rx.clone();
    let mut cmd_signal_rx = state.signal_rx.clone();

    loop {
        let cur = *cancel_rx.borrow();
        if cur.shutdown {
            keep_running = false;
            break;
        }
        if cur.generation != generation {
            state.emit.send_control(TtsStreamEvent::AudioEnd { epoch });
            break;
        }
        let remaining = idle_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            state.emit.send_error_once("tts_failed", "speaking");
            state.emit.send_control(TtsStreamEvent::AudioEnd { epoch });
            break;
        }
        tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx, generation) => {
                keep_running = !cancel_rx.borrow().shutdown;
                break;
            }
            _ = tokio::time::sleep(remaining) => {
                state.emit.send_error_once("tts_failed", "speaking");
                state.emit.send_control(TtsStreamEvent::AudioEnd { epoch });
                break;
            }
            event = session.next_event() => match event {
                BackendEvent::Audio(chunk) => {
                    idle_deadline = (tokio::time::Instant::now() + STREAM_IDLE_TIMEOUT).min(max_deadline);
                    state.emit.push_pcm(epoch, &chunk, &mut seq);
                }
                BackendEvent::Finished => {
                    state.emit.flush_pcm(epoch, &mut seq);
                    if !state.emit.produced_audio() {
                        state.emit.send_error_once("tts_failed", "speaking");
                    }
                    state.emit.send_control(TtsStreamEvent::AudioEnd { epoch });
                    reusable = text_finished;
                    early_aborted = false;
                    break;
                }
                BackendEvent::Failed => {
                    state.emit.send_error_once("tts_failed", "speaking");
                    state.emit.send_control(TtsStreamEvent::AudioEnd { epoch });
                    break;
                }
                BackendEvent::Closed => {
                    state.emit.flush_pcm(epoch, &mut seq);
                    state.emit.send_error_once("tts_failed", "speaking");
                    state.emit.send_control(TtsStreamEvent::AudioEnd { epoch });
                    break;
                }
            },
            cmd = recv_cmd(&state.cmd_queue, &state.cmd_notify, &mut cmd_signal_rx), if !text_finished => match cmd {
                Some(TtsCommand::Speak { epoch: e, text, generation: g, .. }) if e == epoch && g == generation => {
                    idle_deadline = (tokio::time::Instant::now() + STREAM_IDLE_TIMEOUT).min(max_deadline);
                    if session.send_text(&text).await.is_err() {
                        state.emit.send_error_once("tts_failed", "speaking");
                        state.emit.send_control(TtsStreamEvent::AudioEnd { epoch });
                        break;
                    }
                }
                Some(TtsCommand::FinishTurn { epoch: e, generation: g }) if e == epoch && g == generation => {
                    text_finished = true;
                    idle_deadline = (tokio::time::Instant::now() + STREAM_IDLE_TIMEOUT).min(max_deadline);
                    if session.send_finish().await.is_err() {
                        state.emit.send_error_once("tts_failed", "speaking");
                        state.emit.send_control(TtsStreamEvent::AudioEnd { epoch });
                        break;
                    }
                }
                Some(other @ TtsCommand::Speak { .. }) => {
                    state.stashed = Some(other);
                    text_finished = true;
                    let _ = session.send_finish().await;
                }
                Some(TtsCommand::Cancel) => break,
                None => {
                    keep_running = false;
                    break;
                }
                Some(TtsCommand::Warmup(reply)) => { let _ = reply.send(Ok(0)); }
                Some(TtsCommand::FinishTurn { .. } | TtsCommand::CueSpeak { .. }) => {}
            }
        }
    }
    state.emit.reset();
    session
        .recycle(&mut state.pool, reusable && keep_running)
        .await;
    (keep_running, early_aborted)
}

async fn handle_cue(state: &mut WorkerState, cue_id: u32, kind: &str, text: &str, generation: u64) {
    let cache_key = format!("{kind}\0{text}");
    if let Some(cached) = state.cue_cache.get(&cache_key) {
        state.emit.emit_cue_chunks(cue_id, cached);
        return;
    }
    // 队列里已有正式回复等待朗读时跳过冷合成 `cue`，避免阻塞正式回复首包。
    let has_pending_speak = {
        let q = state
            .cmd_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.has_speak()
    };
    if has_pending_speak {
        return;
    }
    let synthesized = state
        .pool
        .synth_cue_16k(text, generation, &mut state.signal_rx)
        .await;
    let cur = *state.signal_rx.borrow();
    if cur.shutdown || cur.generation != generation {
        return;
    }
    if let Ok(pcm) = synthesized
        && !pcm.is_empty()
    {
        if !state.cue_cache.contains_key(&cache_key) {
            if state.cue_order.len() >= MAX_CUE_CACHE_ENTRIES
                && let Some(evicted) = state.cue_order.pop_front()
            {
                state.cue_cache.remove(&evicted);
            }
            state.cue_order.push_back(cache_key.clone());
        }
        state.cue_cache.insert(cache_key, pcm.clone());
        let cached = u32::try_from(state.cue_cache.len()).unwrap_or(u32::MAX);
        state
            .emit
            .send_control(TtsStreamEvent::CueStatus { cached });
        state.emit.emit_cue_chunks(cue_id, &pcm);
    }
}

#[cfg(test)]
#[path = "voice_tts_stream_tests.rs"]
mod tests;
