//! 语音双脑的主会话异步委派台账与安全插话器（SafeAnnouncer）。
//!
//! - [`VoiceHandoffRegistry`] 追踪当前语音会话转交主会话异步执行的 `Interaction`，
//!   提供 15 秒语义防重、前脑尾部快照投影，以及仅停止事件订阅（绝不中止主会话
//!   `Agent Run`）的 [`Drop`] 保护；
//! - [`SafeAnnouncer`] 队列缓存主会话委派完成与提问通知，严格等到会话处于安静的
//!   `Listening`（无用户语音识别中且前脑空闲）才出声播报，播报提示词委托 `axon_prompts` 渲染。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axon_prompts::{
    render_voice_announcement_completed, render_voice_announcement_failed,
    render_voice_announcement_question,
};

use super::gateway_voice_metrics::VoiceMetrics;
use super::gateway_voice_turn::TurnPhase;
use super::voice_front_brain::{FrontBrainHandoffSnapshot, FrontBrainPendingQuestion};

#[path = "gateway_voice_progress.rs"]
mod progress;
use progress::{ProgressAnnouncements, ProgressOutcome};

/// 同事项语义去重时间窗口：15 秒内正在运行同事项委派时直接复用，不重复派单。
const HANDOFF_DEDUP_WINDOW: Duration = Duration::from_secs(15);
/// 安全播报队列上限：超限时优先淘汰最早过程句，终态结果永不因积压被挤掉。
const MAX_SAFE_ANNOUNCEMENTS: usize = 64;
/// 台账容量上限：超限时只淘汰已收口的最早记录，进行中的委派永不被挤掉。
const MAX_HANDOFF_ENTRIES: usize = 32;
/// 委派结果、失败原因与提问摘要的保留字数上限，防止超长工具输出撑大台账与播报提示词。
const MAX_SUMMARY_CHARS: usize = 400;

/// 截断到 [`MAX_SUMMARY_CHARS`] 个字符：优先在句末收尾，否则硬截并标明省略；未超限时原样返回。
#[must_use]
pub(super) fn clip_summary(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= MAX_SUMMARY_CHARS {
        return text.to_owned();
    }
    let window = &chars[..MAX_SUMMARY_CHARS];
    let cut = window
        .iter()
        .rposition(|ch| matches!(ch, '。' | '！' | '？' | '；' | '\n'))
        .filter(|pos| *pos >= MAX_SUMMARY_CHARS / 2)
        .map(|pos| pos + 1)
        .unwrap_or(MAX_SUMMARY_CHARS);
    let mut clipped: String = window[..cut].iter().collect();
    clipped.push_str("（其余细节已省略）");
    clipped
}

/// `cancel_handoff` 的目标判定：只有正在占用主会话运行轮的委派才允许真正中止。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CancelTarget {
    /// 没有任何进行中的委派。
    NoActive,
    /// 指定编号不存在。
    NotFound(String),
    /// 指定委派已经收口，不再需要取消。
    AlreadyFinished(String),
    /// 指定委派仍在排队，主会话正在跑的是更早的那一条；不能为它中止别人的运行轮。
    Queued(String),
    /// 目标就是正在运行的那一条。
    Running(String),
}

/// 主会话委派生命周期状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum VoiceHandoffStatus {
    /// 主会话 `Agent Run` 正在异步执行中。
    Running,
    /// 主会话工具发起 `ask_user_question`，等待用户口头答复。
    WaitingQuestion { call_id: String, summary: String },
    /// 主会话委派已正常完成。
    Completed(String),
    /// 主会话委派执行失败或订阅异常结束。
    Failed(String),
    /// 用户明确通过 `cancel_handoff` 中止了该委派。
    Cancelled,
}

impl VoiceHandoffStatus {
    const fn label(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingQuestion { .. } => "waiting_question",
            Self::Completed(_) => "completed",
            Self::Failed(_) => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn is_active(&self) -> bool {
        matches!(self, Self::Running | Self::WaitingQuestion { .. })
    }
}

/// 单条主会话异步委派记录。
#[derive(Debug)]
pub(super) struct VoiceHandoffEntry {
    pub(super) handoff_id: String,
    pub(super) interaction_id: String,
    pub(super) instruction: String,
    normalized_instruction: String,
    pub(super) status: VoiceHandoffStatus,
    pub(super) stop_flag: Arc<AtomicBool>,
    pub(super) dispatched_at: Instant,
}

/// 单会话的语音主会话委派台账。
#[derive(Debug, Default)]
pub(super) struct VoiceHandoffRegistry {
    next_seq: u32,
    entries: Vec<VoiceHandoffEntry>,
}

impl VoiceHandoffRegistry {
    /// 创建空委派台账。
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// 是否仍有主会话委派在运行或等待用户作答。
    #[must_use]
    pub(super) fn has_active(&self) -> bool {
        self.entries.iter().any(|entry| entry.status.is_active())
    }

    /// 15 秒语义去重检查：若同事项委派仍在运行或等待提问，返回其 `handoff_id`。
    #[must_use]
    pub(super) fn check_duplicate(&self, instruction: &str, now: Instant) -> Option<String> {
        let normalized = normalize_instruction(instruction);
        if normalized.is_empty() {
            return None;
        }
        self.entries
            .iter()
            .rev()
            .find(|entry| {
                entry.status.is_active()
                    && entry.normalized_instruction == normalized
                    && now.saturating_duration_since(entry.dispatched_at) < HANDOFF_DEDUP_WINDOW
            })
            .map(|entry| entry.handoff_id.clone())
    }

    /// 登记一条新派发的主会话委派，分配单调短 ID（`handoff-1` 起）。
    pub(super) fn register(
        &mut self,
        interaction_id: String,
        instruction: String,
        stop_flag: Arc<AtomicBool>,
        now: Instant,
    ) -> String {
        self.next_seq = self.next_seq.saturating_add(1);
        let handoff_id = format!("handoff-{}", self.next_seq);
        let normalized_instruction = normalize_instruction(&instruction);
        self.evict_finished_over_capacity();
        self.entries.push(VoiceHandoffEntry {
            handoff_id: handoff_id.clone(),
            interaction_id,
            instruction,
            normalized_instruction,
            status: VoiceHandoffStatus::Running,
            stop_flag,
            dispatched_at: now,
        });
        handoff_id
    }

    /// 容量到顶时淘汰最早的已收口记录；进行中的委派一条都不淘汰。
    fn evict_finished_over_capacity(&mut self) {
        while self.entries.len() >= MAX_HANDOFF_ENTRIES {
            let Some(index) = self
                .entries
                .iter()
                .position(|entry| !entry.status.is_active())
            else {
                break;
            };
            self.entries.remove(index);
        }
    }

    /// 判定 `cancel_handoff` 该不该真正中止主会话运行轮。
    ///
    /// 主会话同一时刻只跑一轮，最早的进行中委派就是占着运行轮的那一条；
    /// 指定了更晚排队的编号时中止运行轮会误杀别人的任务，因此只报告排队事实。
    #[must_use]
    pub(super) fn cancel_target(&self, handoff_id: Option<&str>) -> CancelTarget {
        let head = self.entries.iter().find(|entry| entry.status.is_active());
        let needle = handoff_id.map(str::trim).filter(|id| !id.is_empty());
        match (needle, head) {
            (None, None) => CancelTarget::NoActive,
            (None, Some(entry)) => CancelTarget::Running(entry.handoff_id.clone()),
            (Some(id), head) => {
                let Some(entry) = self.entries.iter().find(|entry| entry.handoff_id == id) else {
                    return CancelTarget::NotFound(id.to_owned());
                };
                if !entry.status.is_active() {
                    return CancelTarget::AlreadyFinished(id.to_owned());
                }
                match head {
                    Some(running) if running.handoff_id == entry.handoff_id => {
                        CancelTarget::Running(entry.handoff_id.clone())
                    }
                    _ => CancelTarget::Queued(id.to_owned()),
                }
            }
        }
    }

    /// 更新指定 `interaction_id` 对应委派为等待提问状态，并返回其 `handoff_id`。
    pub(super) fn mark_waiting_question(
        &mut self,
        interaction_id: &str,
        call_id: String,
        summary: String,
    ) -> Option<String> {
        let entry = self
            .entries
            .iter_mut()
            .rev()
            .find(|entry| entry.interaction_id == interaction_id)?;
        entry.status = VoiceHandoffStatus::WaitingQuestion {
            call_id,
            summary: clip_summary(&summary),
        };
        Some(entry.handoff_id.clone())
    }

    /// 该提问是否仍在等待作答；已作答、已取消或已收口的提问不应再被口头转述。
    #[must_use]
    pub(super) fn is_question_pending(&self, call_id: &str) -> bool {
        self.entries.iter().any(|entry| {
            matches!(
                &entry.status,
                VoiceHandoffStatus::WaitingQuestion { call_id: cid, .. } if cid == call_id
            )
        })
    }

    /// 提问作答落地后，将对应的委派切回运行态。
    pub(super) fn resume_after_answer(&mut self, call_id: &str) {
        for entry in self.entries.iter_mut().rev() {
            if matches!(
                &entry.status,
                VoiceHandoffStatus::WaitingQuestion { call_id: cid, .. } if cid == call_id
            ) {
                entry.status = VoiceHandoffStatus::Running;
                break;
            }
        }
    }

    /// 标记指定 `interaction_id` 对应委派为已完成并停止订阅循环。
    pub(super) fn mark_completed(
        &mut self,
        interaction_id: &str,
        summary: String,
    ) -> Option<(String, String)> {
        let entry = self
            .entries
            .iter_mut()
            .rev()
            .find(|entry| entry.interaction_id == interaction_id)?;
        entry.stop_flag.store(true, Ordering::Relaxed);
        if !entry.status.is_active() {
            return None;
        }
        entry.status = VoiceHandoffStatus::Completed(clip_summary(&summary));
        Some((entry.handoff_id.clone(), entry.instruction.clone()))
    }

    /// 标记指定 `interaction_id` 对应委派为异常失败。
    pub(super) fn mark_failed(
        &mut self,
        interaction_id: &str,
        reason: String,
    ) -> Option<(String, String)> {
        let entry = self
            .entries
            .iter_mut()
            .rev()
            .find(|entry| entry.interaction_id == interaction_id)?;
        entry.stop_flag.store(true, Ordering::Relaxed);
        if !entry.status.is_active() {
            return None;
        }
        entry.status = VoiceHandoffStatus::Failed(clip_summary(&reason));
        Some((entry.handoff_id.clone(), entry.instruction.clone()))
    }

    /// 标记指定 `interaction_id` 对应委派为已取消并停止其事件订阅循环。
    pub(super) fn mark_cancelled_by_interaction(&mut self, interaction_id: &str) -> bool {
        let Some(entry) = self
            .entries
            .iter_mut()
            .rev()
            .find(|entry| entry.interaction_id == interaction_id)
        else {
            return false;
        };
        entry.stop_flag.store(true, Ordering::Relaxed);
        if !entry.status.is_active() {
            return false;
        }
        entry.status = VoiceHandoffStatus::Cancelled;
        true
    }

    /// 标记匹配 `handoff_id`（或最新活跃委派）为已取消并停止其事件订阅线程。
    pub(super) fn mark_cancelled(&mut self, handoff_id: Option<&str>) -> Option<String> {
        let needle = handoff_id.map(str::trim).filter(|id| !id.is_empty());
        let entry = match needle {
            Some(id) => self
                .entries
                .iter_mut()
                .rev()
                .find(|entry| entry.handoff_id == id),
            None => self
                .entries
                .iter_mut()
                .rev()
                .find(|entry| entry.status.is_active()),
        }?;
        entry.stop_flag.store(true, Ordering::Relaxed);
        entry.status = VoiceHandoffStatus::Cancelled;
        Some(entry.handoff_id.clone())
    }

    /// 按可选 `handoff_id` 生成口语化委派进度摘要（供 `query_handoff` 返回）。
    #[must_use]
    pub(super) fn format_status_summary(&self, handoff_id: Option<&str>) -> String {
        let needle = handoff_id.map(str::trim).filter(|id| !id.is_empty());
        if let Some(id) = needle {
            if let Some(entry) = self
                .entries
                .iter()
                .rev()
                .find(|entry| entry.handoff_id == id)
            {
                return format_entry_summary(entry);
            }
            return "没有找到对应的处理记录。".to_owned();
        }
        if self.entries.is_empty() {
            return "目前没有正在处理中的事项。".to_owned();
        }
        self.entries
            .iter()
            .rev()
            .take(5)
            .map(format_entry_summary)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// 导出当前主会话委派快照，供尾部动态注入前脑。
    #[must_use]
    pub(super) fn snapshot(&self) -> Vec<FrontBrainHandoffSnapshot> {
        let now = Instant::now();
        self.entries
            .iter()
            .rev()
            .take(6)
            .map(|entry| {
                let pending_question = match &entry.status {
                    VoiceHandoffStatus::WaitingQuestion { call_id, summary } => {
                        Some(FrontBrainPendingQuestion {
                            call_id: call_id.clone(),
                            summary: summary.clone(),
                        })
                    }
                    _ => None,
                };
                let outcome = match &entry.status {
                    VoiceHandoffStatus::Completed(result) if !result.trim().is_empty() => {
                        Some(result.clone())
                    }
                    VoiceHandoffStatus::Failed(reason) => Some(reason.clone()),
                    _ => None,
                };
                FrontBrainHandoffSnapshot {
                    handoff_id: entry.handoff_id.clone(),
                    interaction_id: entry.interaction_id.clone(),
                    instruction: entry.instruction.clone(),
                    status: entry.status.label().to_owned(),
                    pending_question,
                    outcome,
                    elapsed_secs: entry
                        .status
                        .is_active()
                        .then(|| now.saturating_duration_since(entry.dispatched_at).as_secs()),
                }
            })
            .collect()
    }
}

impl Drop for VoiceHandoffRegistry {
    /// 语音 WS 会话结束时只停止事件订阅线程，绝不向主会话 `Agent Run` 发送取消。
    fn drop(&mut self) {
        for entry in &self.entries {
            entry.stop_flag.store(true, Ordering::Relaxed);
        }
    }
}

/// 待在安静间隙插话播报的主会话委派通知。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SafeAnnouncement {
    /// 主会话委派完成收口。
    Completed {
        handoff_id: String,
        instruction: String,
        summary: String,
    },
    /// 主会话委派执行失败或被拒绝。
    Failed {
        handoff_id: String,
        instruction: String,
        reason: String,
    },
    /// 主会话委派发起用户提问，需口头转述问题。
    Question {
        handoff_id: String,
        call_id: String,
        summary: String,
    },
    /// 主会话执行中的 assistant 过程句。
    Progress { text: String },
}

impl SafeAnnouncement {
    /// 通过 `axon_prompts` 统一模板转成前脑插话播报指令。
    #[must_use]
    pub(super) fn into_prompt_text(self) -> String {
        match self {
            Self::Completed {
                handoff_id,
                instruction,
                summary,
            } => render_voice_announcement_completed(&handoff_id, &instruction, &summary),
            Self::Failed {
                handoff_id,
                instruction,
                reason,
            } => render_voice_announcement_failed(&handoff_id, &instruction, &reason),
            Self::Question {
                handoff_id,
                call_id,
                summary,
            } => render_voice_announcement_question(&handoff_id, &call_id, &summary),
            Self::Progress { text } => {
                format!(
                    "请用第一人称、自然口语、简短且原样地播报下面这句最新进展，不要解释、扩写，也不要提及内部流程：{text}"
                )
            }
        }
    }
}

/// 安全插话器：只在 `Listening` 且用户未开口、前脑空闲时吐出一条待播报通知。
#[derive(Debug, Default)]
pub(super) struct SafeAnnouncer {
    queue: VecDeque<SafeAnnouncement>,
    progress: ProgressAnnouncements,
}

impl SafeAnnouncer {
    /// 创建空队列。
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// 写入待播报事件；超上限时优先淘汰最早过程句，保住完成/失败/提问终态。
    pub(super) fn push(&mut self, item: SafeAnnouncement) {
        if self.queue.len() >= MAX_SAFE_ANNOUNCEMENTS {
            let drop_index = self
                .queue
                .iter()
                .position(|entry| matches!(entry, SafeAnnouncement::Progress { .. }))
                .unwrap_or(0);
            self.queue.remove(drop_index);
        }
        self.queue.push_back(item);
    }

    /// 接收主会话 assistant 增量，把合格过程句按到达顺序排进播报队列。
    ///
    /// 限流丢弃计入 `announce_dropped`，不在这里静默吞掉。
    pub(super) fn observe_progress_delta(
        &mut self,
        interaction_id: &str,
        delta: &str,
        now: Instant,
        metrics: &VoiceMetrics,
    ) {
        let outcomes = self.progress.observe(interaction_id, delta, now);
        let mut dropped = 0_u64;
        for outcome in outcomes {
            match outcome {
                ProgressOutcome::Announce(text) => {
                    self.push(SafeAnnouncement::Progress { text });
                }
                ProgressOutcome::Dropped => dropped = dropped.saturating_add(1),
            }
        }
        if dropped > 0 {
            metrics.record_announce_dropped(dropped);
        }
    }

    /// 主会话轮次结束后释放过程句缓冲与限流状态。
    pub(super) fn forget_progress(&mut self, interaction_id: &str) {
        self.progress.forget(interaction_id);
    }

    /// 队列里是否没有待播报事件。
    #[must_use]
    pub(super) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// 判定当前时刻是否安全可播报：仅允许安静 `Listening` 间隙插话。
    #[must_use]
    pub(super) fn can_announce(phase: TurnPhase, user_speaking: bool, front_busy: bool) -> bool {
        phase == TurnPhase::Listening && !user_speaking && !front_busy
    }

    /// 若有待播报事件且当前安静，则弹出一条；否则继续排队等待下一安全窗口。
    pub(super) fn pop_if_ready(
        &mut self,
        phase: TurnPhase,
        user_speaking: bool,
        front_busy: bool,
    ) -> Option<SafeAnnouncement> {
        if !Self::can_announce(phase, user_speaking, front_busy) {
            return None;
        }
        self.queue.pop_front()
    }
}

fn normalize_instruction(instruction: &str) -> String {
    instruction
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn format_entry_summary(entry: &VoiceHandoffEntry) -> String {
    let suffix = match entry
        .status
        .is_active()
        .then(|| entry.dispatched_at.elapsed().as_secs())
    {
        Some(secs) => format!("（已等待约 {} 分 {} 秒）", secs / 60, secs % 60),
        None => String::new(),
    };
    match &entry.status {
        VoiceHandoffStatus::Running => {
            format!("「{}」正在处理中{}。", entry.instruction, suffix)
        }
        VoiceHandoffStatus::WaitingQuestion { summary, .. } => {
            format!(
                "「{}」正在等你确认：{}{}。",
                entry.instruction, summary, suffix
            )
        }
        VoiceHandoffStatus::Completed(result) => {
            if result.trim().is_empty() {
                format!("「{}」已经完成了。", entry.instruction)
            } else {
                format!("「{}」已经完成了：{}。", entry.instruction, result)
            }
        }
        VoiceHandoffStatus::Failed(reason) => {
            format!("「{}」没能完成：{}。", entry.instruction, reason)
        }
        VoiceHandoffStatus::Cancelled => format!("「{}」已经取消了。", entry.instruction),
    }
}

#[cfg(test)]
#[path = "gateway_voice_handoffs_tests.rs"]
mod tests;
