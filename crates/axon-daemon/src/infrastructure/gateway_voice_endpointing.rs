//! 语音 `partial` 停滞自动定稿守卫与句末收尾尾音抑制。
//!
//! 职责：
//! 1. 当连续对话开启且云端 VAD 因环境底噪长时间不判停、导致同一非空 `partial` 停滞超过
//!    `stagnant_partial_timeout(end_silence_ms)` 时，自动触发 `end_utterance` 推进定稿；
//! 2. 在主动 `Stop` 或停滞自动触发 `end_utterance` 之后、尚未收到 `Final`（或超过
//!    `FLUSH_GUARD_TIMEOUT`）的窗口期内屏蔽在途尾音，避免重复开启新识别任务冲掉收尾结果。

use std::time::{Duration, Instant};

use axon_voice_bridge::{BridgeError, HostTransport, VoiceBridge, VoiceEvent};

use super::gateway_voice_metrics::VoiceMetrics;
use super::gateway_voice_out_frames::{error_json, error_json_with_family, event_out};
use super::gateway_voice_worker::{
    ASR_BYTES_PER_SAMPLE, ASR_SAMPLE_RATE_HZ, VoiceOut, VoiceOutSender,
};

const DEFAULT_END_SILENCE_MS: u32 = 1_100;
const STAGNANT_GRACE_MS: u64 = 1_200;
const MIN_STAGNANT_TIMEOUT_MS: u64 = 2_000;
const MAX_STAGNANT_TIMEOUT_MS: u64 = 4_500;
const FLUSH_GUARD_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingPartial {
    utterance_seq: u32,
    text: String,
    last_changed_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FlushingState {
    utterance_seq: u32,
    started_at: Instant,
}

/// 由 ASR 句末静音判停阈值推导「连续对话停滞 `partial` 自动收口」等待时长。
#[must_use]
pub(super) fn stagnant_partial_timeout(end_silence_ms: u32) -> Duration {
    let base = u64::from(end_silence_ms).clamp(400, 3_000);
    Duration::from_millis(
        (base + STAGNANT_GRACE_MS).clamp(MIN_STAGNANT_TIMEOUT_MS, MAX_STAGNANT_TIMEOUT_MS),
    )
}

/// 工作线程侧的停滞 `partial` 自动定稿守卫与句末收尾尾音保护。
#[derive(Debug, Clone)]
pub(super) struct PartialEndpointGuard {
    enabled: bool,
    stagnant_timeout: Duration,
    pending: Option<PendingPartial>,
    flushing: Option<FlushingState>,
}

impl PartialEndpointGuard {
    /// 构造守卫；`enabled` 仅在连续对话模式下为真，`end_silence_ms` 为 0 时回落默认值。
    #[must_use]
    pub(super) fn new(enabled: bool, end_silence_ms: u32) -> Self {
        let effective_silence = if end_silence_ms == 0 {
            DEFAULT_END_SILENCE_MS
        } else {
            end_silence_ms
        };
        Self {
            enabled,
            stagnant_timeout: stagnant_partial_timeout(effective_silence),
            pending: None,
            flushing: None,
        }
    }

    /// 记录一条 `partial`：仅当文本内容或句序号发生变化时才刷新停滞计时器。
    pub(super) fn on_partial(&mut self, utterance_seq: u32, text: &str, now: Instant) {
        if !self.enabled {
            return;
        }
        let trimmed = text.trim();
        if trimmed.is_empty()
            || self
                .flushing
                .is_some_and(|state| state.utterance_seq == utterance_seq)
        {
            return;
        }
        if let Some(current) = self.pending.as_ref()
            && current.utterance_seq == utterance_seq
            && current.text == trimmed
        {
            return;
        }
        self.pending = Some(PendingPartial {
            utterance_seq,
            text: trimmed.to_owned(),
            last_changed_at: now,
        });
    }

    /// 显式 `Stop` 发送后进入收尾窗口，清理暂存的 `partial` 并短暂屏蔽在途尾音。
    pub(super) fn on_manual_stop(&mut self, utterance_seq: u32, now: Instant) {
        self.pending = None;
        self.flushing = Some(FlushingState {
            utterance_seq,
            started_at: now,
        });
    }

    /// 收到 `Final`、取消或进入播报阶段时清空停滞状态与尾音屏蔽。
    pub(super) fn reset(&mut self) {
        self.pending = None;
        self.flushing = None;
    }

    /// 若当前 `partial` 停滞超过阈值，返回应触发 `end_utterance` 的句序号并进入收尾屏蔽。
    pub(super) fn take_due_flush(&mut self, now: Instant) -> Option<u32> {
        if !self.enabled {
            return None;
        }
        let pending = self.pending.as_ref()?;
        if self
            .flushing
            .is_some_and(|state| state.utterance_seq == pending.utterance_seq)
        {
            return None;
        }
        if now.saturating_duration_since(pending.last_changed_at) < self.stagnant_timeout {
            return None;
        }
        let seq = pending.utterance_seq;
        self.pending = None;
        self.flushing = Some(FlushingState {
            utterance_seq: seq,
            started_at: now,
        });
        Some(seq)
    }

    /// 收尾等 `Final` 期间跳过在途尾音；超过 `FLUSH_GUARD_TIMEOUT` 自动放行以免永久屏蔽麦克风。
    pub(super) fn should_suppress_audio(&mut self, now: Instant) -> bool {
        let Some(state) = self.flushing else {
            return false;
        };
        if now.saturating_duration_since(state.started_at) >= FLUSH_GUARD_TIMEOUT {
            self.flushing = None;
            return false;
        }
        true
    }
}

/// 工作线程轮询计量状态。
#[derive(Default)]
pub(super) struct WorkerPollState {
    pub(super) utterance_pcm_bytes: usize,
    pub(super) utterance_wait_started: Option<Instant>,
    pub(super) speak_wait_started: Option<Instant>,
    pub(super) downlink_failure_epoch: u32,
}

/// 上报桥接执行错误（与控制命令失败口径一致）。
pub(super) fn report_bridge_error(
    error: &BridgeError,
    out: &VoiceOutSender,
    metrics: &VoiceMetrics,
) {
    let code = match error {
        BridgeError::Transport(_) => "provider_unavailable",
        _ => "protocol_sequence",
    };
    metrics.record_error(code);
    out.send_control(VoiceOut::Text(error_json(code, "listening")));
}

/// 分发一条从 `VoiceBridge` 收到的下行事件并维护停滞守卫与延迟指标。
pub(super) fn handle_bridge_event(
    event: VoiceEvent,
    out: &VoiceOutSender,
    metrics: &VoiceMetrics,
    endpoint_guard: &mut PartialEndpointGuard,
    poll_state: &mut WorkerPollState,
) {
    let handle_started = Instant::now();
    match &event {
        VoiceEvent::Partial(partial) => {
            endpoint_guard.on_partial(partial.utterance_seq, &partial.text, Instant::now());
        }
        VoiceEvent::Final(_) => {
            endpoint_guard.reset();
            if let Some(started) = poll_state.utterance_wait_started.take() {
                let audio_secs = poll_state.utterance_pcm_bytes as f64
                    / (ASR_SAMPLE_RATE_HZ * ASR_BYTES_PER_SAMPLE);
                if audio_secs > 0.0 {
                    metrics.set_rtf(started.elapsed().as_secs_f64() / audio_secs);
                }
            }
            poll_state.utterance_pcm_bytes = 0;
        }
        VoiceEvent::Audio { .. } => {
            if let Some(started) = poll_state.speak_wait_started.take() {
                let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                metrics.record_first_audio(micros);
            }
        }
        _ => {}
    }
    if let Some(voice_out) = event_out(event) {
        if let VoiceOut::Audio { epoch, .. } = &voice_out {
            let epoch = *epoch;
            if !out.send_audio(voice_out) && epoch != poll_state.downlink_failure_epoch {
                poll_state.downlink_failure_epoch = epoch;
                metrics.record_error("tts_failed");
                out.send_control(VoiceOut::Text(error_json_with_family(
                    "tts_failed",
                    "speaking",
                    Some("tts"),
                )));
            }
        } else if matches!(voice_out, VoiceOut::CueAudio { .. }) {
            let _ = out.send_audio(voice_out);
        } else {
            out.send_control(voice_out);
        }
    }
    let frame_us = u64::try_from(handle_started.elapsed().as_micros()).unwrap_or(u64::MAX);
    metrics.record_frame_latency(frame_us);
}

/// 检查是否到达停滞 `partial` 自动收口时机，触发 `end_utterance` 并抢先排空已产出事件；返回 `false` 表示桥异常需退出线程。
pub(super) fn flush_stagnant_partial<T: HostTransport>(
    bridge: &mut VoiceBridge<T>,
    out: &VoiceOutSender,
    metrics: &VoiceMetrics,
    endpoint_guard: &mut PartialEndpointGuard,
    poll_state: &mut WorkerPollState,
) -> bool {
    let Some(seq) = endpoint_guard.take_due_flush(Instant::now()) else {
        return true;
    };
    poll_state.utterance_wait_started = Some(Instant::now());
    if let Err(error) = bridge.end_utterance(seq) {
        report_bridge_error(&error, out, metrics);
        return false;
    }
    for _ in 0..8 {
        match bridge.poll(Duration::from_millis(1)) {
            Ok(Some(event)) => handle_bridge_event(event, out, metrics, endpoint_guard, poll_state),
            Ok(None) => break,
            Err(_) => {
                metrics.record_error("worker_crashed");
                out.send_control(VoiceOut::Text(error_json("worker_crashed", "worker")));
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stagnant_partial_timeout_clamps_expected_range() {
        assert_eq!(stagnant_partial_timeout(400), Duration::from_millis(2_000));
        assert_eq!(
            stagnant_partial_timeout(1_100),
            Duration::from_millis(2_300)
        );
        assert_eq!(
            stagnant_partial_timeout(3_000),
            Duration::from_millis(4_200)
        );
    }

    #[test]
    fn disabled_guard_never_flushes_but_manual_stop_suppresses_trailing_audio() {
        let now = Instant::now();
        let mut guard = PartialEndpointGuard::new(false, 1_100);
        guard.on_partial(1, "你好", now);
        assert_eq!(guard.take_due_flush(now + Duration::from_secs(10)), None);
        assert!(!guard.should_suppress_audio(now));

        guard.on_manual_stop(1, now);
        assert!(guard.should_suppress_audio(now + Duration::from_secs(1)));
        assert!(!guard.should_suppress_audio(now + FLUSH_GUARD_TIMEOUT));
    }

    #[test]
    fn repeated_identical_partial_does_not_refresh_timer_and_flushes_once() {
        let t0 = Instant::now();
        let mut guard = PartialEndpointGuard::new(true, 1_100);
        guard.on_partial(1, "现在几点", t0);
        // 重复相同文本不会续命。
        guard.on_partial(1, "  现在几点 ", t0 + Duration::from_millis(1_500));
        assert_eq!(
            guard.take_due_flush(t0 + Duration::from_millis(2_200)),
            None
        );
        assert_eq!(
            guard.take_due_flush(t0 + Duration::from_millis(2_300)),
            Some(1)
        );
        assert!(guard.should_suppress_audio(t0 + Duration::from_millis(2_400)));
        // 同一句序号不重复触发。
        guard.on_partial(1, "现在几点了", t0 + Duration::from_millis(2_500));
        assert_eq!(
            guard.take_due_flush(t0 + Duration::from_millis(6_000)),
            None
        );
    }

    #[test]
    fn changed_partial_resets_timer_and_reset_clears_flush_suppression() {
        let t0 = Instant::now();
        let mut guard = PartialEndpointGuard::new(true, 1_100);
        guard.on_partial(1, "现在", t0);
        guard.on_partial(1, "现在几点", t0 + Duration::from_millis(1_500));
        assert_eq!(
            guard.take_due_flush(t0 + Duration::from_millis(2_500)),
            None
        );
        assert_eq!(
            guard.take_due_flush(t0 + Duration::from_millis(3_800)),
            Some(1)
        );
        assert!(guard.should_suppress_audio(t0 + Duration::from_millis(4_000)));
        guard.reset();
        assert!(!guard.should_suppress_audio(t0 + Duration::from_millis(4_000)));
        assert_eq!(
            guard.take_due_flush(t0 + Duration::from_millis(10_000)),
            None
        );
    }

    #[test]
    fn flush_audio_suppression_expires_after_timeout() {
        let t0 = Instant::now();
        let mut guard = PartialEndpointGuard::new(true, 1_100);
        guard.on_partial(1, "现在几点", t0);
        assert_eq!(
            guard.take_due_flush(t0 + Duration::from_millis(2_300)),
            Some(1)
        );
        let flush_at = t0 + Duration::from_millis(2_300);
        assert!(guard.should_suppress_audio(flush_at + Duration::from_millis(4_900)));
        assert!(!guard.should_suppress_audio(flush_at + Duration::from_millis(5_000)));
    }
}
