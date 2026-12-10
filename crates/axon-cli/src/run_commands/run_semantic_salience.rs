//! 语义显著性评估：把一轮的有界事实包交给快速模型，得到五维信号与候选类型。
//!
//! 评估只产出判断，不写记忆；它决定「这一轮值不值得反思」，以及候选进来后按什么
//! 量级过准入。输出被判无效时重试一次（格式类失败重试比重写提示便宜），仍不合法
//! 才整轮丢弃，并在质量表里记成一次拒绝。

use axon_agent_runtime::{
    SEMANTIC_SALIENCE_SCHEMA_VERSION, SemanticSalienceAssessment, SubagentDelegationEntry,
    SubagentInheritance, TurnOutcomeEnvelope,
};

use super::{
    RunRequest,
    run_self_iteration_subagent::{SelfIterationExecutionOptions, execute_self_iteration_subagent},
    run_subagent_executor::RunSubagentExecutionStatus,
};

#[path = "semantic_salience_budget.rs"]
pub(crate) mod semantic_salience_budget;

/// 评估子任务的标签：会话投影与钩子匹配都靠它。
pub(super) const SEMANTIC_SALIENCE_LABEL: &str = "semantic_salience";
/// 轻量评估的单次预算。
///
/// 这个值同时是子代理的 provider 流空闲上限（`run_subagent_executor` 把
/// `max_runtime_ms` 映射成 `RunRequest::timeout`）。反思不是任务正确性的一部分：
/// 首字节都拿不到时继续等只会把治理进程拖长，必须明显小于主回合预算，超预算直接跳过。
const SEMANTIC_SALIENCE_MAX_RUNTIME_MS: u64 = 8_000;
/// 零工具且非偏好/纠正类的短消息门限（字符数），低于该长度的纯寒暄/短问答在本地直接跳过评估。
const SEMANTIC_SALIENCE_SHORT_USER_MSG_CHARS: usize = 60;
const LONG_TERM_SIGNAL_CUES: &[&str] = &[
    "记住",
    "以后",
    "不要",
    "别再",
    "别用",
    "别写",
    "别改",
    "别把",
    "偏好",
    "习惯",
    "喜欢",
    "讨厌",
    "风格",
    "语气",
    "简洁",
    "详细",
    "不对",
    "错了",
    "搞错",
    "应该",
    "必须",
    "总是",
    "永远",
    "我是",
    "我叫",
    "我的",
    "好累",
    "太累",
    "累了",
    "困了",
    "头疼",
    "烦死了",
    "崩溃",
    "算了",
    "prefer",
    "remember",
    "always",
    "never",
    "don't",
    "wrong",
    "instead",
    "style",
    "concise",
    "exhausted",
    "tired",
    "frustrated",
];
const SEMANTIC_SALIENCE_SYSTEM_PROMPT: &str = "你是 AXON 的轻量语义显著性评估器。只判断随附 turn outcome 是否包含值得跨会话复用的长期信息，不执行工具、不延续任务、不依据关键词或正则做判断。执行事实只能来自 runtimeVerified=true 的 evidence；assistantOutcomeSummary 不能单独证明执行。用户明确、稳定、可复用的画像或偏好可引用 userMessageRef；experience、knowledge、procedure 必须同时有运行时执行证据。普通任务、临时状态和一次性事实必须 shouldReflect=false，此时 candidateTypes 与 evidenceRefs 必须为空。specificity 判断本轮结论是否指向具体对象（文件、命令、符号、字段）：泛泛而谈写低分，能说出确切对象才写高分。userAffect 判断用户在本轮表达出的状态，证据不足写 unknown。personaDrift 判断助手回复偏离人格底色的程度（0 至 10000 基点），正常遵循基线时写 0。用户疲劳度写进 userFatigue（low / normal / high）：从措辞、时段与连轴转迹象判断，拿不准填 normal。用户明确表达对说话方式、措辞、语气或详略的偏好时，candidateTypes 使用 style，并把这条偏好本身写进 styleCandidate（不超过 120 字），不要把判断理由写进去。personaDrift 达到 7000 时必须同时给出 driftReason（不超过 80 字），说明偏在哪。只输出符合 schema 的 JSON。";

/// 语义评估的最大尝试次数：格式类失败重试一次，仍不合法才整轮丢弃。
const SEMANTIC_SALIENCE_MAX_ATTEMPTS: u32 = 2;
/// 什么时候该判真：把「值得记」的口径写死，避免评估器一律保守判否。
const SEMANTIC_SALIENCE_DECISION_GUIDE: &str = "\n\n判定口径：只要本轮让助手对「怎么做事」或「这个人怎么工作」多知道一点，就写 shouldReflect=true —— 包括可复用的排查顺序、环境与依赖事实（路径、端口、服务职责、版本约束）、用户对工具与流程的偏好、被运行时验证有效的做法。只有纯查询、纯复述、临时状态与一次性事实才写 false；判 false 时 reason 必须写清「这轮为什么没有可复用结论」。";

/// 一次评估的结果：`completed` 表示子代理真的跑完，`rejected` 表示输出被判不合法。
#[derive(Debug, Default)]
pub(super) struct SemanticAssessmentOutcome {
    pub(super) assessment: Option<SemanticSalienceAssessment>,
    pub(super) completed: bool,
    pub(super) rejected: bool,
    /// 评估被跳过（provider 失败、预算耗尽或输出连续无效）；有值即表示需要留痕的降级原因。
    pub(super) skipped_reason: Option<String>,
}

pub(super) fn assess_semantic_salience(
    request: &RunRequest,
    envelope: &TurnOutcomeEnvelope,
) -> SemanticAssessmentOutcome {
    // 只有 root 才评估：子代理的轮次不是用户的轮次，评出来的信号只会污染人格线。
    if !request.current_agent_path.is_root() {
        return SemanticAssessmentOutcome::default();
    }
    if let Some(reason) = should_skip_semantic_salience_locally(envelope) {
        axon_logger::debug(&format!("语义显著性评估本地快筛跳过：{reason}"));
        return SemanticAssessmentOutcome::default();
    }
    let payload = match semantic_salience_budget::budget_semantic_payload(envelope) {
        Ok(payload) => payload,
        Err(reason) => return skip_semantic_assessment(reason),
    };
    if payload.report.trimmed() {
        axon_logger::warning(&format!(
            "语义显著性评估输入已按 24KiB 预算裁剪：{}",
            payload.report.summary()
        ));
    }
    let message = payload.message;
    let entry = SubagentDelegationEntry {
        dispatch_order: 0,
        label: SEMANTIC_SALIENCE_LABEL.to_owned(),
        task_message: message,
        inheritance: SubagentInheritance::ModelToolsOnly,
        max_runtime_ms: Some(SEMANTIC_SALIENCE_MAX_RUNTIME_MS),
    };
    let mut outcome = SemanticAssessmentOutcome::default();
    for _ in 0..SEMANTIC_SALIENCE_MAX_ATTEMPTS {
        let Some(output) = execute_self_iteration_subagent(
            request,
            &entry,
            SelfIterationExecutionOptions::semantic_salience(),
        ) else {
            return skip_semantic_assessment(
                "评估子代理未产出结果（执行器不可用或 provider 失败）",
            );
        };
        if output.status != RunSubagentExecutionStatus::Completed {
            return skip_semantic_assessment("评估子代理未正常完成（provider 失败或预算耗尽）");
        }
        outcome = completed_semantic_assessment(output.summary.trim(), envelope);
        // 只在输出被判无效时重试：模型偶发不守格式，重试比重写提示更便宜。
        if !outcome.rejected {
            break;
        }
    }
    if outcome.rejected {
        return skip_semantic_assessment(format!(
            "评估输出连续 {SEMANTIC_SALIENCE_MAX_ATTEMPTS} 次不合法"
        ));
    }
    outcome
}

/// 本地零 Token 前置快筛：判断本轮是否有必要调用快速模型做语义显著度评估。
pub(super) fn should_skip_semantic_salience_locally(
    envelope: &TurnOutcomeEnvelope,
) -> Option<&'static str> {
    if envelope.final_status != axon_agent_runtime::TurnFinalStatus::Completed {
        return Some("非完成态回合，本地快筛跳过语义评估");
    }
    let verified_tools = envelope
        .execution_evidence
        .records
        .iter()
        .filter(|record| record.runtime_verified)
        .count();
    let has_user_signal = user_message_may_carry_long_term_signal(&envelope.user_intent_summary);
    if verified_tools == 0 && !has_user_signal {
        return Some("无运行时验证工具回执且为短常规消息，本地快筛跳过语义评估");
    }
    None
}

fn user_message_may_carry_long_term_signal(user_intent_summary: &str) -> bool {
    if user_intent_summary.chars().count() >= SEMANTIC_SALIENCE_SHORT_USER_MSG_CHARS {
        return true;
    }
    let lower = user_intent_summary.to_ascii_lowercase();
    LONG_TERM_SIGNAL_CUES.iter().any(|cue| lower.contains(*cue))
}

/// 记录一次「反思跳过」降级事件。
///
/// 反思不是任务正确性的一部分：跳过必须留痕，但不能向上传播成回合失败。
/// provider 失败的各分支（ttft / 空闲 / 断流 / 解析）都收敛到这里，禁止静默丢错误。
pub(super) fn skip_semantic_assessment(reason: impl Into<String>) -> SemanticAssessmentOutcome {
    let reason = reason.into();
    axon_logger::warning(&format!("语义显著性评估已跳过：{reason}"));
    SemanticAssessmentOutcome {
        skipped_reason: Some(reason),
        ..SemanticAssessmentOutcome::default()
    }
}

pub(super) fn completed_semantic_assessment(
    raw: &str,
    envelope: &TurnOutcomeEnvelope,
) -> SemanticAssessmentOutcome {
    let assessment = parse_semantic_assessment(raw, envelope);
    SemanticAssessmentOutcome {
        rejected: assessment.is_none(),
        assessment,
        completed: true,
        skipped_reason: None,
    }
}

pub(super) fn parse_semantic_assessment(
    raw: &str,
    envelope: &TurnOutcomeEnvelope,
) -> Option<SemanticSalienceAssessment> {
    let assessment: SemanticSalienceAssessment = serde_json::from_str(raw).ok()?;
    assessment.is_valid_for(envelope).then_some(assessment)
}

/// 评估输出的 JSON Schema；供结构化输出通道与 prompt-only 降级共用。
///
/// 契约按 Provider **严格模式**写：`strict: true` 的网关（tokenplus 等）要求 `required`
/// 覆盖 `properties` 的每一个键，缺键会被直接拒收为 400 `invalid_json_schema`，整轮评估
/// 变成白跑。因此「可选」只能用 nullable 表达，不能靠「不写进 required」表达。
pub(super) fn semantic_salience_output_schema() -> serde_json::Value {
    let signal = serde_json::json!({ "type": "integer", "minimum": 0, "maximum": 10_000 });
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "schemaVersion": { "type": "integer", "const": SEMANTIC_SALIENCE_SCHEMA_VERSION },
            "shouldReflect": { "type": "boolean" },
            "candidateTypes": {
                "type": "array",
                "items": { "type": "string", "enum": ["profile", "preference", "experience", "knowledge", "procedure", "style"] }
            },
            "signals": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "identityRelevance": signal.clone(),
                    "stability": signal.clone(),
                    "futureUtility": signal.clone(),
                    "novelty": signal.clone(),
                    "correctionStrength": signal.clone(),
                    "verificationStrength": signal.clone(),
                    "scopeConfidence": signal.clone(),
                    "specificity": signal
                },
                "required": ["identityRelevance", "stability", "futureUtility", "novelty", "correctionStrength", "verificationStrength", "scopeConfidence", "specificity"]
            },
            "evidenceRefs": { "type": "array", "items": { "type": "string" } },
            "reason": { "type": "string", "minLength": 1, "maxLength": 500 },
            "userAffect": { "type": ["string", "null"], "enum": ["neutral", "positive", "frustrated", "urgent", "unknown", null] },
            "userFatigue": { "type": ["string", "null"], "enum": ["low", "normal", "high", null] },
            "personaDrift": { "type": "integer", "minimum": 0, "maximum": 10_000 },
            "driftReason": { "type": ["string", "null"], "minLength": 1, "maxLength": 80 },
            "styleCandidate": { "type": ["string", "null"], "minLength": 1, "maxLength": 120 }
        },
        "required": ["schemaVersion", "shouldReflect", "candidateTypes", "signals", "evidenceRefs", "reason", "userAffect", "userFatigue", "personaDrift", "driftReason", "styleCandidate"]
    })
}

/// 语义评估的系统提示：判定口径与 schema 一起构成完整契约。
pub(super) fn semantic_salience_system_prompt() -> String {
    format!("{SEMANTIC_SALIENCE_SYSTEM_PROMPT}{SEMANTIC_SALIENCE_DECISION_GUIDE}")
}
