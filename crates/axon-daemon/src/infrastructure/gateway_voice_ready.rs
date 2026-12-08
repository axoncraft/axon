//! 语音运行态与连接级 `ready`：提供方可用性与降级字段的唯一事实来源。
//!
//! 识别（ASR）与合成（TTS）两条能力分开判定，不合并成一个布尔。任一缺失都如实报
//! 不可用并给出稳定中文原因，不假装就绪，也不编造模型名。`ready` 帧与
//! `/api/v1/voice/status` 共用同一判据，不允许「建连说可用、status 说不可用」。

use super::gateway_voice_provider::{VoiceAsrConfig, VoiceRuntime, VoiceTtsConfig};

/// 识别能力的模型标识；不可用时为空。
fn asr_model(runtime: &VoiceRuntime) -> Option<&str> {
    runtime.asr().map(VoiceAsrConfig::model)
}

/// 合成渠道的音色标识；不可用时为空。
fn tts_model(runtime: &VoiceRuntime) -> Option<&str> {
    runtime.tts().map(VoiceTtsConfig::speaker)
}

/// 能否建立语音会话（ASR 识别配置与凭据齐全）。
pub(super) fn provider_ready(runtime: &VoiceRuntime) -> bool {
    asr_model(runtime).is_some()
}

/// 能否朗读（TTS 合成配置与凭据齐全）。
pub(super) fn tts_ready(runtime: &VoiceRuntime) -> bool {
    tts_model(runtime).is_some()
}

/// 不可用时的统一原因；可用时为空。
pub(super) fn degraded_detail(ready: bool) -> Option<&'static str> {
    (!ready).then_some("尚未配置可用的云端语音识别（火山引擎或阿里百炼）")
}

/// 朗读不可用时的原因：合成渠道单独缺配置。
pub(super) fn tts_degraded_detail(ready: bool) -> Option<&'static str> {
    (!ready).then_some("尚未配置可用的云端语音合成与凭据（[voice]）")
}

/// 连接级 `ready`：可用性与降级字段来自真实配置，不写占位。
pub(super) fn ready_json(runtime: &VoiceRuntime) -> String {
    let asr = asr_model(runtime);
    let tts = tts_model(runtime);
    let session_ready = asr.is_some();
    let speak_ready = tts.is_some();
    serde_json::json!({
        "type": "ready",
        "asrModel": asr.unwrap_or("unavailable"),
        "ttsModel": tts.unwrap_or("none"),
        "sampleRate": 16_000,
        "workspaceId": "",
        "replyDestination": "",
        "sessionId": "",
        "epoch": 0,
        "phase": "idle",
        "tts": speak_ready,
        "degraded": {
            "asr": serde_json::Value::Null,
            "tts": serde_json::Value::Null,
            "detail": degraded_detail(session_ready),
            "ttsDetail": tts_degraded_detail(speak_ready),
        },
        "cues": speak_ready
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::super::gateway_voice_provider::{
        VoiceAsrConfig, VoiceRuntime, VoiceTtsCatalogEntry, VoiceTtsConfig,
    };
    use super::super::voice_asr_volc::VolcAsrConfig;
    use super::super::voice_tts_volc::VolcTtsConfig;
    use super::{degraded_detail, provider_ready, ready_json, tts_degraded_detail, tts_ready};

    fn tts_only() -> VoiceRuntime {
        VoiceRuntime::new(
            vec![VoiceTtsCatalogEntry {
                id: "doubao-tts".to_owned(),
                name: "doubao-tts".to_owned(),
                speaker: "speaker".to_owned(),
                provider: "volcengine-ark-multimodal".to_owned(),
                tone_tags: Vec::new(),
                config: VoiceTtsConfig::Volc(VolcTtsConfig {
                    endpoint: "wss://example.invalid/tts".to_owned(),
                    api_key: "key".to_owned(),
                    resource_id: "seed-tts-2.0".to_owned(),
                    speaker: "speaker".to_owned(),
                    speech_rate: 0,
                }),
                is_default: true,
            }],
            None,
        )
    }

    #[test]
    fn unavailable_carries_a_chinese_reason() {
        let detail = degraded_detail(false).expect("不可用时必须有原因");
        assert!(!detail.is_ascii(), "原因须为中文：{detail}");
        assert_eq!(degraded_detail(true), None);
        let tts_detail = tts_degraded_detail(false).expect("合成不可用也要有原因");
        assert!(!tts_detail.is_ascii(), "原因须为中文：{tts_detail}");
    }

    #[test]
    fn session_and_speech_readiness_are_independent() {
        let runtime = tts_only();
        assert!(!provider_ready(&runtime), "没有识别渠道就不能建会话");
        assert!(tts_ready(&runtime), "有合成渠道就能朗读");
        let empty = VoiceRuntime::default();
        assert!(!provider_ready(&empty));
        assert!(!tts_ready(&empty));
    }

    #[test]
    fn ready_reports_tts_available_while_session_is_not() {
        let value: serde_json::Value =
            serde_json::from_str(&ready_json(&tts_only())).expect("合法 JSON");
        assert_eq!(value["asrModel"], "unavailable");
        assert_eq!(value["ttsModel"], "speaker");
        assert_eq!(value["tts"], true);
        assert_eq!(value["cues"], true);
        assert!(
            value["degraded"]["detail"].is_string(),
            "会话不可用要说明原因"
        );
        assert!(
            value["degraded"]["ttsDetail"].is_null(),
            "合成可用时不报降级"
        );
    }

    #[test]
    fn degraded_fields_never_carry_a_second_vocabulary() {
        let value: serde_json::Value =
            serde_json::from_str(&ready_json(&tts_only())).expect("合法 JSON");
        assert!(value["degraded"]["asr"].is_null(), "asr 只允许 null");
        assert!(
            value["degraded"]["tts"].is_null(),
            "未接入系统音色时 tts 只能为 null，原因走 detail"
        );
    }

    #[test]
    fn ready_keeps_every_protocol_field() {
        let value: serde_json::Value =
            serde_json::from_str(&ready_json(&VoiceRuntime::default())).expect("合法 JSON");
        assert_eq!(value["type"], "ready");
        assert_eq!(value["asrModel"], "unavailable");
        assert_eq!(value["ttsModel"], "none");
        assert_eq!(value["tts"], false);
        assert_eq!(value["cues"], false);
        for field in [
            "asrModel",
            "ttsModel",
            "sampleRate",
            "workspaceId",
            "replyDestination",
            "sessionId",
            "epoch",
            "phase",
            "tts",
            "degraded",
            "cues",
        ] {
            assert!(value.get(field).is_some(), "ready 缺字段 {field}");
        }
        assert_eq!(value["sampleRate"], 16_000);
    }

    #[test]
    fn asr_provider_reports_its_model() {
        let runtime = VoiceRuntime::new(
            Vec::new(),
            Some(VoiceAsrConfig::Volc(VolcAsrConfig::new(
                "wss://example.invalid/asr",
                "key",
                "volc.seedasr.sauc.duration",
                "",
                "zh",
            ))),
        );
        assert!(provider_ready(&runtime), "识别渠道齐全即可建会话");
        let value: serde_json::Value =
            serde_json::from_str(&ready_json(&runtime)).expect("合法 JSON");
        assert_eq!(value["asrModel"], "doubao-seed-asr-2.0");
        assert!(value["degraded"]["detail"].is_null(), "可用时不报降级");
    }
}
