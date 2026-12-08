//! 复合双工语音传输：把「识别上行通道」与「流式合成下行通道」组合成单一 [`HostTransport`]。
//!
//! 两路互不阻塞、互不拆连：识别端只管 16 kHz PCM 上行与 `Partial`/`Final`；
//! 合成端消费 `Speak`/`SpeakFinish`/`CueSpeak`/`Cancel` 并流式吐出 16 kHz `AudioOut`/`AudioEnd`/`CueAudio`。

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axon_voice_bridge::axon_voice_protocol::{
    AudioEnd, Control, CueStatus, ErrorDetail, ErrorMsg, Frame, decode_audio_in_slice,
    encode_audio_in_into,
};
use axon_voice_bridge::{HostTransport, TransportError};

use super::gateway_voice_metrics::VoiceMetrics;
use super::gateway_voice_worker::BoxedTransport;
use super::voice_tts_stream::{TtsStreamEvent, TtsStreamHandle};
use super::voice_uplink_denoiser::VoiceUplinkDenoiser;

const TTS_WARMUP_TIMEOUT: Duration = Duration::from_secs(5);
const UPLINK_SCRATCH_BYTES: usize = 3_200;

/// 将独立 ASR 传输与可选会话级流式 TTS 句柄合成一路全双工 [`HostTransport`]。
pub(super) struct DuplexVoiceTransport {
    asr: BoxedTransport,
    tts: Option<TtsStreamHandle>,
    metrics: Arc<VoiceMetrics>,
    denoiser: Option<VoiceUplinkDenoiser>,
    denoised_pcm: Vec<u8>,
    asr_frame_buf: Vec<u8>,
    pending: VecDeque<Frame>,
    tts_active_epoch: Option<u32>,
    tts_failed_epoch: Option<u32>,
    tts_missing_reported: bool,
    closed: bool,
}

impl DuplexVoiceTransport {
    /// 构建双工语音传输（默认开启上行降噪）；`tts` 为空时仅保留语音识别。
    #[cfg(test)]
    pub(super) fn new(
        asr: BoxedTransport,
        tts: Option<TtsStreamHandle>,
        metrics: Arc<VoiceMetrics>,
    ) -> Self {
        Self::with_uplink_denoise(asr, tts, metrics, true)
    }

    /// 构建双工语音传输，并按配置决定是否在服务端对上行音频做二次本地降噪；关闭时不分配降噪器与暂存缓冲。
    pub(super) fn with_uplink_denoise(
        asr: BoxedTransport,
        tts: Option<TtsStreamHandle>,
        metrics: Arc<VoiceMetrics>,
        denoise_enabled: bool,
    ) -> Self {
        let (denoiser, denoised_pcm, asr_frame_buf) = if denoise_enabled {
            (
                Some(VoiceUplinkDenoiser::new()),
                Vec::with_capacity(UPLINK_SCRATCH_BYTES),
                Vec::with_capacity(UPLINK_SCRATCH_BYTES + 1),
            )
        } else {
            (None, Vec::new(), Vec::new())
        };
        Self {
            asr,
            tts,
            metrics,
            denoiser,
            denoised_pcm,
            asr_frame_buf,
            pending: VecDeque::new(),
            tts_active_epoch: None,
            tts_failed_epoch: None,
            tts_missing_reported: false,
            closed: false,
        }
    }

    fn push_tts_error(&mut self) {
        self.pending
            .push_back(Frame::Control(Control::Error(ErrorMsg {
                code: "tts_failed".to_owned(),
                stage: "speaking".to_owned(),
                retryable: true,
                detail: Some(ErrorDetail {
                    family: Some("tts".to_owned()),
                    ..Default::default()
                }),
            })));
    }

    fn report_speak_failure(&mut self, epoch: u32) {
        if self.tts_failed_epoch == Some(epoch) {
            return;
        }
        self.tts_failed_epoch = Some(epoch);
        self.push_tts_error();
    }

    fn report_missing_tts(&mut self) {
        if self.tts_missing_reported {
            return;
        }
        self.tts_missing_reported = true;
        self.push_tts_error();
    }

    fn poll_tts_nonblocking(&mut self) -> Option<Frame> {
        let event = self.tts.as_ref()?.try_recv()?;
        Some(self.map_tts_event(event))
    }

    fn map_tts_event(&mut self, event: TtsStreamEvent) -> Frame {
        match event {
            TtsStreamEvent::Audio { epoch, seq, pcm } => Frame::AudioOut {
                epoch,
                seq,
                audio: pcm,
            },
            TtsStreamEvent::CueAudio { cue_id, seq, pcm } => Frame::CueAudio {
                cue_id,
                seq,
                audio: pcm,
            },
            TtsStreamEvent::AudioEnd { epoch } => {
                if self.tts_active_epoch == Some(epoch) {
                    self.tts_active_epoch = None;
                }
                Frame::Control(Control::AudioEnd(AudioEnd { epoch }))
            }
            TtsStreamEvent::CueStatus { cached } => Frame::Control(Control::CueStatus(CueStatus {
                cached,
                disabled_reason: None,
            })),
            TtsStreamEvent::Error { code, stage } => Frame::Control(Control::Error(ErrorMsg {
                code,
                stage: stage.to_owned(),
                retryable: true,
                detail: Some(ErrorDetail {
                    family: Some("tts".to_owned()),
                    ..Default::default()
                }),
            })),
        }
    }
}

impl HostTransport for DuplexVoiceTransport {
    fn send_control(&mut self, control: &Control) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        match control {
            Control::Warmup(_) => {
                // 预热阶段并行预建 TTS 与 ASR 连接（§4.8 P6），TTS 失败降级而不阻断 ASR。
                let tts_warmup = self.tts.as_ref().and_then(TtsStreamHandle::start_warmup);
                let asr_result = self.asr.send_control(control);
                if let Some(rx) = tts_warmup
                    && let Ok(Ok(ms)) = rx.recv_timeout(TTS_WARMUP_TIMEOUT)
                {
                    self.metrics.set_tts_warmup_ms(ms);
                }
                asr_result
            }
            Control::Speak(speak) => {
                let accepted = self
                    .tts
                    .as_ref()
                    .map(|tts| tts.speak(speak.epoch, speak.text.clone(), speak.style.clone()));
                match accepted {
                    Some(true) => self.tts_active_epoch = Some(speak.epoch),
                    Some(false) => self.report_speak_failure(speak.epoch),
                    None => self.report_missing_tts(),
                }
                Ok(())
            }
            Control::SpeakFinish(finish) => {
                let accepted = self.tts.as_ref().map(|tts| tts.finish_turn(finish.epoch));
                match accepted {
                    Some(true) => {}
                    Some(false) => {
                        self.report_speak_failure(finish.epoch);
                        self.pending
                            .push_back(Frame::Control(Control::AudioEnd(AudioEnd {
                                epoch: finish.epoch,
                            })));
                    }
                    None => {
                        self.report_missing_tts();
                        self.pending
                            .push_back(Frame::Control(Control::AudioEnd(AudioEnd {
                                epoch: finish.epoch,
                            })));
                    }
                }
                Ok(())
            }
            Control::CueSpeak(cue) => {
                if let Some(tts) = self.tts.as_ref() {
                    tts.cue_speak(cue.cue_id, cue.kind.clone(), cue.text.clone());
                }
                Ok(())
            }
            Control::Cancel(cancel) => {
                if let Some(tts) = self.tts.as_ref() {
                    tts.cancel();
                }
                self.tts_active_epoch = None;
                if cancel.reason != "turn_end" {
                    if let Some(denoiser) = self.denoiser.as_mut() {
                        denoiser.reset();
                    }
                    let _ = self.asr.send_control(control);
                }
                Ok(())
            }
            Control::SessionStart(_) => {
                if let Some(denoiser) = self.denoiser.as_mut() {
                    denoiser.reset();
                }
                self.asr.send_control(control)
            }
            Control::UtteranceEnd(_) => {
                if let Some(denoiser) = self.denoiser.as_mut() {
                    self.denoised_pcm.clear();
                    denoiser.flush_remainder(&mut self.denoised_pcm);
                    if !self.denoised_pcm.is_empty() {
                        encode_audio_in_into(&self.denoised_pcm, &mut self.asr_frame_buf).map_err(
                            |error| TransportError::Write(format!("管道帧非法：{error}")),
                        )?;
                        self.asr.send_bytes(&self.asr_frame_buf)?;
                    }
                }
                self.asr.send_control(control)
            }
            Control::Close => {
                if let Some(tts) = self.tts.take() {
                    tts.shutdown();
                }
                self.tts_active_epoch = None;
                self.closed = true;
                self.asr.send_control(control)
            }
            other => self.asr.send_control(other),
        }
    }

    fn send_bytes(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        let Some(denoiser) = self.denoiser.as_mut() else {
            return self.asr.send_bytes(bytes);
        };
        let pcm = decode_audio_in_slice(bytes)
            .map_err(|error| TransportError::Write(format!("管道帧非法：{error}")))?;
        self.denoised_pcm.clear();
        denoiser.process_pcm(pcm, &mut self.denoised_pcm);
        if self.denoised_pcm.is_empty() {
            return Ok(());
        }
        encode_audio_in_into(&self.denoised_pcm, &mut self.asr_frame_buf)
            .map_err(|error| TransportError::Write(format!("管道帧非法：{error}")))?;
        self.asr.send_bytes(&self.asr_frame_buf)
    }

    fn recv(&mut self, timeout: Duration) -> Result<Frame, TransportError> {
        if let Some(frame) = self.pending.pop_front() {
            return Ok(frame);
        }
        if self.closed {
            return Err(TransportError::Closed);
        }
        if let Some(frame) = self.poll_tts_nonblocking() {
            return Ok(frame);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(TransportError::Timeout);
            }
            if self.tts_active_epoch.is_some()
                && let Some(tts) = self.tts.as_ref()
                && let Some(event) = tts.recv_timeout(remaining.min(Duration::from_millis(5)))
            {
                return Ok(self.map_tts_event(event));
            }
            let asr_wait = if self.tts_active_epoch.is_some() {
                remaining.min(Duration::from_millis(5))
            } else {
                remaining.min(Duration::from_millis(25))
            };
            let t0 = Instant::now();
            match self.asr.recv(asr_wait) {
                Ok(frame) => return Ok(frame),
                Err(TransportError::Timeout) => {
                    if let Some(frame) = self.poll_tts_nonblocking() {
                        return Ok(frame);
                    }
                    // 当识别通道暂时无开放连接（空闲/播报间隙）时会瞬时超时，需小睡避开空转。
                    if t0.elapsed() < Duration::from_millis(1) {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            return Err(TransportError::Timeout);
                        }
                        if self.tts_active_epoch.is_some()
                            && let Some(tts) = self.tts.as_ref()
                        {
                            if let Some(event) =
                                tts.recv_timeout(left.min(Duration::from_millis(5)))
                            {
                                return Ok(self.map_tts_event(event));
                            }
                        } else {
                            std::thread::sleep(left.min(Duration::from_millis(25)));
                        }
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn heartbeat_ok(&self, now: Instant) -> bool {
        !self.closed && self.asr.heartbeat_ok(now)
    }

    fn alive(&mut self) -> bool {
        !self.closed && self.asr.alive()
    }

    fn terminate(&mut self) -> Option<i32> {
        if let Some(tts) = self.tts.take() {
            tts.shutdown();
        }
        self.asr.terminate()
    }

    fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        if let Some(tts) = self.tts.take() {
            tts.shutdown();
        }
        self.asr.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_voice_bridge::axon_voice_protocol::{Heartbeat, Speak, SpeakFinish, Warm, Warmup};

    struct StubAsr {
        tx: std::sync::mpsc::Sender<Frame>,
        rx: std::sync::mpsc::Receiver<Frame>,
    }

    impl HostTransport for StubAsr {
        fn send_control(&mut self, control: &Control) -> Result<(), TransportError> {
            let frame = match control {
                Control::Warmup(Warmup { .. }) => Frame::Control(Control::Warm(Warm {
                    family: "asr".to_owned(),
                    model: "stub".to_owned(),
                    rtf_p50: 0.0,
                    rss_kb: 0,
                })),
                Control::SessionStart(_) => Frame::Control(Control::Heartbeat(Heartbeat {
                    pid: 1,
                    rss_kb: 0,
                    model_state: "warm".to_owned(),
                    queue_in: 0,
                    queue_out: 0,
                })),
                _ => return Ok(()),
            };
            let _ = self.tx.send(frame);
            Ok(())
        }

        fn send_bytes(&mut self, _bytes: &[u8]) -> Result<(), TransportError> {
            Ok(())
        }

        fn recv(&mut self, timeout: Duration) -> Result<Frame, TransportError> {
            self.rx.recv_timeout(timeout).map_err(|error| match error {
                std::sync::mpsc::RecvTimeoutError::Timeout => TransportError::Timeout,
                std::sync::mpsc::RecvTimeoutError::Disconnected => TransportError::Closed,
            })
        }

        fn heartbeat_ok(&self, _now: Instant) -> bool {
            true
        }

        fn alive(&mut self) -> bool {
            true
        }

        fn terminate(&mut self) -> Option<i32> {
            None
        }

        fn shutdown(&mut self) {}
    }

    fn transport_without_tts() -> DuplexVoiceTransport {
        let (tx, rx) = std::sync::mpsc::channel();
        DuplexVoiceTransport::new(
            Box::new(StubAsr { tx, rx }),
            None,
            Arc::new(VoiceMetrics::default()),
        )
    }

    #[test]
    fn speak_without_tts_reports_failure_and_still_ends_turn() {
        let mut transport = transport_without_tts();
        transport
            .send_control(&Control::Speak(Speak {
                turn_id: "interaction:1".to_owned(),
                epoch: 1,
                seq: 1,
                text: "这段文字没有可用的合成通道。".to_owned(),
                style: None,
            }))
            .unwrap();

        let error = transport.recv(Duration::from_millis(10)).unwrap();
        match error {
            Frame::Control(Control::Error(error)) => {
                assert_eq!(error.code, "tts_failed");
                assert_eq!(
                    error.detail.and_then(|detail| detail.family).as_deref(),
                    Some("tts")
                );
            }
            other => panic!("缺少 TTS 时必须先返回错误帧，实际 {other:?}"),
        }

        transport
            .send_control(&Control::SpeakFinish(SpeakFinish { epoch: 1 }))
            .unwrap();
        assert!(matches!(
            transport.recv(Duration::from_millis(10)).unwrap(),
            Frame::Control(Control::AudioEnd(AudioEnd { epoch: 1 }))
        ));
    }

    #[test]
    fn disabled_uplink_denoise_forwards_pcm_bytes_verbatim() {
        struct RawCaptureAsr(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl HostTransport for RawCaptureAsr {
            fn send_control(&mut self, _control: &Control) -> Result<(), TransportError> {
                Ok(())
            }
            fn send_bytes(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
                if let Frame::AudioIn(pcm) =
                    axon_voice_bridge::axon_voice_protocol::decode_frame(bytes).unwrap()
                {
                    self.0.lock().unwrap().extend_from_slice(&pcm);
                }
                Ok(())
            }
            fn recv(&mut self, _timeout: Duration) -> Result<Frame, TransportError> {
                Err(TransportError::Timeout)
            }
            fn heartbeat_ok(&self, _now: Instant) -> bool {
                true
            }
            fn alive(&mut self) -> bool {
                true
            }
            fn terminate(&mut self) -> Option<i32> {
                None
            }
            fn shutdown(&mut self) {}
        }

        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut transport = DuplexVoiceTransport::with_uplink_denoise(
            Box::new(RawCaptureAsr(Arc::clone(&captured))),
            None,
            Arc::new(VoiceMetrics::default()),
            false,
        );
        assert!(
            transport.denoiser.is_none(),
            "关闭降噪时不分配 RNNoise 状态"
        );
        assert_eq!(transport.denoised_pcm.capacity(), 0);
        assert_eq!(transport.asr_frame_buf.capacity(), 0);
        let pcm: Vec<u8> = (0..640u32).map(|i| (i & 0xFF) as u8).collect();
        let frame = axon_voice_bridge::axon_voice_protocol::encode_audio_in(&pcm).unwrap();
        transport.send_bytes(&frame).unwrap();
        assert_eq!(&*captured.lock().unwrap(), &pcm);
    }
}
