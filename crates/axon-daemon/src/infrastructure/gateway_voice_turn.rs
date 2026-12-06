//! 语音回合的编排状态：epoch 分配、朗读句子、停播与回执迁移。
//!
//! 本模块只做纯状态与帧构造：提交、订阅与网络 IO 留在会话循环里，因此
//! 「提交成功才分配 epoch」「`submit_rejected` 不消耗 epoch」「停播后必须等
//! `playbackDrained` 才回到聆听」都能用无 IO 的单测钉住。

use axon_voice::render::{SpeechStream, render_sentences};
use axon_voice::{Verbosity, VoiceFailure};
use std::time::{Duration, Instant};

use super::voice_tone::{SpeechMarkerFilter, speech_text_from_reply};

/// 文本结束到流式 TTS 全部产出完毕的兜底超时。
const AUDIO_END_TIMEOUT: Duration = Duration::from_secs(30);
/// 慢工具口语等待触发阈值（预算 < 800 ms）。
const SLOW_TOOL_CUE_DELAY: Duration = Duration::from_millis(600);
/// 慢工具口语提示正文（与 `CueKind::Thinking` 对齐）。
const SLOW_TOOL_CUE_TEXT: &str = "稍等，我处理一下";
/// 下行 16 kHz 单声道 s16le PCM 每秒字节数，用于动态估算客户端剩余播报时长。
const PCM_BYTES_PER_SEC: u64 = 32_000;
/// 回复只有表格、代码块或纯符号等不可朗读内容时，至少给出一条可听见的收口提示。
const UNSPEAKABLE_REPLY_NOTICE: &str = "这条回复已显示在会话中，请查看文字。";

/// 文本终态后的编排决策：待发句列表、是否需等流式 TTS 结束、以及无音频时的直接停播。
#[derive(Debug, Default)]
pub(super) struct TurnCompletePlan {
    pub(super) speaks: Vec<SpeakFrame>,
    pub(super) finish_speak_epoch: Option<u32>,
    pub(super) stop: Option<StopAudio>,
}

/// 待触发的慢工具口语 `cue` 请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CueRequest {
    pub(super) cue_id: u32,
    pub(super) kind: &'static str,
    pub(super) text: &'static str,
}

/// 一句待下发的朗读稿，字段与宿主管道 `speak` 一一对应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SpeakFrame {
    /// 回合标识。
    pub(super) turn_id: String,
    /// 轮次。
    pub(super) epoch: u32,
    /// 句序号，每轮从 1 起。
    pub(super) seq: u32,
    /// 已渲染的朗读稿。
    pub(super) text: String,
    /// 可选的单轮情绪/语气控制提示（由首句随 `Speak` 传给 TTS 会话）。
    pub(super) style: Option<String>,
}

/// 会话相位；只取与语音回合有关的三个值，其余相位由既有连线负责。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TurnPhase {
    /// 聆听。
    Listening,
    /// 已提交，等待助手增量。
    Thinking,
    /// 正在朗读。
    Speaking,
}

impl TurnPhase {
    /// `state` 帧里的相位字面量（PROTOCOL §2.3）。
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Listening => "listening",
            Self::Thinking => "thinking",
            Self::Speaking => "speaking",
        }
    }
}

/// 提交成功分配给本轮的稳定身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AssignedTurn {
    /// 会话内轮次，从 1 起且只在提交成功时自增。
    pub(super) epoch: u32,
    /// `"<interactionId>:<epoch>"`（PROTOCOL §2.1）。
    pub(super) turn_id: String,
}

/// 停播指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StopAudio {
    /// 作用于哪一轮。
    pub(super) epoch: u32,
    /// `barge` / `user_cancel` / `turn_end`。
    pub(super) reason: &'static str,
}

/// 当前轮。
#[derive(Debug)]
struct ActiveTurn {
    epoch: u32,
    turn_id: String,
    /// 已下发过 `stopAudio`：不再接受新的朗读与音频。
    stopped: bool,
    /// 本轮文本增量已全部收齐（等待 TTS 流自然产出 `AudioEnd`）。
    text_completed: bool,
    /// 等待流式 TTS 产完所有音频的兜底截止时刻。
    audio_end_deadline: Option<Instant>,
    /// 本轮已向客户端下行发送的 16 kHz PCM 字节数。
    audio_bytes_sent: u64,
    /// 首片对话音频下发时刻，用于估算客户端还剩多少缓冲尚未播完。
    first_audio_sent_at: Option<Instant>,
    /// 慢工具触发口语提示的时刻（收到正文后取消）。
    tool_cue_at: Option<Instant>,
    /// 本轮是否已经触发过慢工具口语提示（每轮最多一次）。
    cue_emitted: bool,
    /// 本轮前脑解析出的朗读语气/情绪控制提示。
    tts_style: Option<String>,
    seq: u32,
}

/// 等待客户端 `playbackDrained` 的已停播轮次。
#[derive(Debug)]
struct AwaitingDrain {
    epoch: u32,
    deadline: Instant,
}

/// `playbackDrained` 的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DrainedOutcome {
    /// 回执命中当前停播轮次，已迁移回聆听。
    Accepted,
    /// 回执属于旧轮次，丢弃。
    Stale,
    /// 当前没有在等回执。
    Idle,
}

/// 客户端主动取消（`user_cancel` / `client_close`）的状态机迁移结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CancelOutcome {
    /// 当前没有活跃或待排空轮次。
    Idle,
    /// 思考期尚无任何音频发出，无需等待播放器排空，已立即复位到 `listening`。
    ClearedToListening,
    /// 已进入停播排空闭环，需向客户端下发（或重发）`stopAudio`。
    StopAudio(StopAudio),
}

/// 一路语音的回合编排。
#[derive(Debug)]
pub(super) struct VoiceTurn {
    drain_timeout: Duration,
    next_epoch: u32,
    active: Option<ActiveTurn>,
    awaiting: Option<AwaitingDrain>,
    phase: TurnPhase,
    render: SpeechStream,
    speech_filter: SpeechMarkerFilter,
    spoken_any: bool,
    /// 本会话是否朗读助手回复（`start.tts`，只影响表达不影响提交）。
    read_aloud: bool,
}

impl VoiceTurn {
    /// 新建；`drain_timeout` 是停播到回执的上限（生产 10 s，测试可注入更短值）。
    pub(super) fn new(drain_timeout: Duration) -> Self {
        Self {
            drain_timeout,
            next_epoch: 1,
            active: None,
            awaiting: None,
            phase: TurnPhase::Listening,
            render: SpeechStream::new(),
            speech_filter: SpeechMarkerFilter::new(),
            spoken_any: false,
            read_aloud: true,
        }
    }

    /// 设置本会话是否朗读；`start` 之后、首个回合之前调用。
    pub(super) fn set_read_aloud(&mut self, read_aloud: bool) {
        self.read_aloud = read_aloud;
    }

    /// 当前相位。
    pub(super) fn phase(&self) -> TurnPhase {
        self.phase
    }

    /// 当前轮次；没有正在进行的轮次时为 0（协议不使用 0）。
    pub(super) fn epoch(&self) -> u32 {
        self.active.as_ref().map_or(0, |active| active.epoch)
    }

    /// 提交成功：分配 epoch 并进入思考。
    pub(super) fn submitted(&mut self, interaction_id: &str) -> AssignedTurn {
        let epoch = self.next_epoch;
        self.next_epoch = self.next_epoch.saturating_add(1);
        let turn_id = format!("{interaction_id}:{epoch}");
        self.active = Some(ActiveTurn {
            epoch,
            turn_id: turn_id.clone(),
            stopped: false,
            text_completed: false,
            audio_end_deadline: None,
            audio_bytes_sent: 0,
            first_audio_sent_at: None,
            tool_cue_at: None,
            cue_emitted: false,
            tts_style: None,
            seq: 0,
        });
        self.awaiting = None;
        self.render = SpeechStream::new();
        self.speech_filter = SpeechMarkerFilter::new();
        self.spoken_any = false;
        self.phase = TurnPhase::Thinking;
        AssignedTurn { epoch, turn_id }
    }

    /// 提交失败：不消耗 epoch，会话保持。
    pub(super) fn rejected(&mut self) {
        if self.active.is_none() {
            self.phase = TurnPhase::Listening;
        }
    }

    /// 设置本轮朗读的语气/情绪控制提示（仅对尚未停播的当前轮次生效）。
    pub(super) fn set_turn_style(&mut self, style: Option<String>) {
        if let Some(active) = self.active.as_mut()
            && !active.stopped
        {
            active.tts_style = style;
        }
    }

    /// 收到助手文本增量：渲染成可朗读句子，`seq` 每轮从 1 起。
    pub(super) fn on_assistant_delta(&mut self, delta: &str) -> Vec<SpeakFrame> {
        if self.active.as_ref().is_none_or(|active| active.stopped) {
            return Vec::new();
        }
        let filtered = self.speech_filter.push(delta);
        if filtered.is_empty() {
            return Vec::new();
        }
        let sentences = self.render.feed(&filtered);
        self.speak_sentences(sentences)
    }

    /// 本轮终态：补发最后一句；有语音播报时通知 TTS 结束并等待 `AudioEnd`，无语音时直接收尾。
    ///
    /// 增量里没有产生任何朗读稿时（例如 provider 只给最终消息），用
    /// `turn_completed.response` 兜底渲染，避免整轮没有声音。
    pub(super) fn on_turn_completed(
        &mut self,
        now: Instant,
        response: Option<&str>,
    ) -> TurnCompletePlan {
        if self
            .active
            .as_ref()
            .is_none_or(|active| active.stopped || active.text_completed)
        {
            return TurnCompletePlan::default();
        }
        let tail = self.speech_filter.flush();
        let mut sentences = Vec::new();
        if !tail.is_empty() {
            sentences = self.render.feed(&tail);
        }
        sentences.extend(self.render.flush());
        if !self.spoken_any
            && sentences.is_empty()
            && let Some(text) = response
        {
            let speech = speech_text_from_reply(text);
            sentences = render_sentences(&speech, Verbosity::Detailed);
            if sentences.is_empty() && !text.trim().is_empty() {
                sentences.push(UNSPEAKABLE_REPLY_NOTICE.to_owned());
            }
        }
        let speaks = self.speak_sentences(sentences);
        let epoch = self.active.as_ref().map_or(0, |active| active.epoch);
        if let Some(active) = self.active.as_mut() {
            active.text_completed = true;
            active.tool_cue_at = None;
            if self.spoken_any {
                active.audio_end_deadline = Some(now + AUDIO_END_TIMEOUT);
            }
        }
        if self.spoken_any {
            TurnCompletePlan {
                speaks,
                finish_speak_epoch: Some(epoch),
                stop: None,
            }
        } else {
            let stop = self.begin_stop(now, "turn_end", Duration::ZERO);
            TurnCompletePlan {
                speaks,
                finish_speak_epoch: None,
                stop,
            }
        }
    }

    /// 记录本轮向客户端实际发出的 16 kHz PCM 字节数。
    pub(super) fn record_audio_sent(&mut self, epoch: u32, bytes: usize, now: Instant) {
        if let Some(active) = self.active.as_mut()
            && active.epoch == epoch
            && !active.stopped
        {
            active.audio_bytes_sent = active.audio_bytes_sent.saturating_add(bytes as u64);
            active.first_audio_sent_at.get_or_insert(now);
        }
    }

    /// 当前轮是否已经实际下发过对话音频。
    pub(super) fn has_audio_sent(&self, epoch: u32) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.epoch == epoch && active.audio_bytes_sent > 0)
    }

    /// TTS 流已产完该轮全部音频：按已发音频估算客户端剩余播放时长并下发 `stopAudio(turn_end)`。
    pub(super) fn on_audio_end(&mut self, now: Instant, epoch: u32) -> Option<StopAudio> {
        let extra = {
            let active = self.active.as_mut()?;
            if active.epoch != epoch || active.stopped {
                return None;
            }
            active.audio_end_deadline = None;
            let total_play =
                Duration::from_secs_f64(active.audio_bytes_sent as f64 / PCM_BYTES_PER_SEC as f64);
            let elapsed = active
                .first_audio_sent_at
                .map_or(Duration::ZERO, |started| {
                    now.saturating_duration_since(started)
                });
            total_play.saturating_sub(elapsed)
        };
        self.begin_stop(now, "turn_end", extra)
    }

    /// 等待 TTS `AudioEnd` 的截止时刻。
    pub(super) fn audio_end_deadline(&self) -> Option<Instant> {
        self.active
            .as_ref()
            .filter(|active| !active.stopped)
            .and_then(|active| active.audio_end_deadline)
    }

    /// TTS `AudioEnd` 兜底超时：强制下发 `stopAudio(turn_end)` 以免回合永远卡住。
    pub(super) fn on_audio_end_timeout(&mut self, now: Instant) -> Option<StopAudio> {
        if self
            .audio_end_deadline()
            .is_some_and(|deadline| now >= deadline)
        {
            return self.begin_stop(now, "turn_end", Duration::ZERO);
        }
        None
    }

    /// 记录一次工具调用：若尚未开始朗读且未发过 cue，则在 600 ms 后触发一次性提示。
    pub(super) fn on_tool_call(&mut self, now: Instant) {
        if !self.read_aloud || self.phase != TurnPhase::Thinking || self.spoken_any {
            return;
        }
        if let Some(active) = self.active.as_mut()
            && !active.stopped
            && !active.text_completed
            && !active.cue_emitted
        {
            active.tool_cue_at.get_or_insert(now + SLOW_TOOL_CUE_DELAY);
        }
    }

    /// 慢工具 `cue` 触发截止时刻。
    pub(super) fn cue_deadline(&self) -> Option<Instant> {
        self.active
            .as_ref()
            .filter(|active| {
                self.read_aloud
                    && self.phase == TurnPhase::Thinking
                    && !self.spoken_any
                    && !active.stopped
                    && !active.text_completed
                    && !active.cue_emitted
            })
            .and_then(|active| active.tool_cue_at)
    }

    /// 若慢工具已到 600 ms 且正文尚未开讲，则返回一次性口语 `cue` 请求。
    pub(super) fn take_due_cue(&mut self, now: Instant) -> Option<CueRequest> {
        if !self.read_aloud || self.phase != TurnPhase::Thinking || self.spoken_any {
            return None;
        }
        let active = self.active.as_mut()?;
        if active.stopped || active.text_completed || active.cue_emitted {
            return None;
        }
        let due = active.tool_cue_at?;
        if now < due {
            return None;
        }
        active.cue_emitted = true;
        active.tool_cue_at = None;
        Some(CueRequest {
            cue_id: active.epoch,
            kind: "thinking",
            text: SLOW_TOOL_CUE_TEXT,
        })
    }

    /// 客户端取消：
    /// - 若已发过 `stopAudio(turn_end)` 正等排空，刷新 deadline 并重发 `stopAudio(user_cancel)`，避免死锁；
    /// - 若尚无任何音频下发（思考期无声或关闭朗读），直接清空切回 `listening`；
    /// - 其余情况立即停播并进入排空回执闭环。
    pub(super) fn on_client_cancel(&mut self, now: Instant) -> CancelOutcome {
        let Some(active) = self.active.as_mut() else {
            return CancelOutcome::Idle;
        };
        if active.stopped && self.awaiting.is_some() {
            self.awaiting = Some(AwaitingDrain {
                epoch: active.epoch,
                deadline: now + self.drain_timeout,
            });
            return CancelOutcome::StopAudio(StopAudio {
                epoch: active.epoch,
                reason: "user_cancel",
            });
        }
        if !self.spoken_any && active.audio_bytes_sent == 0 && !active.cue_emitted {
            self.awaiting = None;
            self.active = None;
            self.phase = TurnPhase::Listening;
            return CancelOutcome::ClearedToListening;
        }
        self.begin_stop(now, "user_cancel", Duration::ZERO)
            .map_or(CancelOutcome::Idle, CancelOutcome::StopAudio)
    }

    /// 收到 `playbackDrained`；只有命中当前停播轮次才算数。
    pub(super) fn on_playback_drained(&mut self, epoch: u32) -> DrainedOutcome {
        let Some(awaiting) = self.awaiting.as_ref() else {
            return DrainedOutcome::Idle;
        };
        if awaiting.epoch != epoch {
            return DrainedOutcome::Stale;
        }
        self.awaiting = None;
        self.active = None;
        self.phase = TurnPhase::Listening;
        DrainedOutcome::Accepted
    }

    /// 停播回执截止时刻；没有等待时为空。
    pub(super) fn drain_deadline(&self) -> Option<Instant> {
        self.awaiting.as_ref().map(|awaiting| awaiting.deadline)
    }

    /// 回执超时：记 `internal` 并强制清理。
    pub(super) fn on_drain_timeout(&mut self, now: Instant) -> bool {
        let Some(awaiting) = self.awaiting.as_ref() else {
            return false;
        };
        if now < awaiting.deadline {
            return false;
        }
        self.awaiting = None;
        self.active = None;
        self.phase = TurnPhase::Listening;
        true
    }

    /// 该 epoch 的音频是否还应下行。
    pub(super) fn accepts_audio(&self, epoch: u32) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.epoch == epoch && !active.stopped)
    }

    fn begin_stop(
        &mut self,
        now: Instant,
        reason: &'static str,
        extra_drain: Duration,
    ) -> Option<StopAudio> {
        let active = self.active.as_mut()?;
        if active.stopped {
            return None;
        }
        active.stopped = true;
        active.audio_end_deadline = None;
        active.tool_cue_at = None;
        let epoch = active.epoch;
        self.awaiting = Some(AwaitingDrain {
            epoch,
            deadline: now + self.drain_timeout + extra_drain,
        });
        Some(StopAudio { epoch, reason })
    }

    fn speak_sentences(&mut self, sentences: Vec<String>) -> Vec<SpeakFrame> {
        if !self.read_aloud {
            return Vec::new();
        }
        let Some(active) = self.active.as_mut() else {
            return Vec::new();
        };
        if active.stopped {
            return Vec::new();
        }
        let mut speaks = Vec::with_capacity(sentences.len());
        for sentence in sentences {
            let text = sentence.trim();
            if text.is_empty() {
                continue;
            }
            active.seq = active.seq.saturating_add(1);
            speaks.push(SpeakFrame {
                turn_id: active.turn_id.clone(),
                epoch: active.epoch,
                seq: active.seq,
                text: text.to_owned(),
                style: active.tts_style.clone(),
            });
        }
        if !speaks.is_empty() {
            self.phase = TurnPhase::Speaking;
            self.spoken_any = true;
            active.tool_cue_at = None;
        }
        speaks
    }
}

/// `turn` 帧。
pub(super) fn turn_json(interaction_id: &str, assigned: &AssignedTurn, session_id: &str) -> String {
    serde_json::json!({
        "type": "turn",
        "interactionId": interaction_id,
        "turnId": assigned.turn_id,
        "sessionId": session_id,
        "epoch": assigned.epoch,
    })
    .to_string()
}

/// 主会话异步委派通知 `turn` 帧：前端仅据此挂载独立运行卡，不重置主朗读队列。
pub(super) fn handoff_turn_json(
    interaction_id: &str,
    epoch: u32,
    session_id: &str,
    instruction: &str,
) -> String {
    serde_json::json!({
        "type": "turn",
        "interactionId": interaction_id,
        "turnId": format!("{interaction_id}:{epoch}"),
        "sessionId": session_id,
        "epoch": epoch,
        "background": true,
        "text": instruction,
    })
    .to_string()
}

/// `final` 帧：定稿转写先给眼睛，再进入提交。
pub(super) fn final_json(
    utterance_seq: u32,
    text: &str,
    start_ms: u64,
    end_ms: u64,
    finalize_ms: u64,
) -> String {
    serde_json::json!({
        "type": "final",
        "utteranceSeq": utterance_seq,
        "text": text,
        "startMs": start_ms,
        "endMs": end_ms,
        "finalizeMs": finalize_ms,
    })
    .to_string()
}

/// `stopAudio` 帧。
pub(super) fn stop_audio_json(stop: &StopAudio) -> String {
    serde_json::json!({
        "type": "stopAudio",
        "epoch": stop.epoch,
        "reason": stop.reason,
    })
    .to_string()
}

/// `submit_rejected` 错误帧：阶段固定 `thinking`，会话保持。
pub(super) fn submit_rejected_json(reason: &str) -> String {
    let failure = VoiceFailure::TurnRejected {
        code: reason.to_owned(),
    };
    serde_json::json!({
        "type": "error",
        "code": failure.code(),
        "stage": "thinking",
        "retryable": failure.retryable(),
        "message": failure.user_message(),
    })
    .to_string()
}

/// 停播回执超时的 `internal` 错误帧；阶段是 `playback`（PROTOCOL §4.2）。
pub(super) fn drain_timeout_json() -> String {
    let failure = VoiceFailure::Internal {
        detail: "停播回执超时".to_owned(),
    };
    serde_json::json!({
        "type": "error",
        "code": failure.code(),
        "stage": "playback",
        "retryable": failure.retryable(),
        "message": failure.user_message(),
    })
    .to_string()
}

#[cfg(test)]
#[path = "gateway_voice_turn_tests.rs"]
mod tests;
