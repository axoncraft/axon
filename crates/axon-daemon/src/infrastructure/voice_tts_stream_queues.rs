//! 流式 TTS 有界命令与下行事件队列，以及 24k -> 16k 块切分发射器。
//!
//! 从 `voice_tts_stream.rs` 拆出以保证控制指令（`FinishTurn`/`Warmup`/`Cancel`/
//! `AudioEnd`/`Error`）永不被音频帧或积压队列丢弃，且 `shutdown`/`Drop` 零死锁。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, watch};

use super::super::voice_pcm_resample::Resampler24kTo16k;
use super::TtsStreamEvent;

const TTS_CMD_CAPACITY: usize = 256;
const TTS_OUT_CAPACITY: usize = 64;
/// 下行对话/cue PCM 固定切块上限：6,400 B 约 200 ms（16 kHz 单声道 s16le）。
const PCM_CHUNK_BYTES: usize = 6_400;

/// 代次与关闭信号：level-triggered 广播，避免 `Notify::notify_waiters` 丢唤醒。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TtsSignal {
    pub(super) generation: u64,
    pub(super) shutdown: bool,
}

pub(super) async fn wait_cancelled(signal_rx: &mut watch::Receiver<TtsSignal>, generation: u64) {
    let _ = signal_rx
        .wait_for(|signal| signal.shutdown || signal.generation != generation)
        .await;
}

pub(super) async fn wait_shutdown(signal_rx: &mut watch::Receiver<TtsSignal>) {
    let _ = signal_rx.wait_for(|signal| signal.shutdown).await;
}

pub(super) enum TtsCommand {
    Warmup(std::sync::mpsc::Sender<Result<u64, ()>>),
    Speak {
        epoch: u32,
        text: String,
        style: Option<String>,
        generation: u64,
    },
    FinishTurn {
        epoch: u32,
        generation: u64,
    },
    CueSpeak {
        cue_id: u32,
        kind: String,
        text: String,
        generation: u64,
    },
    Cancel,
}

impl TtsCommand {
    fn is_audio_payload(&self) -> bool {
        matches!(self, Self::Speak { .. } | Self::CueSpeak { .. })
    }

    fn stale_for_generation(&self, current_gen: u64) -> bool {
        match self {
            Self::Speak { generation, .. }
            | Self::FinishTurn { generation, .. }
            | Self::CueSpeak { generation, .. } => *generation < current_gen,
            Self::Warmup(_) | Self::Cancel => false,
        }
    }
}

pub(super) struct TtsCmdQueue {
    pub(super) items: VecDeque<TtsCommand>,
    pub(super) speak_count: usize,
    pub(super) closed: bool,
}

impl TtsCmdQueue {
    pub(super) fn new() -> Self {
        Self {
            items: VecDeque::new(),
            speak_count: 0,
            closed: false,
        }
    }

    pub(super) fn push_bounded(&mut self, cmd: TtsCommand) -> bool {
        if self.closed || self.speak_count >= TTS_CMD_CAPACITY {
            return false;
        }
        self.speak_count += 1;
        self.items.push_back(cmd);
        true
    }

    pub(super) fn push_control(&mut self, cmd: TtsCommand) -> bool {
        if self.closed {
            return false;
        }
        self.items.push_back(cmd);
        true
    }

    pub(super) fn pop_front(&mut self) -> Option<TtsCommand> {
        let cmd = self.items.pop_front()?;
        if cmd.is_audio_payload() {
            self.speak_count = self.speak_count.saturating_sub(1);
        }
        Some(cmd)
    }

    pub(super) fn purge_stale(&mut self, current_gen: u64) {
        self.items
            .retain(|cmd| !cmd.stale_for_generation(current_gen));
        self.speak_count = self
            .items
            .iter()
            .filter(|cmd| cmd.is_audio_payload())
            .count();
    }

    pub(super) fn has_speak(&self) -> bool {
        self.items
            .iter()
            .any(|cmd| matches!(cmd, TtsCommand::Speak { .. }))
    }
}

pub(super) async fn recv_cmd(
    cmd_queue: &Mutex<TtsCmdQueue>,
    cmd_notify: &Notify,
    signal_rx: &mut watch::Receiver<TtsSignal>,
) -> Option<TtsCommand> {
    loop {
        if signal_rx.borrow().shutdown {
            return None;
        }
        {
            let mut q = cmd_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if q.closed {
                return None;
            }
            if let Some(cmd) = q.pop_front() {
                return Some(cmd);
            }
        }
        tokio::select! {
            biased;
            _ = wait_shutdown(signal_rx) => return None,
            _ = cmd_notify.notified() => {}
        }
    }
}

struct TtsOutState {
    events: VecDeque<TtsStreamEvent>,
    audio_count: usize,
    closed: bool,
}

pub(super) struct TtsOutQueue {
    state: Mutex<TtsOutState>,
    cvar: Condvar,
}

impl TtsOutQueue {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(TtsOutState {
                events: VecDeque::new(),
                audio_count: 0,
                closed: false,
            }),
            cvar: Condvar::new(),
        }
    }

    /// 推入一帧下行音频；队列满时丢弃并返回 `false`，由上层显式上报失败。
    pub(super) fn push_audio(&self, event: TtsStreamEvent, dropped_out: &AtomicU64) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed || guard.audio_count >= TTS_OUT_CAPACITY {
            dropped_out.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        guard.audio_count += 1;
        guard.events.push_back(event);
        self.cvar.notify_one();
        true
    }

    pub(super) fn push_control(&self, event: TtsStreamEvent) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed {
            return;
        }
        guard.events.push_back(event);
        self.cvar.notify_one();
    }

    fn pop_event(guard: &mut TtsOutState) -> Option<TtsStreamEvent> {
        let ev = guard.events.pop_front()?;
        if matches!(
            ev,
            TtsStreamEvent::Audio { .. } | TtsStreamEvent::CueAudio { .. }
        ) {
            guard.audio_count = guard.audio_count.saturating_sub(1);
        }
        Some(ev)
    }

    pub(super) fn try_recv(&self) -> Option<TtsStreamEvent> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::pop_event(&mut guard)
    }

    pub(super) fn recv_timeout(&self, timeout: Duration) -> Option<TtsStreamEvent> {
        let deadline = Instant::now() + timeout;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(ev) = Self::pop_event(&mut guard) {
                return Some(ev);
            }
            if guard.closed {
                return None;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let (next, res) = self
                .cvar
                .wait_timeout(guard, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next;
            if res.timed_out() && guard.events.is_empty() {
                return None;
            }
        }
    }

    pub(super) fn close(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.closed = true;
        self.cvar.notify_all();
    }

    /// 清空尚未被消费的待下发音频与控制事件（打断时防旧轮残余跨轮泄漏）。
    pub(super) fn clear_pending(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.events.clear();
        guard.audio_count = 0;
    }
}

pub(super) struct StreamEmit {
    out: Arc<TtsOutQueue>,
    dropped_out: Arc<AtomicU64>,
    resampler: Resampler24kTo16k,
    scratch_16k: Vec<u8>,
    chunk_acc: Vec<u8>,
    read_offset: usize,
    produced_pcm_bytes: u64,
    failure_reported: bool,
}

impl StreamEmit {
    pub(super) fn new(out: Arc<TtsOutQueue>, dropped_out: Arc<AtomicU64>) -> Self {
        Self {
            out,
            dropped_out,
            resampler: Resampler24kTo16k::new(),
            scratch_16k: Vec::with_capacity(PCM_CHUNK_BYTES * 2),
            chunk_acc: Vec::with_capacity(PCM_CHUNK_BYTES * 2),
            read_offset: 0,
            produced_pcm_bytes: 0,
            failure_reported: false,
        }
    }

    pub(super) fn reset(&mut self) {
        self.resampler.reset();
        self.scratch_16k.clear();
        self.chunk_acc.clear();
        self.read_offset = 0;
        self.produced_pcm_bytes = 0;
        self.failure_reported = false;
    }

    pub(super) fn push_pcm(&mut self, epoch: u32, raw_24k: &[u8], seq: &mut u32) {
        self.resampler.push_into(raw_24k, &mut self.scratch_16k);
        self.chunk_acc.extend_from_slice(&self.scratch_16k);
        self.drain_full_chunks(epoch, seq);
    }

    pub(super) fn flush_pcm(&mut self, epoch: u32, seq: &mut u32) {
        self.resampler.flush_into(&mut self.scratch_16k);
        self.chunk_acc.extend_from_slice(&self.scratch_16k);
        self.drain_full_chunks(epoch, seq);
        if !self.chunk_acc.is_empty() {
            *seq = seq.saturating_add(1);
            let pcm = self.chunk_acc.clone();
            self.chunk_acc.clear();
            self.read_offset = 0;
            self.send_audio(TtsStreamEvent::Audio {
                epoch,
                seq: *seq,
                pcm,
            });
        }
    }

    fn drain_full_chunks(&mut self, epoch: u32, seq: &mut u32) {
        while self.chunk_acc.len().saturating_sub(self.read_offset) >= PCM_CHUNK_BYTES {
            let end = self.read_offset + PCM_CHUNK_BYTES;
            let pcm = self.chunk_acc[self.read_offset..end].to_vec();
            self.read_offset = end;
            *seq = seq.saturating_add(1);
            self.send_audio(TtsStreamEvent::Audio {
                epoch,
                seq: *seq,
                pcm,
            });
        }
        if self.read_offset > 0 {
            let remaining = self.chunk_acc.len() - self.read_offset;
            if remaining == 0 {
                self.chunk_acc.clear();
            } else {
                self.chunk_acc.copy_within(self.read_offset.., 0);
                self.chunk_acc.truncate(remaining);
            }
            self.read_offset = 0;
        }
    }

    pub(super) fn emit_cue_chunks(&mut self, cue_id: u32, pcm_16k: &[u8]) {
        for (idx, chunk) in pcm_16k.chunks(PCM_CHUNK_BYTES).enumerate() {
            let seq = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            self.send_audio(TtsStreamEvent::CueAudio {
                cue_id,
                seq,
                pcm: chunk.to_vec(),
            });
        }
    }

    fn send_audio(&mut self, event: TtsStreamEvent) {
        let conversation_audio = matches!(event, TtsStreamEvent::Audio { .. });
        if conversation_audio && let TtsStreamEvent::Audio { pcm, .. } = &event {
            self.produced_pcm_bytes = self.produced_pcm_bytes.saturating_add(pcm.len() as u64);
        }
        let accepted = self.out.push_audio(event, &self.dropped_out);
        if !accepted && conversation_audio {
            self.send_error_once("tts_failed", "speaking");
        }
    }

    /// 本轮是否已经产出过对话音频；用于区分「正常零句未朗读」与「已朗读却完全没有 PCM」。
    pub(super) fn produced_audio(&self) -> bool {
        self.produced_pcm_bytes > 0
    }

    /// 每轮最多上报一次合成失败，避免异常流或丢帧洪泛把错误帧挤满下行。
    pub(super) fn send_error_once(&mut self, code: &str, stage: &'static str) {
        if self.failure_reported {
            return;
        }
        self.failure_reported = true;
        self.send_control(TtsStreamEvent::Error {
            code: code.to_owned(),
            stage,
        });
    }

    pub(super) fn send_control(&self, event: TtsStreamEvent) {
        self.out.push_control(event);
    }
}
