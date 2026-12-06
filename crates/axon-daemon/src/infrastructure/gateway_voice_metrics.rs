//! 语音运行指标：会话计数、队列深度、丢弃计数与延迟分位数。
//!
//! 直方图用固定对数桶 + 原子数组：写入无锁、无分配、无扩容，符合 §4.8 P1/P4；
//! 读取时按桶上界折算分位数，精度足够定位抖动，不引第三方 histogram 依赖。

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// 直方图桶数：桶 `i` 覆盖 `[2^i, 2^(i+1))` 微秒，26 桶覆盖 1 µs ~ 67.1 s。
const BUCKETS: usize = 26;

/// 固定对数桶延迟直方图。
///
/// 每个观测只做一次 `fetch_add` 与一次 `fetch_update`，没有锁、没有分配。
#[derive(Debug)]
pub(crate) struct LatencyHistogram {
    buckets: [AtomicU64; BUCKETS],
    count: AtomicU64,
    total_micros: AtomicU64,
    max_micros: AtomicU64,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self {
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            count: AtomicU64::new(0),
            total_micros: AtomicU64::new(0),
            max_micros: AtomicU64::new(0),
        }
    }
}

impl LatencyHistogram {
    /// 记一次观测，单位微秒。
    pub(crate) fn record(&self, micros: u64) {
        let bucket = bucket_of(micros);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.total_micros.fetch_add(micros, Ordering::Relaxed);
        let _ = self
            .max_micros
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                Some(current.max(micros))
            });
    }

    /// 没有观测时输出 `null`：宁可缺字段，也不拿 0 冒充「很快」。
    fn snapshot(&self) -> serde_json::Value {
        let count = self.count.load(Ordering::Relaxed);
        if count == 0 {
            return serde_json::Value::Null;
        }
        serde_json::json!({
            "count": count,
            "meanUs": self.total_micros.load(Ordering::Relaxed) / count,
            "p50Us": self.quantile(0.50),
            "p99Us": self.quantile(0.99),
            "maxUs": self.max_micros.load(Ordering::Relaxed),
        })
    }

    /// 按累计计数落桶估计分位数，返回桶上界。
    fn quantile(&self, quantile: f64) -> u64 {
        let count = self.count.load(Ordering::Relaxed);
        if count == 0 {
            return 0;
        }
        let target = ((count as f64) * quantile).ceil() as u64;
        let max_seen = self.max_micros.load(Ordering::Relaxed);
        let mut seen = 0u64;
        for (index, bucket) in self.buckets.iter().enumerate() {
            seen += bucket.load(Ordering::Relaxed);
            if seen >= target {
                return (1u64 << (index + 1)).min(max_seen);
            }
        }
        max_seen
    }
}

/// 微秒值落到桶下标：`log2` 下取整。
fn bucket_of(micros: u64) -> usize {
    if micros == 0 {
        return 0;
    }
    let index = (u64::BITS - micros.leading_zeros() - 1) as usize;
    index.min(BUCKETS - 1)
}

#[derive(Debug, Default)]
pub(crate) struct VoiceMetrics {
    sessions_started: AtomicU64,
    sessions_active: AtomicU64,
    queue_depth: AtomicU64,
    dropped_frames: AtomicU64,
    dropped_bytes: AtomicU64,
    downlink_dropped_frames: AtomicU64,
    downlink_dropped_bytes: AtomicU64,
    cues_emitted: AtomicU64,
    tts_warmup_ms: AtomicU64,
    rtf_milli: AtomicU64,
    audio_flushed: AtomicU64,
    drain_timeouts: AtomicU64,
    last_error: Mutex<Option<String>>,
    /// 下行事件处理耗时：桥接事件解析与转发。
    frame_latency: LatencyHistogram,
    /// 首片音频耗时：朗读/合成请求到音频就绪。
    first_audio_latency: LatencyHistogram,
    /// 前脑完成的对话轮次计数。
    front_brain_turns: AtomicU64,
    /// 前脑不可用时回退 M3 直投模式的次数。
    front_brain_fallbacks: AtomicU64,
    /// 前脑调用 `handoff_to_agent` 派发主会话异步委派的次数。
    handoff_dispatched: AtomicU64,
    /// `handoff_to_agent` 命中 15 秒语义去重的次数。
    handoff_deduplicated: AtomicU64,
    /// 用户明确要求 `cancel_handoff` 中止主会话委派的次数。
    handoff_cancelled: AtomicU64,
    /// 前脑调用 `answer_question` 口头作答的次数。
    question_answered: AtomicU64,
    /// 前脑触发 `compact_context` 或兜底换窗压缩的次数。
    front_brain_compactions: AtomicU64,
    /// 前脑连接与静态前缀预热发起次数。
    front_brain_prewarms: AtomicU64,
    /// 前脑流式首字延迟（TTFT）分布，单位微秒。
    front_brain_ttft_latency: LatencyHistogram,
    /// 主会话过程句因同轮限流被丢弃的次数。
    announce_dropped: AtomicU64,
}

impl VoiceMetrics {
    pub(crate) fn session_started(&self) {
        self.sessions_started.fetch_add(1, Ordering::Relaxed);
        self.sessions_active.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn session_finished(&self) {
        let prev =
            self.sessions_active
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                    Some(value.saturating_sub(1))
                });
        if prev.is_ok_and(|before| before <= 1) {
            self.queue_depth.store(0, Ordering::Relaxed);
        }
    }

    pub(crate) fn set_queue_depth(&self, depth: u64) {
        self.queue_depth.store(depth, Ordering::Relaxed);
    }

    pub(crate) fn record_drop(&self, frames: u64, bytes: u64) {
        self.dropped_frames.fetch_add(frames, Ordering::Relaxed);
        self.dropped_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(crate) fn record_downlink_drop(&self, frames: u64, bytes: u64) {
        self.downlink_dropped_frames
            .fetch_add(frames, Ordering::Relaxed);
        self.downlink_dropped_bytes
            .fetch_add(bytes, Ordering::Relaxed);
    }

    pub(crate) fn record_cue_emitted(&self) {
        self.cues_emitted.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn set_tts_warmup_ms(&self, ms: u64) {
        self.tts_warmup_ms.store(ms.max(1), Ordering::Relaxed);
    }

    pub(crate) fn set_rtf(&self, rtf: f64) {
        if rtf.is_finite() && rtf >= 0.0 {
            let milli = (rtf * 1_000.0).round();
            self.rtf_milli
                .store(milli.min(u64::MAX as f64) as u64, Ordering::Relaxed);
        }
    }

    pub(crate) fn record_error(&self, code: &str) {
        if let Ok(mut slot) = self.last_error.lock() {
            *slot = Some(code.to_owned());
        }
    }

    pub(crate) fn record_audio_flushed(&self) {
        self.audio_flushed.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_drain_timeout(&self) {
        self.drain_timeouts.fetch_add(1, Ordering::Relaxed);
    }

    /// 记一次下行事件处理耗时。
    pub(crate) fn record_frame_latency(&self, micros: u64) {
        self.frame_latency.record(micros);
    }

    /// 记一次「说完 → 首片音频」耗时。
    pub(crate) fn record_first_audio(&self, micros: u64) {
        self.first_audio_latency.record(micros);
    }

    /// 记一次语音前脑轮次完成及首字延迟（微秒）。
    pub(crate) fn record_front_brain_turn(&self, ttft_ms: Option<u64>) {
        self.front_brain_turns.fetch_add(1, Ordering::Relaxed);
        if let Some(ms) = ttft_ms {
            self.front_brain_ttft_latency
                .record(ms.saturating_mul(1_000));
        }
    }

    /// 记一次前脑不可用回退 M3 直投模式。
    pub(crate) fn record_front_brain_fallback(&self) {
        self.front_brain_fallbacks.fetch_add(1, Ordering::Relaxed);
    }

    /// 记一次 `handoff_to_agent` 成功派发主会话异步委派。
    pub(crate) fn record_handoff_dispatched(&self) {
        self.handoff_dispatched.fetch_add(1, Ordering::Relaxed);
    }

    /// 记一次 `handoff_to_agent` 命中 15 秒去重。
    pub(crate) fn record_handoff_deduplicated(&self) {
        self.handoff_deduplicated.fetch_add(1, Ordering::Relaxed);
    }

    /// 记一次用户明确通过 `cancel_handoff` 取消主会话委派。
    pub(crate) fn record_handoff_cancelled(&self) {
        self.handoff_cancelled.fetch_add(1, Ordering::Relaxed);
    }

    /// 记一次前脑通过 `answer_question` 口头作答。
    pub(crate) fn record_question_answered(&self) {
        self.question_answered.fetch_add(1, Ordering::Relaxed);
    }

    /// 记一次前脑主动换窗（`compact_context`）或硬上限兜底换窗。
    pub(crate) fn record_front_brain_compaction(&self) {
        self.front_brain_compactions.fetch_add(1, Ordering::Relaxed);
    }

    /// 记一次语音前脑连接与静态前缀预热。
    pub(crate) fn record_front_brain_prewarm(&self) {
        self.front_brain_prewarms.fetch_add(1, Ordering::Relaxed);
    }

    /// 记一次主会话过程句因同轮限流被丢弃。
    pub(crate) fn record_announce_dropped(&self, count: u64) {
        if count > 0 {
            self.announce_dropped.fetch_add(count, Ordering::Relaxed);
        }
    }

    pub(crate) fn snapshot(&self) -> serde_json::Value {
        let rtf = self.rtf_milli.load(Ordering::Relaxed);
        let tts_warmup = self.tts_warmup_ms.load(Ordering::Relaxed);
        serde_json::json!({
            "sessionsStarted": self.sessions_started.load(Ordering::Relaxed),
            "sessionsActive": self.sessions_active.load(Ordering::Relaxed),
            "queueDepth": self.queue_depth.load(Ordering::Relaxed),
            "droppedFrames": self.dropped_frames.load(Ordering::Relaxed),
            "droppedBytes": self.dropped_bytes.load(Ordering::Relaxed),
            "downlinkDroppedFrames": self.downlink_dropped_frames.load(Ordering::Relaxed),
            "downlinkDroppedBytes": self.downlink_dropped_bytes.load(Ordering::Relaxed),
            "cuesEmitted": self.cues_emitted.load(Ordering::Relaxed),
            "ttsWarmupMs": (tts_warmup > 0).then_some(tts_warmup),
            "audioFlushed": self.audio_flushed.load(Ordering::Relaxed),
            "playbackDrainsTimedOut": self.drain_timeouts.load(Ordering::Relaxed),
            "rtfP50": (rtf > 0).then(|| rtf as f64 / 1_000.0),
            "frameLatency": self.frame_latency.snapshot(),
            "firstAudioLatency": self.first_audio_latency.snapshot(),
            "frontBrainTurns": self.front_brain_turns.load(Ordering::Relaxed),
            "frontBrainFallbacks": self.front_brain_fallbacks.load(Ordering::Relaxed),
            "frontBrainCompactions": self.front_brain_compactions.load(Ordering::Relaxed),
            "frontBrainPrewarms": self.front_brain_prewarms.load(Ordering::Relaxed),
            "frontBrainTtft": self.front_brain_ttft_latency.snapshot(),
            "handoffDispatched": self.handoff_dispatched.load(Ordering::Relaxed),
            "handoffDeduplicated": self.handoff_deduplicated.load(Ordering::Relaxed),
            "handoffCancelled": self.handoff_cancelled.load(Ordering::Relaxed),
            "questionAnswered": self.question_answered.load(Ordering::Relaxed),
            "announceDropped": self.announce_dropped.load(Ordering::Relaxed),
            "lastError": self.last_error.lock().ok().and_then(|slot| slot.clone()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{LatencyHistogram, VoiceMetrics, bucket_of};

    #[test]
    fn snapshot_reports_rates_and_last_error() {
        let metrics = VoiceMetrics::default();
        metrics.session_started();
        metrics.record_drop(2, 4_800);
        metrics.record_downlink_drop(1, 6_400);
        metrics.record_cue_emitted();
        metrics.set_tts_warmup_ms(42);
        metrics.set_rtf(0.0913);
        metrics.record_error("backpressure");
        metrics.record_audio_flushed();
        metrics.record_drain_timeout();
        metrics.record_announce_dropped(3);

        let value = metrics.snapshot();
        assert_eq!(value["sessionsStarted"], 1);
        assert_eq!(value["sessionsActive"], 1);
        assert_eq!(value["droppedFrames"], 2);
        assert_eq!(value["droppedBytes"], 4_800);
        assert_eq!(value["downlinkDroppedFrames"], 1);
        assert_eq!(value["downlinkDroppedBytes"], 6_400);
        assert_eq!(value["cuesEmitted"], 1);
        assert_eq!(value["ttsWarmupMs"], 42);
        assert_eq!(value["lastError"], "backpressure");
        assert_eq!(value["audioFlushed"], 1);
        assert_eq!(value["playbackDrainsTimedOut"], 1);
        assert_eq!(value["announceDropped"], 3);
        let rtf = value["rtfP50"].as_f64().expect("应有 RTF");
        assert!((rtf - 0.091).abs() < 1e-6, "{rtf}");

        metrics.session_finished();
        assert_eq!(metrics.snapshot()["sessionsActive"], 0);
    }

    #[test]
    fn rtf_is_absent_until_measured() {
        let metrics = VoiceMetrics::default();
        assert!(metrics.snapshot()["rtfP50"].is_null(), "没有实测就不能给 0");
    }

    #[test]
    fn latency_is_absent_until_measured() {
        let metrics = VoiceMetrics::default();
        let value = metrics.snapshot();
        assert!(
            value["frameLatency"].is_null(),
            "无观测时不给假分位数：{value}"
        );
        assert!(
            value["firstAudioLatency"].is_null(),
            "无观测时不给假分位数：{value}"
        );
    }

    #[test]
    fn histogram_reports_p50_and_p99() {
        let histogram = LatencyHistogram::default();
        // 98 个 1.5 ms 观测 + 2 个 200 ms 观测：p99 在 100 样本里取第 99 个，
        // 1 个慢样本只会落在 max，2 个才会推进 p99，这条边界必须钉住。
        for _ in 0..98 {
            histogram.record(1_500);
        }
        for _ in 0..2 {
            histogram.record(200_000);
        }

        let value = histogram.snapshot();
        assert_eq!(value["count"], 100);
        // 1.5 ms 落桶 10（[1024,2048)），p50 返回桶上界 2048。
        assert_eq!(value["p50Us"], 2_048);
        // 200 ms 落桶 17（[131072,262144)），p99 累计到该桶，再按实测 maxUs 夹紧至 200000。
        assert_eq!(value["p99Us"], 200_000);
        assert_eq!(value["maxUs"], 200_000);
        let mean = value["meanUs"].as_u64().expect("均值");
        // 98 × 1500 + 2 × 200000 = 547000，均值 5470。
        assert!(
            (5_400..5_500).contains(&mean),
            "均值应约 5.47 ms，实际 {mean}"
        );
    }

    #[test]
    fn bucket_index_is_log2() {
        assert_eq!(bucket_of(0), 0);
        assert_eq!(bucket_of(1), 0);
        assert_eq!(bucket_of(2), 1);
        assert_eq!(bucket_of(1_023), 9);
        assert_eq!(bucket_of(1_024), 10);
        assert_eq!(bucket_of(u64::MAX), 25, "超出量程落最后一桶");
    }

    #[test]
    fn quantile_clamps_to_max_and_concurrent_sessions_keep_queue_depth() {
        let histogram = LatencyHistogram::default();
        histogram.record(5_000_000);
        let snap = histogram.snapshot();
        let max_us = snap["maxUs"].as_u64().unwrap();
        let p99_us = snap["p99Us"].as_u64().unwrap();
        assert!(p99_us <= max_us, "p99={p99_us} 不得超过 max={max_us}");

        let metrics = VoiceMetrics::default();
        metrics.session_started();
        metrics.session_started();
        metrics.set_queue_depth(5);
        metrics.session_finished();
        assert_eq!(
            metrics.snapshot()["queueDepth"],
            5,
            "仍有活跃会话时结束其中一路不得清零 queueDepth"
        );
        metrics.session_finished();
        assert_eq!(
            metrics.snapshot()["queueDepth"],
            0,
            "最后一路活跃会话结束后才应归零 queueDepth"
        );
    }
}
