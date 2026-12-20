//! 语音双脑与语音模式提示词模板渲染：集中维护在 `axon-prompts`，避免各 crate 散落硬编码提示文案。

use std::borrow::Cow;

use crate::{normalize_line_endings, render_template};

const VOICE_DEFAULT_PERSONA_TEMPLATE: &str = include_str!("../templates/voice/default_persona.md");
const VOICE_FRONT_BRAIN_SYSTEM_TEMPLATE: &str =
    include_str!("../templates/voice/front_brain_system.md");
const VOICE_FRONT_BRAIN_TONE_TAGS_TEMPLATE: &str =
    include_str!("../templates/voice/front_brain_tone_tags.md");
const VOICE_SESSION_CONTEXT_TEMPLATE: &str =
    include_str!("../templates/voice/front_brain_session_context.md");
const VOICE_HANDOFF_SNAPSHOT_TEMPLATE: &str =
    include_str!("../templates/voice/front_brain_handoff_snapshot.md");
const VOICE_BUDGET_WARNING_TEMPLATE: &str =
    include_str!("../templates/voice/front_brain_budget_warning.md");
const VOICE_ANNOUNCEMENT_COMPLETED_TEMPLATE: &str =
    include_str!("../templates/voice/announcement_completed.md");
const VOICE_ANNOUNCEMENT_COMPLETED_BRIEF_TEMPLATE: &str =
    include_str!("../templates/voice/announcement_completed_brief.md");
const VOICE_ANNOUNCEMENT_FAILED_TEMPLATE: &str =
    include_str!("../templates/voice/announcement_failed.md");
const VOICE_ANNOUNCEMENT_QUESTION_TEMPLATE: &str =
    include_str!("../templates/voice/announcement_question.md");
const VOICE_BACKEND_MODE_HINT_TEMPLATE: &str =
    include_str!("../templates/voice/backend_voice_mode.md");
const VOICE_HANDOFF_CONTEXT_TEMPLATE: &str = include_str!("../templates/voice/handoff_context.md");
const VOICE_ASR_CORRECTION_SYSTEM_TEMPLATE: &str =
    include_str!("../templates/voice/asr_correction_system.md");

/// 语音提示词模板类型，供审计与快照校验使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceTemplateKind {
    /// `SOUL.md` 缺失时的中性默认语音人格提示。
    DefaultPersona,
    /// 前脑纯静态 `system` 交互与委派规则。
    FrontBrainSystem,
    /// 拼接到前脑静态 `system` 尾部的当前 TTS 模型语气标签说明。
    FrontBrainToneTags,
    /// 尾部动态绑定会话上下文片段。
    FrontBrainSessionContext,
    /// 尾部动态主会话委派快照片段。
    FrontBrainHandoffSnapshot,
    /// 尾部动态窗口预算预警注记。
    FrontBrainBudgetWarning,
    /// 主会话委派完成插话（含摘要）。
    AnnouncementCompleted,
    /// 主会话委派完成插话（无摘要简版）。
    AnnouncementCompletedBrief,
    /// 主会话委派失败插话。
    AnnouncementFailed,
    /// 主会话委派发起待确认提问插话。
    AnnouncementQuestion,
    /// 后端执行环境上下文中的语音输出模式提示。
    BackendVoiceModeHint,
    /// 前脑委派主会话时附带的近期语音对话近况。
    HandoffContext,
    /// 语音转写轻量后处理纠错系统提示词。
    AsrCorrectionSystem,
}

/// 渲染尾部主会话委派快照的单条描述输入。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceHandoffSnapshotItem<'a> {
    /// 前脑可读短委派标识（如 `handoff-1`）。
    pub handoff_id: &'a str,
    /// 当前状态标签（如 `running` / `waiting_question` / `completed` / `failed` / `cancelled`）。
    pub status: &'a str,
    /// 委派给主会话的处理事项说明。
    pub instruction: &'a str,
    /// 若正在等待用户口头作答，给出 `(call_id, question_summary)`。
    pub pending_question: Option<(&'a str, &'a str)>,
    /// 已收口委派的结论摘要（完成结果或失败原因）。
    pub outcome: Option<&'a str>,
    /// 仍在进行中的委派已等待秒数；已收口条目为 `None`。
    pub elapsed_secs: Option<u64>,
}

/// 返回语音模板原始文本，供审计与测试检查。
#[must_use]
pub fn voice_template_source(kind: VoiceTemplateKind) -> Cow<'static, str> {
    Cow::Borrowed(match kind {
        VoiceTemplateKind::DefaultPersona => VOICE_DEFAULT_PERSONA_TEMPLATE,
        VoiceTemplateKind::FrontBrainSystem => VOICE_FRONT_BRAIN_SYSTEM_TEMPLATE,
        VoiceTemplateKind::FrontBrainToneTags => VOICE_FRONT_BRAIN_TONE_TAGS_TEMPLATE,
        VoiceTemplateKind::FrontBrainSessionContext => VOICE_SESSION_CONTEXT_TEMPLATE,
        VoiceTemplateKind::FrontBrainHandoffSnapshot => VOICE_HANDOFF_SNAPSHOT_TEMPLATE,
        VoiceTemplateKind::FrontBrainBudgetWarning => VOICE_BUDGET_WARNING_TEMPLATE,
        VoiceTemplateKind::AnnouncementCompleted => VOICE_ANNOUNCEMENT_COMPLETED_TEMPLATE,
        VoiceTemplateKind::AnnouncementCompletedBrief => {
            VOICE_ANNOUNCEMENT_COMPLETED_BRIEF_TEMPLATE
        }
        VoiceTemplateKind::AnnouncementFailed => VOICE_ANNOUNCEMENT_FAILED_TEMPLATE,
        VoiceTemplateKind::AnnouncementQuestion => VOICE_ANNOUNCEMENT_QUESTION_TEMPLATE,
        VoiceTemplateKind::BackendVoiceModeHint => VOICE_BACKEND_MODE_HINT_TEMPLATE,
        VoiceTemplateKind::HandoffContext => VOICE_HANDOFF_CONTEXT_TEMPLATE,
        VoiceTemplateKind::AsrCorrectionSystem => VOICE_ASR_CORRECTION_SYSTEM_TEMPLATE,
    })
}

/// 渲染缺失 `SOUL.md` 时使用的中性兜底语音人格提示。
#[must_use]
pub fn render_voice_default_persona() -> String {
    normalize_line_endings(VOICE_DEFAULT_PERSONA_TEMPLATE.trim())
}

/// 渲染当前 TTS 模型配置的语气标签说明（每条渲染为 `- 标签` 或 `- 标签：含义`）；未配置或全空白时返回 `None`。
#[must_use]
pub fn render_voice_front_brain_tone_tags(tone_tags: &[String]) -> Option<String> {
    let clean_tags: Vec<String> = tone_tags
        .iter()
        .map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty())
        .take(32)
        .map(|tag| format!("- {tag}"))
        .collect();
    if clean_tags.is_empty() {
        return None;
    }
    Some(normalize_line_endings(
        render_template(
            VOICE_FRONT_BRAIN_TONE_TAGS_TEMPLATE,
            &[("tone_tags", clean_tags.join("\n"))],
        )
        .trim(),
    ))
}

/// 组装纯静态语音前脑 `system` 前缀：仅含同源人格与固定口语/委派规则（不含语气标签）。
#[must_use]
pub fn render_voice_front_brain_system_prompt(persona_instructions: &str) -> String {
    render_voice_front_brain_system_prompt_with_tone_tags(persona_instructions, &[])
}

/// 组装静态语音前脑 `system` 前缀：同源人格 + 固定交互规则 + 可选 TTS 语气标签说明。
#[must_use]
pub fn render_voice_front_brain_system_prompt_with_tone_tags(
    persona_instructions: &str,
    tone_tags: &[String],
) -> String {
    let mut sections = Vec::with_capacity(3);
    let persona = persona_instructions.trim();
    if !persona.is_empty() {
        sections.push(persona.to_owned());
    }
    sections.push(normalize_line_endings(
        VOICE_FRONT_BRAIN_SYSTEM_TEMPLATE.trim(),
    ));
    if let Some(tone_section) = render_voice_front_brain_tone_tags(tone_tags) {
        sections.push(tone_section);
    }
    sections.join("\n\n")
}

/// 渲染语音转写轻量纠错系统提示词。
#[must_use]
pub fn render_voice_asr_correction_system_prompt() -> String {
    normalize_line_endings(VOICE_ASR_CORRECTION_SYSTEM_TEMPLATE.trim())
}

/// 将当前绑定主会话标识渲染为尾部动态注入上下文；空串返回 `None`。
#[must_use]
pub fn render_voice_front_brain_session_context(session_id: &str) -> Option<String> {
    render_voice_front_brain_session_context_with_terms(session_id, &[])
}

/// 将当前绑定主会话标识及工作区高频术语渲染为同会话不变的上下文；空串返回 `None`。
#[must_use]
pub fn render_voice_front_brain_session_context_with_terms(
    session_id: &str,
    terms: &[String],
) -> Option<String> {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean_terms: Vec<&str> = terms
        .iter()
        .map(|term| term.trim())
        .filter(|term| !term.is_empty())
        .take(80)
        .collect();
    let terms_block = if clean_terms.is_empty() {
        String::new()
    } else {
        format!(
            "\n工作区常见术语（用于同音纠偏）：{}",
            clean_terms.join("、")
        )
    };
    Some(normalize_line_endings(
        render_template(
            VOICE_SESSION_CONTEXT_TEMPLATE,
            &[
                ("session_id", trimmed.to_owned()),
                ("workspace_terms_block", terms_block),
            ],
        )
        .trim(),
    ))
}

/// 将实时主会话委派快照渲染为尾部动态注入片段；无条目时返回 `None`。
#[must_use]
pub fn render_voice_front_brain_handoff_snapshot(
    items: &[VoiceHandoffSnapshotItem<'_>],
) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let formatted_items = items
        .iter()
        .map(|item| {
            let status_text = match item.status {
                "running" | "Running" => "正在处理",
                "waiting_question" | "WaitingQuestion" => "等你确认",
                "completed" | "Completed" => "已办妥",
                "failed" | "Failed" => "未能完成",
                "cancelled" | "Cancelled" => "已取消",
                other => other,
            };
            let mut line = format!(
                "- [{}] {}「{}」",
                item.handoff_id, status_text, item.instruction
            );
            if let Some(secs) = item.elapsed_secs {
                line.push_str(&format!(" 已等待约 {} 分 {} 秒", secs / 60, secs % 60));
            }
            if let Some((call_id, summary)) = item.pending_question {
                line.push_str(&format!("（待作答标识 {call_id} 问题={summary}）"));
            }
            if let Some(outcome) = item.outcome.map(str::trim).filter(|text| !text.is_empty()) {
                line.push_str(&format!("（结论：{outcome}）"));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(normalize_line_endings(
        render_template(
            VOICE_HANDOFF_SNAPSHOT_TEMPLATE,
            &[("items", formatted_items)],
        )
        .trim(),
    ))
}

/// 渲染前脑软水位预算预警文案，引导调用 `compact_context` 开启新窗口。
#[must_use]
pub fn render_voice_front_brain_budget_warning(pairs: usize, estimated_tokens: u64) -> String {
    normalize_line_endings(
        render_template(
            VOICE_BUDGET_WARNING_TEMPLATE,
            &[
                ("pairs", pairs.to_string()),
                ("estimated_tokens", estimated_tokens.to_string()),
            ],
        )
        .trim(),
    )
}

/// 渲染主会话委派完成后的前脑安全插话播报指令。
#[must_use]
pub fn render_voice_announcement_completed(
    handoff_id: &str,
    instruction: &str,
    summary: &str,
) -> String {
    let trimmed_summary = summary.trim();
    let rendered = if trimmed_summary.is_empty() {
        render_template(
            VOICE_ANNOUNCEMENT_COMPLETED_BRIEF_TEMPLATE,
            &[
                ("handoff_id", handoff_id.to_owned()),
                ("instruction", instruction.to_owned()),
            ],
        )
    } else {
        render_template(
            VOICE_ANNOUNCEMENT_COMPLETED_TEMPLATE,
            &[
                ("handoff_id", handoff_id.to_owned()),
                ("instruction", instruction.to_owned()),
                ("summary", trimmed_summary.to_owned()),
            ],
        )
    };
    normalize_line_endings(rendered.trim())
}

/// 渲染主会话委派等待用户口头作答时的前脑安全插话指令。
#[must_use]
pub fn render_voice_announcement_question(
    handoff_id: &str,
    call_id: &str,
    summary: &str,
) -> String {
    normalize_line_endings(
        render_template(
            VOICE_ANNOUNCEMENT_QUESTION_TEMPLATE,
            &[
                ("handoff_id", handoff_id.to_owned()),
                ("call_id", call_id.to_owned()),
                ("summary", summary.to_owned()),
            ],
        )
        .trim(),
    )
}

/// 渲染主会话委派失败或被拒绝后的前脑安全插话指令。
#[must_use]
pub fn render_voice_announcement_failed(
    handoff_id: &str,
    instruction: &str,
    reason: &str,
) -> String {
    let trimmed = reason.trim();
    let effective_reason = if trimmed.is_empty() {
        "执行失败"
    } else {
        trimmed
    };
    normalize_line_endings(
        render_template(
            VOICE_ANNOUNCEMENT_FAILED_TEMPLATE,
            &[
                ("handoff_id", handoff_id.to_owned()),
                ("instruction", instruction.to_owned()),
                ("reason", effective_reason.to_owned()),
            ],
        )
        .trim(),
    )
}

/// 渲染后端环境上下文的语音输出模式提示。
#[must_use]
pub fn render_voice_mode_environment_hint() -> String {
    normalize_line_endings(VOICE_BACKEND_MODE_HINT_TEMPLATE.trim())
}

/// 把委派事项与近期语音对话近况拼成交给主会话的正文；近况为空时只交事项本身。
#[must_use]
pub fn render_voice_handoff_content(instruction: &str, recent: &str) -> String {
    let recent = recent.trim();
    if recent.is_empty() {
        return instruction.trim().to_owned();
    }
    normalize_line_endings(
        render_template(
            VOICE_HANDOFF_CONTEXT_TEMPLATE,
            &[
                ("instruction", instruction.trim().to_owned()),
                ("recent", recent.to_owned()),
            ],
        )
        .trim(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_templates_are_non_empty_clean_and_avoid_goal_or_job_confusion() {
        let kinds = [
            VoiceTemplateKind::DefaultPersona,
            VoiceTemplateKind::FrontBrainSystem,
            VoiceTemplateKind::FrontBrainToneTags,
            VoiceTemplateKind::FrontBrainSessionContext,
            VoiceTemplateKind::FrontBrainHandoffSnapshot,
            VoiceTemplateKind::FrontBrainBudgetWarning,
            VoiceTemplateKind::AnnouncementCompleted,
            VoiceTemplateKind::AnnouncementCompletedBrief,
            VoiceTemplateKind::AnnouncementFailed,
            VoiceTemplateKind::AnnouncementQuestion,
            VoiceTemplateKind::BackendVoiceModeHint,
            VoiceTemplateKind::HandoffContext,
            VoiceTemplateKind::AsrCorrectionSystem,
        ];
        for kind in kinds {
            let source = voice_template_source(kind);
            assert!(!source.trim().is_empty(), "{kind:?} 不应为空");
            assert!(
                !source.contains("后台任务"),
                "{kind:?} 不应使用会与 Jobs 混淆的「后台任务」：{source}"
            );
            assert!(
                !source.contains("目标") && !source.to_ascii_lowercase().contains("goal"),
                "{kind:?} 不应使用会与 Goal 混淆的「目标/goal」：{source}"
            );
            assert!(
                !source.contains('–') && !source.contains('—'),
                "{kind:?} 不应含 en/em 破折号：{source}"
            );
        }
    }

    #[test]
    fn voice_renderers_substitute_placeholders_and_keep_system_prompt_static() {
        assert!(render_voice_default_persona().contains("不用 markdown"));
        let sys_a = render_voice_front_brain_system_prompt("精简搭档");
        let sys_b = render_voice_front_brain_system_prompt("精简搭档");
        assert_eq!(sys_a, sys_b);
        assert!(sys_a.contains("handoff_to_agent"));
        assert!(sys_a.contains("compact_context"));

        assert!(render_voice_front_brain_session_context("  ").is_none());
        let session_ctx = render_voice_front_brain_session_context("sess-01").expect("会话上下文");
        assert!(session_ctx.contains("<voice-session-context>"));
        assert!(!session_ctx.contains("session_id="));
        assert!(!session_ctx.contains("{{ "));

        assert!(render_voice_front_brain_handoff_snapshot(&[]).is_none());
        let snap = render_voice_front_brain_handoff_snapshot(&[VoiceHandoffSnapshotItem {
            handoff_id: "handoff-1",
            status: "waiting_question",
            instruction: "修复构建配置",
            pending_question: Some(("call-9", "是否覆盖旧配置")),
            outcome: None,
            elapsed_secs: Some(95),
        }])
        .expect("非空委派应渲染快照");
        assert!(snap.contains("<voice-handoff-snapshot>"));
        assert!(snap.contains("[handoff-1]"));
        assert!(snap.contains("等你确认"));
        assert!(snap.contains("已等待约 1 分 35 秒"));
        assert!(snap.contains("待作答标识 call-9"));
        assert!(!snap.contains("{{ "));

        let warning = render_voice_front_brain_budget_warning(14, 4600);
        assert!(warning.contains("14 轮"));
        assert!(warning.contains("4600"));
        assert!(!warning.contains("{{ "));

        let done = render_voice_announcement_completed("handoff-1", "跑单测", "全部通过");
        assert!(done.contains("跑单测"));
        assert!(done.contains("全部通过"));
        assert!(!done.contains("handoff-1"));
        assert!(!done.contains("（内部编号"));
        assert!(!done.contains("{{ "));

        let done_brief = render_voice_announcement_completed("handoff-2", "检查日志", "  ");
        assert!(!done_brief.contains("handoff-2"));
        assert!(!done_brief.contains("{{ "));

        let failed = render_voice_announcement_failed("handoff-3", "修复测试", "工具超时");
        assert!(failed.contains("修复测试"));
        assert!(failed.contains("工具超时"));
        assert!(!failed.contains("handoff-3"));
        assert!(!failed.contains("{{ "));

        let question = render_voice_announcement_question("handoff-1", "call-9", "确认覆盖？");
        assert!(question.contains("确认覆盖？"));
        assert!(!question.contains("callId=call-9"));
        assert!(!question.contains("{{ "));

        let voice_hint = render_voice_mode_environment_hint();
        assert!(voice_hint.contains("voice_mode: true"));
        assert!(voice_hint.contains("探索约束"));
        assert!(voice_hint.contains("红线不降级"));
        assert!(render_voice_asr_correction_system_prompt().contains("语音转写纠错器"));
        let ctx_with_terms = render_voice_front_brain_session_context_with_terms(
            "sess-01",
            &["Axon".to_owned(), "Tauri".to_owned()],
        )
        .expect("带术语的会话上下文");
        assert!(ctx_with_terms.contains("Axon、Tauri"));
        assert!(!ctx_with_terms.contains("{{ "));
    }

    #[test]
    fn front_brain_system_and_announcements_hide_internal_dispatch_details() {
        let system = render_voice_front_brain_system_prompt("");
        assert!(system.contains("隐藏内部调度与实现细节"));
        assert!(system.contains("绝不先反问是否要执行"));

        let completed = render_voice_announcement_completed("handoff-1", "查天气", "晴天");
        assert!(completed.contains("第一人称"));
        assert!(completed.contains("不要提及内部编号"));

        let completed_brief = render_voice_announcement_completed("handoff-2", "查日志", "");
        assert!(completed_brief.contains("第一人称"));
        assert!(completed_brief.contains("不要提及内部编号"));

        let failed = render_voice_announcement_failed("handoff-3", "跑单测", "超时");
        assert!(failed.contains("第一人称"));
        assert!(failed.contains("不要提及内部编号"));

        let question = render_voice_announcement_question("handoff-4", "call-4", "是否继续");
        assert!(question.contains("第一人称"));
        assert!(question.contains("不要提及内部编号"));
    }

    #[test]
    fn announcements_never_embed_internal_ids_in_spoken_prompt() {
        let templates = [
            VoiceTemplateKind::AnnouncementCompleted,
            VoiceTemplateKind::AnnouncementCompletedBrief,
            VoiceTemplateKind::AnnouncementFailed,
            VoiceTemplateKind::AnnouncementQuestion,
        ];
        for kind in templates {
            let source = voice_template_source(kind);
            assert!(
                !source.contains("{{ handoff_id }}"),
                "{kind:?} 不应渲染内部编号"
            );
            assert!(
                !source.contains("{{ call_id }}"),
                "{kind:?} 不应渲染 callId"
            );
            assert!(!source.contains("内部编号 {{"), "{kind:?} 不应出现编号占位");
        }
        assert!(
            !voice_template_source(VoiceTemplateKind::FrontBrainSessionContext)
                .contains("session_id=")
        );
        assert!(
            voice_template_source(VoiceTemplateKind::FrontBrainSystem).contains("已过约 30 秒")
        );
    }

    #[test]
    fn front_brain_tone_tags_only_inject_when_configured() {
        assert!(render_voice_front_brain_tone_tags(&[]).is_none());
        assert!(render_voice_front_brain_tone_tags(&["   ".to_owned()]).is_none());

        let base = render_voice_front_brain_system_prompt("精简搭档");
        assert!(!base.contains("[tone:"));

        let with_tags = render_voice_front_brain_system_prompt_with_tone_tags(
            "精简搭档",
            &["[sad]：悲伤".to_owned(), "[amazed]：惊叹".to_owned()],
        );
        assert!(with_tags.contains("[tone:标签]"));
        assert!(with_tags.contains("- [sad]：悲伤\n- [amazed]：惊叹"));
        assert!(!with_tags.contains("{{ "));
    }
}
