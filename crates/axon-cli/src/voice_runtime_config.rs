//! 用户层 `[voice]` 段 → daemon 语音运行参数的映射。
//!
//! 统一按供应商协议（火山引擎 `volcengine-ark-multimodal` / 阿里百炼 `dashscope`）
//! 分派双向流式 WebSocket ASR 与 TTS 适配器，并按渠道/模型优先级与权重构造完整可用
//! 合成清单；缺凭据的能力一律留空，由 daemon 如实报 `provider_unavailable`。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axon_config::voice::{
    VOICE_ROLE_ASR, VOICE_ROLE_TTS, VoiceChannelConfig, VoiceConfig, default_voice_base_url,
    resolve_voice_endpoint, resolve_voice_resource_id,
};
use axon_config::{
    ConfigLoader, PROVIDER_PROTOCOL_DASHSCOPE, PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL,
};
use axon_daemon::{
    DashscopeAsrConfig, DashscopeTtsConfig, VoiceAsrConfig, VoiceRuntime, VoiceRuntimeHandle,
    VoiceTtsCatalogEntry, VoiceTtsConfig, VolcAsrConfig, VolcTtsConfig,
};

/// 默认转写语言：与协议缺省一致。
const DEFAULT_LANGUAGE: &str = "zh";

/// 把 `[voice]` 段映射成运行参数。
///
/// `axon_root` 只用于定位 `SOUL.md`：语音人格从那份文件抽茧，`[voice]` 段
/// 不承载人格文本，避免出现第二份可漂移的真源。
#[must_use]
pub fn voice_runtime_from_config(voice: &VoiceConfig, axon_root: &Path) -> VoiceRuntime {
    VoiceRuntime::new(tts_catalog(voice), asr_config(voice))
        .with_soul(axon_root.join("SOUL.md"))
        .with_recognition_options(
            voice.uplink_denoise,
            voice.asr_correction,
            voice.normalized_hot_words(),
        )
}

/// 构造语音运行态句柄与热刷新回调：配置或 `.env` 密钥写入后立刻重新解析 `[voice]`。
#[must_use]
pub fn build_voice_runtime_handle_with_reload(
    initial: &VoiceConfig,
    config_path: PathBuf,
    axon_root: PathBuf,
) -> (VoiceRuntimeHandle, Arc<dyn Fn() + Send + Sync>) {
    let handle = VoiceRuntimeHandle::new(voice_runtime_from_config(initial, &axon_root));
    let env_path = crate::setup_commands::env_path_for_config(&config_path);
    let reload_handle = handle.clone();
    let on_changed: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = axon_config::load_provider_credentials_from_env_file(&env_path);
        if let Ok(reloaded) = ConfigLoader::load_from_path(&config_path) {
            reload_handle.replace(voice_runtime_from_config(
                &reloaded.config.voice,
                &axon_root,
            ));
        }
    });
    (handle, on_changed)
}

/// 解析渠道凭据：直填非空优先，否则按显式环境变量名从凭据库读取（不做隐式环境变量兜底）。
fn credential(channel: &VoiceChannelConfig) -> Option<String> {
    if let Some(inline) = channel
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(inline.to_owned());
    }
    let env_name = channel
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    axon_config::provider_credential(env_name).filter(|value| !value.trim().is_empty())
}

/// 渠道的完整双向流式 WS 地址：空地址按协议回退默认端点；火山引擎填根域名时按角色自动补齐，
/// 填完整路径时原样保留。
fn endpoint_of(channel: &VoiceChannelConfig, role: &str) -> Option<String> {
    let base = channel.base_url.trim();
    let effective = if base.is_empty() {
        default_voice_base_url(&channel.protocol)?
    } else {
        base
    };
    Some(resolve_voice_endpoint(&channel.protocol, effective, role))
}

/// 合成目录：`tts` 角色下全部凭据齐全的候选，按优先级与权重排序，首位为默认条目。
fn tts_catalog(voice: &VoiceConfig) -> Vec<VoiceTtsCatalogEntry> {
    let mut entries = Vec::new();
    for (model, channel) in voice.ranked_models(VOICE_ROLE_TTS) {
        let Some(api_key) = credential(channel) else {
            continue;
        };
        let Some(endpoint) = endpoint_of(channel, VOICE_ROLE_TTS) else {
            continue;
        };
        let config = match channel.protocol.as_str() {
            PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL => {
                let resource_id = resolve_voice_resource_id(&channel.protocol, &model.id);
                VoiceTtsConfig::Volc(VolcTtsConfig {
                    endpoint,
                    api_key,
                    resource_id,
                    speaker: model.voice.clone(),
                    speech_rate: model.speech_rate,
                })
            }
            PROVIDER_PROTOCOL_DASHSCOPE => VoiceTtsConfig::Dashscope(DashscopeTtsConfig::new(
                endpoint,
                api_key,
                &model.id,
                &model.voice,
                model.speech_rate,
            )),
            _ => continue,
        };
        let is_default = entries.is_empty();
        entries.push(VoiceTtsCatalogEntry {
            id: model.name.clone(),
            name: model.name.clone(),
            speaker: model.voice.clone(),
            provider: channel.protocol.clone(),
            tone_tags: axon_config::voice::normalize_tone_tags(&model.tone_tags),
            config,
            is_default,
        });
    }
    entries
}

/// 识别渠道：`asr` 角色，按渠道/模型的优先级与权重取第一个凭据齐全的候选。
fn asr_config(voice: &VoiceConfig) -> Option<VoiceAsrConfig> {
    voice
        .ranked_models(VOICE_ROLE_ASR)
        .into_iter()
        .find_map(|(model, channel)| {
            let api_key = credential(channel)?;
            let endpoint = endpoint_of(channel, VOICE_ROLE_ASR)?;
            match channel.protocol.as_str() {
                PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL => {
                    let resource_id = resolve_voice_resource_id(&channel.protocol, &model.id);
                    let display_model = if resource_id != model.id.trim() {
                        model.id.trim()
                    } else {
                        ""
                    };
                    Some(VoiceAsrConfig::Volc(
                        VolcAsrConfig::new(
                            endpoint,
                            api_key,
                            resource_id,
                            display_model,
                            DEFAULT_LANGUAGE,
                        )
                        .with_end_window_ms(voice.end_silence_ms)
                        .with_tables(
                            model.boosting_table_id.clone(),
                            model.correct_table_id.clone(),
                        ),
                    ))
                }
                PROVIDER_PROTOCOL_DASHSCOPE => Some(VoiceAsrConfig::Dashscope(
                    DashscopeAsrConfig::new(endpoint, api_key, &model.id, DEFAULT_LANGUAGE)
                        .with_max_sentence_silence_ms(voice.end_silence_ms)
                        .with_vocabulary_id(model.vocabulary_id.clone()),
                )),
                _ => None,
            }
        })
}

#[cfg(test)]
mod tests {
    use axon_config::voice::{
        VOICE_ROLE_ASR, VOICE_ROLE_TTS, VoiceChannelConfig, VoiceConfig, VoiceModelConfig,
    };
    use axon_config::{PROVIDER_PROTOCOL_DASHSCOPE, PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL};
    use axon_daemon::{VoiceAsrConfig, VoiceRuntime, VoiceTtsConfig};

    fn voice_runtime_from_config(voice: &VoiceConfig) -> VoiceRuntime {
        super::voice_runtime_from_config(voice, std::path::Path::new("."))
    }

    fn channel(name: &str) -> VoiceChannelConfig {
        VoiceChannelConfig {
            name: name.to_owned(),
            api_key: Some("key".to_owned()),
            base_url: "wss://example.invalid/voice".to_owned(),
            ..VoiceChannelConfig::default()
        }
    }

    #[test]
    fn empty_config_yields_no_capability() {
        let runtime = voice_runtime_from_config(&VoiceConfig::default());
        assert!(runtime.tts().is_none());
        assert!(runtime.tts_catalog().is_empty());
        assert!(runtime.asr().is_none());
    }

    #[test]
    fn missing_credential_leaves_the_capability_empty() {
        let mut plain = channel("no-key");
        plain.api_key = None;
        let voice = VoiceConfig {
            front_model: None,
            channels: vec![plain],
            models: vec![VoiceModelConfig {
                name: "volc-tts".to_owned(),
                channel: "no-key".to_owned(),
                id: "seed-tts-2.0".to_owned(),
                role: VOICE_ROLE_TTS.to_owned(),
                voice: "speaker".to_owned(),
                ..VoiceModelConfig::default()
            }],
            ..VoiceConfig::default()
        };
        assert!(
            voice_runtime_from_config(&voice).tts().is_none(),
            "没有凭据就不能装配，交给 daemon 报不可用"
        );
    }

    #[test]
    fn single_volc_channel_with_origin_url_resolves_duplex_endpoints() {
        let voice = VoiceConfig {
            front_model: None,
            channels: vec![VoiceChannelConfig {
                name: "volcengine".to_owned(),
                protocol: PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL.to_owned(),
                base_url: "wss://openspeech.bytedance.com".to_owned(),
                api_key: Some("ark-secret".to_owned()),
                ..VoiceChannelConfig::default()
            }],
            models: vec![
                VoiceModelConfig {
                    name: "doubao-seed-tts-2.0".to_owned(),
                    channel: "volcengine".to_owned(),
                    id: "doubao-seed-tts-2.0".to_owned(),
                    role: VOICE_ROLE_TTS.to_owned(),
                    voice: "zh_female_shuangkuaisisi_uranus_bigtts".to_owned(),
                    speech_rate: 10,
                    ..VoiceModelConfig::default()
                },
                VoiceModelConfig {
                    name: "doubao-seed-asr-2.0".to_owned(),
                    channel: "volcengine".to_owned(),
                    id: "doubao-seed-asr-2.0".to_owned(),
                    role: VOICE_ROLE_ASR.to_owned(),
                    ..VoiceModelConfig::default()
                },
            ],
            ..VoiceConfig::default()
        };
        let runtime = voice_runtime_from_config(&voice);
        let Some(VoiceTtsConfig::Volc(tts)) = runtime.tts() else {
            panic!("必须装配出火山双向流式 TTS");
        };
        assert_eq!(
            tts.endpoint,
            "wss://openspeech.bytedance.com/api/v3/plan/tts/bidirection"
        );
        assert_eq!(tts.resource_id, "seed-tts-2.0");
        assert_eq!(tts.speaker, "zh_female_shuangkuaisisi_uranus_bigtts");
        assert_eq!(tts.speech_rate, 10);

        let Some(VoiceAsrConfig::Volc(asr)) = runtime.asr() else {
            panic!("必须装配出火山双向流式 ASR");
        };
        assert_eq!(
            asr.endpoint,
            "wss://openspeech.bytedance.com/api/v3/plan/sauc/bigmodel_async"
        );
        assert_eq!(asr.resource_id, "volc.seedasr.sauc.duration");
        assert_eq!(asr.model, "doubao-seed-asr-2.0");
    }

    #[test]
    fn dashscope_channel_dispatches_to_dashscope_asr_and_tts_and_builds_catalog() {
        let voice = VoiceConfig {
            front_model: None,
            channels: vec![
                VoiceChannelConfig {
                    name: "bailian".to_owned(),
                    protocol: PROVIDER_PROTOCOL_DASHSCOPE.to_owned(),
                    base_url: "wss://dashscope.aliyuncs.com/api-ws/v1/inference".to_owned(),
                    api_key: Some("sk-bailian".to_owned()),
                    priority: 100,
                    ..VoiceChannelConfig::default()
                },
                VoiceChannelConfig {
                    name: "volc".to_owned(),
                    protocol: PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL.to_owned(),
                    base_url: "wss://openspeech.bytedance.com".to_owned(),
                    api_key: Some("ark-key".to_owned()),
                    priority: 10,
                    ..VoiceChannelConfig::default()
                },
            ],
            models: vec![
                VoiceModelConfig {
                    name: "qwen-tts".to_owned(),
                    channel: "bailian".to_owned(),
                    id: "qwen-audio-3.1-tts-plus".to_owned(),
                    role: VOICE_ROLE_TTS.to_owned(),
                    voice: "Cherry".to_owned(),
                    speech_rate: 15,
                    ..VoiceModelConfig::default()
                },
                VoiceModelConfig {
                    name: "qwen-asr".to_owned(),
                    channel: "bailian".to_owned(),
                    id: "paraformer-realtime-v2".to_owned(),
                    role: VOICE_ROLE_ASR.to_owned(),
                    ..VoiceModelConfig::default()
                },
                VoiceModelConfig {
                    name: "doubao-tts".to_owned(),
                    channel: "volc".to_owned(),
                    id: "seed-tts-2.0".to_owned(),
                    role: VOICE_ROLE_TTS.to_owned(),
                    voice: "speaker-v".to_owned(),
                    ..VoiceModelConfig::default()
                },
            ],
            ..VoiceConfig::default()
        };
        let runtime = voice_runtime_from_config(&voice);
        assert_eq!(runtime.tts_catalog().len(), 2);
        assert_eq!(runtime.tts_catalog()[0].id, "qwen-tts");
        assert!(runtime.tts_catalog()[0].is_default);
        assert_eq!(runtime.tts_catalog()[1].id, "doubao-tts");
        assert!(!runtime.tts_catalog()[1].is_default);

        let Some(VoiceTtsConfig::Dashscope(tts)) = runtime.tts() else {
            panic!("优先级更高的百炼 TTS 必须是默认条目");
        };
        assert_eq!(tts.model, "qwen-audio-3.1-tts-plus");
        assert_eq!(tts.speaker, "Cherry");
        assert_eq!(tts.speech_rate, 15);

        let Some(VoiceAsrConfig::Dashscope(asr)) = runtime.asr() else {
            panic!("百炼 ASR 必须分派到 Dashscope 适配器");
        };
        assert_eq!(asr.model, "paraformer-realtime-v2");
        assert_eq!(
            asr.endpoint,
            "wss://dashscope.aliyuncs.com/api-ws/v1/inference"
        );
    }

    #[test]
    fn empty_inline_key_does_not_mask_api_key_env_and_empty_base_url_uses_default() {
        let env_name = "AXON_VOICE_TEST_RUNTIME_CFG_KEY";
        axon_config::set_provider_credential(env_name, "ark-from-env-store");
        let voice = VoiceConfig {
            front_model: None,
            channels: vec![VoiceChannelConfig {
                name: "volc".to_owned(),
                protocol: PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL.to_owned(),
                base_url: "   ".to_owned(),
                api_key: Some("   ".to_owned()),
                api_key_env: Some(env_name.to_owned()),
                ..VoiceChannelConfig::default()
            }],
            models: vec![VoiceModelConfig {
                name: "asr-default".to_owned(),
                channel: "volc".to_owned(),
                id: "doubao-seed-asr-2.0".to_owned(),
                role: VOICE_ROLE_ASR.to_owned(),
                ..VoiceModelConfig::default()
            }],
            ..VoiceConfig::default()
        };
        let runtime = voice_runtime_from_config(&voice);
        let Some(VoiceAsrConfig::Volc(asr)) = runtime.asr() else {
            panic!("空直填 api_key 不得遮蔽 api_key_env，空 base_url 应回退默认端点");
        };
        assert_eq!(
            asr.endpoint,
            "wss://openspeech.bytedance.com/api/v3/plan/sauc/bigmodel_async"
        );
        assert_eq!(asr.api_key, "ark-from-env-store");
    }

    #[test]
    fn runtime_maps_recognition_tuning_and_provider_table_ids() {
        let voice = VoiceConfig {
            hot_words: vec!["Axon".to_owned(), "Tauri".to_owned()],
            uplink_denoise: true,
            asr_correction: false,
            end_silence_ms: 1_350,
            channels: vec![VoiceChannelConfig {
                name: "volc".to_owned(),
                protocol: PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL.to_owned(),
                api_key: Some("ark-key".to_owned()),
                ..VoiceChannelConfig::default()
            }],
            models: vec![VoiceModelConfig {
                name: "volc-asr".to_owned(),
                channel: "volc".to_owned(),
                id: "doubao-seed-asr-2.0".to_owned(),
                role: VOICE_ROLE_ASR.to_owned(),
                boosting_table_id: Some("boost-99".to_owned()),
                correct_table_id: Some("correct-77".to_owned()),
                ..VoiceModelConfig::default()
            }],
            ..VoiceConfig::default()
        };
        let runtime = voice_runtime_from_config(&voice);
        assert!(runtime.uplink_denoise());
        assert!(!runtime.asr_correction());
        assert_eq!(runtime.hot_words(), &["Axon", "Tauri"]);
        let Some(VoiceAsrConfig::Volc(asr)) = runtime.asr() else {
            panic!("必须映射火山 ASR");
        };
        assert_eq!(asr.end_window_ms, 1_350);
        assert_eq!(asr.boosting_table_id.as_deref(), Some("boost-99"));
        assert_eq!(asr.correct_table_id.as_deref(), Some("correct-77"));
    }

    #[test]
    fn default_tone_tags_follow_highest_priority_tts_model() {
        let mut voice = VoiceConfig {
            channels: vec![
                VoiceChannelConfig {
                    name: "volc".to_owned(),
                    protocol: PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL.to_owned(),
                    api_key: Some("ark-key".to_owned()),
                    priority: 100,
                    ..VoiceChannelConfig::default()
                },
                VoiceChannelConfig {
                    name: "bailian".to_owned(),
                    protocol: PROVIDER_PROTOCOL_DASHSCOPE.to_owned(),
                    api_key: Some("sk-bailian".to_owned()),
                    priority: 50,
                    ..VoiceChannelConfig::default()
                },
            ],
            models: vec![
                VoiceModelConfig {
                    name: "volc-tts".to_owned(),
                    channel: "volc".to_owned(),
                    id: "seed-tts-2.0".to_owned(),
                    role: VOICE_ROLE_TTS.to_owned(),
                    voice: "speaker-v".to_owned(),
                    tone_tags: vec!["开心".to_owned(), "温柔".to_owned()],
                    ..VoiceModelConfig::default()
                },
                VoiceModelConfig {
                    name: "qwen-tts".to_owned(),
                    channel: "bailian".to_owned(),
                    id: "qwen-audio-3.1-tts-plus".to_owned(),
                    role: VOICE_ROLE_TTS.to_owned(),
                    voice: "longanlingxin_v3.1".to_owned(),
                    tone_tags: vec!["happy".to_owned(), "calm".to_owned()],
                    ..VoiceModelConfig::default()
                },
            ],
            ..VoiceConfig::default()
        };
        assert_eq!(
            voice_runtime_from_config(&voice).default_tone_tags(),
            &["开心", "温柔"]
        );

        voice.channels[1].priority = 200;
        assert_eq!(
            voice_runtime_from_config(&voice).default_tone_tags(),
            &["happy", "calm"]
        );
    }
}
