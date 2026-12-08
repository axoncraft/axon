//! 语音转写轻量后处理纠错器：复用前台文本模型修正常见同音错别字与中英混说误识。
//!
//! 本模块无工具调用、低思考开销、严格有界超时（2.5 s），任意失败或输出异常均静默回退原文，
//! 绝不阻断或延误语音链路。

use std::time::Duration;

use axon_agent_runtime::{
    AgentModelMessage, AgentRunProviderTransportInput, ProviderStreamProtocol,
    ProviderStreamingTransportRuntime, agent_run_provider_streaming_transport_input,
};
use axon_client_identity::ClientChannel;
use axon_config::AxonConfig;
use axon_daemon::{
    AsrCorrectionRequest, build_asr_correction_system_prompt, should_skip_asr_correction,
};
use axon_provider_transport::{
    AgentRunProviderRequestInput, AgentRunProviderTransportSession, agent_run_send_provider_request,
};

use super::{front_brain_reasoning_effort, resolve_front_model, unix_now_ms};

/// 单次纠错推理超时上限：快答模型通常在 150~400 ms 内返回，超时则直接回退原文。
const ASR_CORRECTION_TIMEOUT: Duration = Duration::from_millis(2_500);
/// 注入纠错提示词的术语上限，控制首轮 token 开销。
const MAX_PROMPT_HOT_WORDS: usize = 60;

pub(super) fn run_asr_correction(
    config: &AxonConfig,
    request: AsrCorrectionRequest,
) -> Option<String> {
    let raw = request.raw_text.trim();
    if should_skip_asr_correction(raw) {
        return None;
    }
    let balanced = resolve_front_model(config, "voice-asr-correction", unix_now_ms()).ok()?;
    let protocol = ProviderStreamProtocol::from_code(&balanced.provider.protocol).ok()?;
    let reasoning_effort = front_brain_reasoning_effort(protocol, balanced.model.thinking_off_wire);

    let system_prompt = build_asr_correction_system_prompt();
    let user_prompt =
        build_correction_user_prompt(raw, &request.hot_words, request.recent_context.as_deref());
    let messages = vec![
        AgentModelMessage::context("system", system_prompt),
        AgentModelMessage::text("user", user_prompt),
    ];

    let mut transport_input =
        agent_run_provider_streaming_transport_input::<()>(AgentRunProviderTransportInput {
            client_channel: ClientChannel::Desktop,
            model: &balanced.model,
            provider: &balanced.provider,
            messages,
            model_tools: Vec::new(),
            context_section_count: 1,
            reasoning_effort,
            structured_output: None,
        })
        .ok()?;
    transport_input.reasoning_summary = None;

    let endpoint = transport_input.base_url.clone();
    let wire_transport = transport_input.wire_transport;
    let websocket_url = transport_input.websocket_url.clone();
    let enable_request_compression = transport_input.enable_request_compression;
    let provider_name = balanced.provider.name.clone();
    let logical_session = "voice-asr-correction".to_owned();
    let transport_session = AgentRunProviderTransportSession::new(
        &provider_name,
        &logical_session,
        &endpoint,
        wire_transport,
    );

    let mut aggregated = String::new();
    let result = ProviderStreamingTransportRuntime
        .run_with_transport(&transport_input, |transport_request| {
            aggregated.clear();
            let mut emitted = false;
            let mut projection = |frame: axon_provider_transport::AgentRunStreamFrame<'_>| {
                for delta in frame.content_deltas {
                    if !delta.content_delta.is_empty() {
                        emitted = true;
                        aggregated.push_str(&delta.content_delta);
                    }
                }
            };
            let outcome = agent_run_send_provider_request(AgentRunProviderRequestInput {
                wire_transport,
                logical_session: &logical_session,
                session: &transport_session,
                websocket_url: websocket_url.as_deref(),
                enable_request_compression,
                transport_request,
                timeout: ASR_CORRECTION_TIMEOUT,
                stream_frame_callback: None,
                stream_progress_callback: None,
                stream_projection_callback: Some(&mut projection),
                cancel_token: None,
            })
            .outcome;
            if emitted {
                outcome.with_visible_output()
            } else {
                outcome
            }
        })
        .ok()?;

    let candidate = if result.report.runner_report.content.trim().is_empty() {
        aggregated
    } else {
        result.report.runner_report.content
    };
    sanitize_correction_output(raw, &candidate)
}

fn build_correction_user_prompt(
    raw: &str,
    hot_words: &[String],
    recent_context: Option<&str>,
) -> String {
    let mut sections = Vec::new();
    let terms: Vec<&str> = hot_words
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|term| !term.is_empty())
        .take(MAX_PROMPT_HOT_WORDS)
        .collect();
    if !terms.is_empty() {
        sections.push(format!("项目术语（优先匹配）：{}", terms.join("、")));
    }
    if let Some(recent) = recent_context.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("近期对话：\n{recent}"));
    }
    sections.push(format!("待纠错的原始语音转写：{raw}"));
    sections.join("\n\n")
}

/// 护栏清洗：剥离意外引号、拦截多行解释或异常长度扩缩写，确保只输出干净单句原文。
pub(super) fn sanitize_correction_output(raw: &str, candidate: &str) -> Option<String> {
    let raw_trimmed = raw.trim();
    if raw_trimmed.is_empty() {
        return None;
    }
    let mut cleaned = candidate.trim();
    if cleaned.is_empty() || cleaned.contains('\n') || cleaned.contains('\r') {
        return None;
    }
    for prefix in ["修正：", "修正:", "纠错后：", "纠错后:", "输出：", "输出:"] {
        if let Some(rest) = cleaned.strip_prefix(prefix) {
            cleaned = rest.trim();
        }
    }
    for (open, close) in [('"', '"'), ('\'', '\''), ('“', '”'), ('`', '`')] {
        if !raw_trimmed.starts_with(open)
            && !raw_trimmed.ends_with(close)
            && cleaned.starts_with(open)
            && cleaned.ends_with(close)
            && cleaned.chars().count() >= 2
        {
            let inner = &cleaned[open.len_utf8()..cleaned.len() - close.len_utf8()];
            cleaned = inner.trim();
        }
    }
    if cleaned.is_empty() || cleaned.contains("```") {
        return None;
    }
    let raw_chars = raw_trimmed.chars().count();
    let out_chars = cleaned.chars().count();
    if out_chars > raw_chars.saturating_mul(2).saturating_add(12) {
        return None;
    }
    if raw_chars >= 4 && out_chars.saturating_mul(3) < raw_chars {
        return None;
    }
    Some(cleaned.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{build_correction_user_prompt, sanitize_correction_output};

    #[test]
    fn sanitize_keeps_clean_correction_and_strips_accidental_quotes() {
        assert_eq!(
            sanitize_correction_output(
                "帮我查一下爱克森的卡狗配置",
                "“帮我查一下 Axon 的 Cargo 配置”"
            )
            .as_deref(),
            Some("帮我查一下 Axon 的 Cargo 配置")
        );
        assert_eq!(
            sanitize_correction_output("打开设置", "修正：打开设置").as_deref(),
            Some("打开设置")
        );
    }

    #[test]
    fn sanitize_rejects_multiline_explanations_or_hallucinated_expansion() {
        assert_eq!(
            sanitize_correction_output("打开设置", "好的，我帮你修正为：\n打开设置"),
            None
        );
        assert_eq!(
            sanitize_correction_output(
                "看下状态",
                "你想查看系统当前运行状态对吗？我建议你检查以下几个模块的配置与日志输出。"
            ),
            None
        );
        assert_eq!(
            sanitize_correction_output("帮我看一下今天的主要改动是什么", "看"),
            None
        );
    }

    #[test]
    fn prompt_includes_hot_words_and_recent_context() {
        let prompt = build_correction_user_prompt(
            "跑一下特瑞单测",
            &["Tauri".to_owned(), "Axon".to_owned()],
            Some("- 用户：之前刚改了桌面端 | 助手：好的"),
        );
        assert!(prompt.contains("Tauri、Axon"));
        assert!(prompt.contains("之前刚改了桌面端"));
        assert!(prompt.contains("跑一下特瑞单测"));
    }

    #[test]
    fn skips_short_and_low_ambiguity_inputs() {
        assert!(super::should_skip_asr_correction("好的。"));
        assert!(super::should_skip_asr_correction("OK!"));
        assert!(super::should_skip_asr_correction("1234"));
        assert!(!super::should_skip_asr_correction("帮我看下卡狗配置"));
    }
}
