use super::{VOICE_ROLE_ASR, VOICE_ROLE_TTS, VoiceChannelConfig, VoiceConfig, VoiceModelConfig};

fn sample_config() -> VoiceConfig {
    VoiceConfig {
        channels: vec![VoiceChannelConfig {
            name: "volc-tts".to_owned(),
            ..VoiceChannelConfig::default()
        }],
        models: vec![VoiceModelConfig {
            name: "volc-tts-seed20".to_owned(),
            channel: "volc-tts".to_owned(),
            role: VOICE_ROLE_TTS.to_owned(),
            voice: "zh_female_shuangkuaisisi_uranus_bigtts".to_owned(),
            speech_rate: 20,
            ..VoiceModelConfig::default()
        }],
        ..VoiceConfig::default()
    }
}

#[test]
fn default_voice_config_is_empty_and_valid() {
    let config = VoiceConfig::default();
    assert!(!config.is_available(), "没有模型时不算可用");
    assert!(config.validate().is_ok());
}

#[test]
fn ranked_models_orders_by_channel_then_model_priority() {
    let config = VoiceConfig {
        channels: vec![
            VoiceChannelConfig {
                name: "backup".to_owned(),
                priority: 10,
                ..VoiceChannelConfig::default()
            },
            VoiceChannelConfig {
                name: "primary".to_owned(),
                priority: 100,
                ..VoiceChannelConfig::default()
            },
        ],
        models: vec![
            VoiceModelConfig {
                name: "backup-tts".to_owned(),
                channel: "backup".to_owned(),
                role: VOICE_ROLE_TTS.to_owned(),
                voice: "speaker".to_owned(),
                priority: 100,
                ..VoiceModelConfig::default()
            },
            VoiceModelConfig {
                name: "primary-tts".to_owned(),
                channel: "primary".to_owned(),
                role: VOICE_ROLE_TTS.to_owned(),
                voice: "speaker".to_owned(),
                ..VoiceModelConfig::default()
            },
        ],
        ..VoiceConfig::default()
    };
    let ranked: Vec<&str> = config
        .ranked_models(VOICE_ROLE_TTS)
        .into_iter()
        .map(|(model, _)| model.name.as_str())
        .collect();
    assert_eq!(
        ranked,
        ["primary-tts", "backup-tts"],
        "渠道优先级压过模型优先级"
    );
}

#[test]
fn ranked_models_skips_disabled_channel_and_other_roles() {
    let mut config = sample_config();
    assert_eq!(config.ranked_models(VOICE_ROLE_TTS).len(), 1);
    assert!(
        config.ranked_models(VOICE_ROLE_ASR).is_empty(),
        "角色不同不混用"
    );
    config.channels[0].enabled = false;
    assert!(
        config.ranked_models(VOICE_ROLE_TTS).is_empty(),
        "停用渠道的模型不参与选择"
    );
}

#[test]
fn toml_roundtrip_preserves_all_voice_fields() {
    let config = sample_config();
    let text = toml::to_string(&config).expect("序列化应成功");
    let restored: VoiceConfig = toml::from_str(&text).expect("反序列化应成功");
    assert_eq!(config, restored);
}

#[test]
fn sample_config_validates() {
    assert!(sample_config().validate().is_ok());
}

#[test]
fn tts_model_requires_voice() {
    let mut config = sample_config();
    config.models[0].voice.clear();
    assert!(config.validate().is_err());
}

#[test]
fn model_channel_must_exist() {
    let mut config = sample_config();
    config.models[0].channel = "missing".to_owned();
    assert!(config.validate().is_err());
}

#[test]
fn speech_rate_bounds_are_enforced() {
    let mut config = sample_config();
    config.models[0].speech_rate = 101;
    assert!(config.validate().is_err());
    config.models[0].speech_rate = -51;
    assert!(config.validate().is_err());
}

#[test]
fn duplicate_model_names_and_non_ws_base_url_are_rejected() {
    let mut config = sample_config();
    let duplicate = config.models[0].clone();
    config.models.push(duplicate);
    assert!(config.validate().is_err(), "段内模型重名必须拒绝");

    let mut bad_url = sample_config();
    bad_url.channels[0].base_url = "https://openspeech.bytedance.com/api/v3/plan/tts".to_owned();
    assert!(
        bad_url.validate().is_err(),
        "语音通道仅支持 WebSocket 双向流式，非 ws/wss 地址必须拒绝"
    );
}

#[test]
fn upsert_channel_profile_renames_preserves_key_and_model_order() {
    let mut config = VoiceConfig {
        channels: vec![
            VoiceChannelConfig {
                name: "alpha".to_owned(),
                api_key: Some("secret-alpha".to_owned()),
                ..VoiceChannelConfig::default()
            },
            VoiceChannelConfig {
                name: "beta".to_owned(),
                ..VoiceChannelConfig::default()
            },
        ],
        models: vec![
            VoiceModelConfig {
                name: "alpha-first".to_owned(),
                channel: "alpha".to_owned(),
                role: VOICE_ROLE_TTS.to_owned(),
                voice: "v1".to_owned(),
                ..VoiceModelConfig::default()
            },
            VoiceModelConfig {
                name: "beta-only".to_owned(),
                channel: "beta".to_owned(),
                role: VOICE_ROLE_ASR.to_owned(),
                ..VoiceModelConfig::default()
            },
            VoiceModelConfig {
                name: "alpha-second".to_owned(),
                channel: "alpha".to_owned(),
                role: VOICE_ROLE_TTS.to_owned(),
                voice: "v2".to_owned(),
                ..VoiceModelConfig::default()
            },
        ],
        ..VoiceConfig::default()
    };

    let renamed = VoiceChannelConfig {
        name: "alpha-v2".to_owned(),
        api_key: None,
        ..VoiceChannelConfig::default()
    };
    let models = vec![
        VoiceModelConfig {
            name: "alpha-second".to_owned(),
            id: "id-2".to_owned(),
            role: VOICE_ROLE_TTS.to_owned(),
            voice: "v2-updated".to_owned(),
            ..VoiceModelConfig::default()
        },
        VoiceModelConfig {
            name: "alpha-first".to_owned(),
            id: "id-1".to_owned(),
            role: VOICE_ROLE_TTS.to_owned(),
            voice: "v1-updated".to_owned(),
            ..VoiceModelConfig::default()
        },
    ];

    config
        .upsert_channel_profile(renamed, models, Some("alpha"))
        .expect("改名与更新必须成功");

    assert_eq!(config.channels[0].name, "alpha-v2");
    assert_eq!(
        config.channels[0].api_key.as_deref(),
        Some("secret-alpha"),
        "渠道改名必须继承原明文 api_key"
    );
    let names: Vec<&str> = config.models.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(
        names,
        ["alpha-first", "beta-only", "alpha-second"],
        "既有模型的声明顺序必须保持不变"
    );
    assert_eq!(config.models[0].channel, "alpha-v2");
    assert_eq!(config.models[2].voice, "v2-updated");
    assert_eq!(config.models[1].channel, "beta");

    let removed = config
        .remove_channel_profile("alpha-v2")
        .expect("移除渠道必须成功");
    assert_eq!(removed, 2, "移除渠道必须连带移除其名下 2 条模型");
    assert_eq!(config.channels.len(), 1);
    assert_eq!(config.models.len(), 1);
    assert_eq!(config.models[0].name, "beta-only");
}

#[test]
fn voice_endpoint_and_resource_id_resolution_and_strict_roles() {
    use super::{
        VOICE_ROLE_ASR, VOICE_ROLE_TTS, default_voice_base_url, resolve_voice_endpoint,
        resolve_voice_resource_id,
    };

    let volc = crate::PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL;
    let dashscope = crate::PROVIDER_PROTOCOL_DASHSCOPE;

    assert_eq!(
        default_voice_base_url(volc),
        Some("wss://openspeech.bytedance.com")
    );
    assert_eq!(
        resolve_voice_endpoint(volc, "wss://openspeech.bytedance.com", VOICE_ROLE_TTS),
        "wss://openspeech.bytedance.com/api/v3/plan/tts/bidirection"
    );
    assert_eq!(
        resolve_voice_endpoint(volc, "wss://openspeech.bytedance.com/", VOICE_ROLE_ASR),
        "wss://openspeech.bytedance.com/api/v3/plan/sauc/bigmodel_async"
    );
    assert_eq!(
        resolve_voice_endpoint(
            volc,
            "wss://openspeech.bytedance.com/api/v3/tts/bidirection",
            VOICE_ROLE_TTS
        ),
        "wss://openspeech.bytedance.com/api/v3/tts/bidirection",
        "用户显式指定完整流式端点时必须原样保留"
    );

    assert_eq!(
        resolve_voice_resource_id(volc, "doubao-seed-tts-2.0"),
        "seed-tts-2.0"
    );
    assert_eq!(
        resolve_voice_resource_id(volc, "seed-tts-2.0"),
        "seed-tts-2.0"
    );
    assert_eq!(
        resolve_voice_resource_id(volc, "doubao-seed-asr-2.0"),
        "volc.seedasr.sauc.duration"
    );
    assert_eq!(
        resolve_voice_resource_id(dashscope, "qwen-audio-3.1-tts-plus"),
        "qwen-audio-3.1-tts-plus"
    );

    let mut invalid_role = sample_config();
    invalid_role.models[0].role = "realtime".to_owned();
    assert!(
        invalid_role.validate().is_err(),
        "仅支持 asr / tts 角色，realtime 应被拒绝"
    );

    let mut invalid_protocol = sample_config();
    invalid_protocol.channels[0].protocol = "openai".to_owned();
    assert!(
        invalid_protocol.validate().is_err(),
        "一期仅支持火山引擎与阿里百炼，其余协议应被拒绝"
    );
}

#[test]
fn front_model_validates_against_non_embedding_models_and_roundtrips() {
    use crate::{AxonConfig, ModelConfig, ProviderConfig};

    let mut config = AxonConfig {
        providers: vec![ProviderConfig::new(
            "openai",
            crate::PROVIDER_PROTOCOL_OPENAI,
            "https://api.example.invalid/v1",
        )],
        models: vec![
            ModelConfig {
                name: "fast-chat".to_owned(),
                id: "gpt-5.4-mini".to_owned(),
                provider: "openai".to_owned(),
                ..ModelConfig::default()
            },
            ModelConfig {
                name: "embed-only".to_owned(),
                id: "text-embedding-3-small".to_owned(),
                provider: "openai".to_owned(),
                supports_embedding: true,
                embedding_dimension: 1536,
                ..ModelConfig::default()
            },
        ],
        ..AxonConfig::default()
    };
    config.agent.default_model = "fast-chat".to_owned();
    config.agent.fast_model = "fast-chat".to_owned();
    config.voice.front_model = Some("  fast-chat  ".to_owned());
    assert_eq!(config.voice.normalized_front_model(), Some("fast-chat"));
    assert!(config.validate().is_ok());

    let toml_text = crate::to_toml_string(&config).expect("带 front_model 的配置必须可序列化");
    let restored: AxonConfig = toml::from_str(&toml_text).expect("反序列化必须成功");
    assert_eq!(restored.voice.normalized_front_model(), Some("fast-chat"));

    config.voice.front_model = Some("embed-only".to_owned());
    assert!(
        config.validate().is_err(),
        "向量模型不得被选为语音前脑快模型"
    );

    config.voice.front_model = Some("nonexistent".to_owned());
    assert!(
        config.validate().is_err(),
        "不存在的前脑模型必须在配置校验期被拒绝"
    );

    config.voice.front_model = Some("   ".to_owned());
    assert_eq!(config.voice.normalized_front_model(), None);
    assert!(
        config.validate().is_ok(),
        "空白 front_model 视为留空自动回退"
    );
}

#[test]
fn disabled_channels_disable_availability_and_zero_weights_fail_validation() {
    let mut disabled = sample_config();
    assert!(disabled.is_available());
    disabled.channels[0].enabled = false;
    assert!(
        !disabled.is_available(),
        "全部渠道停用时语音功能不得报告可用"
    );

    let mut zero_channel_weight = sample_config();
    zero_channel_weight.channels[0].weight = 0;
    assert!(
        zero_channel_weight.validate().is_err(),
        "渠道权重为 0 必须拒绝"
    );

    let mut zero_model_weight = sample_config();
    zero_model_weight.models[0].weight = 0;
    assert!(
        zero_model_weight.validate().is_err(),
        "模型权重为 0 必须拒绝"
    );
}

#[test]
fn recognition_options_defaults_backward_compat_and_validation() {
    let legacy: VoiceConfig = toml::from_str("").expect("空 voice 段应使用默认识别参数");
    assert!(!legacy.uplink_denoise, "默认关闭本地二次降噪");
    assert!(legacy.asr_correction, "默认开启轻量纠错");
    assert_eq!(legacy.end_silence_ms, 1_100);
    assert!(legacy.hot_words.is_empty());

    let mut cfg = sample_config();
    cfg.hot_words = vec![
        "  Axon ".to_owned(),
        "axon".to_owned(),
        "Tauri".to_owned(),
        "   ".to_owned(),
    ];
    assert_eq!(cfg.normalized_hot_words(), vec!["Axon", "Tauri"]);
    assert!(cfg.validate().is_err(), "空热词条目必须校验失败");

    cfg.hot_words = vec!["Axon".to_owned(), "x".repeat(65)];
    assert!(cfg.validate().is_err(), "超长热词必须校验失败");

    cfg.hot_words = vec!["Axon".to_owned(), "Tauri".to_owned()];
    cfg.end_silence_ms = 399;
    assert!(cfg.validate().is_err(), "判停窗口下限 400ms");
    cfg.end_silence_ms = 3_001;
    assert!(cfg.validate().is_err(), "判停窗口上限 3000ms");
    cfg.end_silence_ms = 1_200;
    assert!(cfg.validate().is_ok());
}

#[test]
fn upsert_channel_profile_normalizes_asr_table_ids_by_protocol_and_strips_tts_tables() {
    let mut config = VoiceConfig::default();
    let channel = VoiceChannelConfig {
        name: "volc".to_owned(),
        ..VoiceChannelConfig::default()
    };
    let models = vec![
        VoiceModelConfig {
            name: "asr-1".to_owned(),
            id: "doubao-seed-asr-2.0".to_owned(),
            role: VOICE_ROLE_ASR.to_owned(),
            boosting_table_id: Some("  boost-123  ".to_owned()),
            correct_table_id: Some("   ".to_owned()),
            vocabulary_id: Some(" vocab-x ".to_owned()),
            ..VoiceModelConfig::default()
        },
        VoiceModelConfig {
            name: "tts-1".to_owned(),
            id: "seed-tts-2.0".to_owned(),
            role: VOICE_ROLE_TTS.to_owned(),
            voice: "speaker-1".to_owned(),
            boosting_table_id: Some("stale".to_owned()),
            correct_table_id: Some("stale".to_owned()),
            vocabulary_id: Some("stale".to_owned()),
            ..VoiceModelConfig::default()
        },
    ];
    config
        .upsert_channel_profile(channel, models, None)
        .expect("保存应成功");
    assert_eq!(
        config.models[0].boosting_table_id.as_deref(),
        Some("boost-123")
    );
    assert_eq!(config.models[0].correct_table_id, None);
    assert_eq!(
        config.models[0].vocabulary_id, None,
        "火山协议应清理百炼专用 vocabulary_id"
    );
    assert_eq!(config.models[1].boosting_table_id, None);
    assert_eq!(config.models[1].correct_table_id, None);
    assert_eq!(config.models[1].vocabulary_id, None);

    // 切换协议到百炼：自动清理火山专用的 boosting/correct 表 ID，仅保留百炼 vocabulary_id。
    let dashscope = VoiceChannelConfig {
        name: "volc".to_owned(),
        protocol: crate::PROVIDER_PROTOCOL_DASHSCOPE.to_owned(),
        ..VoiceChannelConfig::default()
    };
    let switched_models = vec![VoiceModelConfig {
        name: "asr-1".to_owned(),
        id: "qwen-audio-3.1-asr-flash-streaming".to_owned(),
        role: VOICE_ROLE_ASR.to_owned(),
        boosting_table_id: Some("boost-123".to_owned()),
        correct_table_id: Some("corr-456".to_owned()),
        vocabulary_id: Some("  vocab-dash ".to_owned()),
        ..VoiceModelConfig::default()
    }];
    config
        .upsert_channel_profile(dashscope, switched_models, Some("volc"))
        .expect("切换为百炼协议应成功");
    assert_eq!(config.models[0].boosting_table_id, None);
    assert_eq!(config.models[0].correct_table_id, None);
    assert_eq!(
        config.models[0].vocabulary_id.as_deref(),
        Some("vocab-dash")
    );
}

#[test]
fn tone_tags_normalize_validate_and_strip_on_asr_models() {
    let mut config = sample_config();
    config.models[0].tone_tags = vec![
        " [sad] : 悲伤 ".to_owned(),
        "[amazed]：惊叹".to_owned(),
        "sad：重复键".to_owned(),
        "Happy".to_owned(),
        "happy".to_owned(),
        "   ".to_owned(),
    ];
    assert_eq!(
        super::normalize_tone_tags(&config.models[0].tone_tags),
        vec!["[sad]：悲伤", "[amazed]：惊叹", "Happy"]
    );
    assert_eq!(
        super::split_tone_tags_input("[sad]：悲伤 [amazed]：惊叹, warm：温和亲切\n开心"),
        vec!["[sad]：悲伤", "[amazed]：惊叹", "warm：温和亲切", "开心"]
    );
    assert_eq!(
        super::split_tone_tags_input("happy: very happy, sad: very sad"),
        vec!["happy: very happy", "sad: very sad"]
    );
    assert!(config.validate().is_err(), "空字符串 tone_tag 应校验失败");

    config.models[0].tone_tags = vec!["[sad]：悲伤".to_owned(), "[amazed]：惊叹".to_owned()];
    assert!(config.validate().is_ok(), "「[标签]：含义」格式应校验通过");

    config.models[0].tone_tags = vec!["开心|语气".to_owned()];
    assert!(config.validate().is_err(), "含分隔符 | 的标签应校验失败");

    config.models[0].tone_tags = vec!["[tone:warm]".to_owned()];
    assert!(
        config.validate().is_err(),
        "伪装 [tone:...] 的标签应校验失败"
    );

    config.models[0].tone_tags = vec!["[sad：悲伤".to_owned()];
    assert!(config.validate().is_err(), "未闭合方括号的标签应校验失败");

    config.models[0].tone_tags = vec!["[]：悲伤".to_owned()];
    assert!(config.validate().is_err(), "空方括号标签应校验失败");

    config.models[0].tone_tags = vec!["：无标签".to_owned()];
    assert!(config.validate().is_err(), "冒号前为空的条目应校验失败");

    config.models[0].tone_tags = vec!["[sad]：不能含[方括号]".to_owned()];
    assert!(config.validate().is_err(), "含义中含方括号应校验失败");

    config.models[0].tone_tags = vec!["x".repeat(super::VOICE_TONE_TAG_MAX_CHARS + 1)];
    assert!(config.validate().is_err(), "超长标签应校验失败");

    config.models[0].tone_tags = (0..=super::VOICE_TONE_TAGS_MAX)
        .map(|idx| format!("tag-{idx}"))
        .collect();
    assert!(config.validate().is_err(), "超过条数上限应校验失败");

    let mut clean = VoiceConfig::default();
    clean
        .upsert_channel_profile(
            VoiceChannelConfig {
                name: "volc".to_owned(),
                ..VoiceChannelConfig::default()
            },
            vec![
                VoiceModelConfig {
                    name: "tts-1".to_owned(),
                    id: "seed-tts-2.0".to_owned(),
                    role: VOICE_ROLE_TTS.to_owned(),
                    voice: "speaker-1".to_owned(),
                    tone_tags: vec![
                        " [sad]: 悲伤 ".to_owned(),
                        "[amazed]：惊叹".to_owned(),
                        "[SAD]：重复".to_owned(),
                        "".to_owned(),
                    ],
                    ..VoiceModelConfig::default()
                },
                VoiceModelConfig {
                    name: "asr-1".to_owned(),
                    id: "doubao-seed-asr-2.0".to_owned(),
                    role: VOICE_ROLE_ASR.to_owned(),
                    tone_tags: vec!["[sad]：悲伤".to_owned()],
                    ..VoiceModelConfig::default()
                },
            ],
            None,
        )
        .expect("upsert 应成功");
    assert_eq!(
        clean.models[0].tone_tags,
        vec!["[sad]：悲伤", "[amazed]：惊叹"]
    );
    assert!(
        clean.models[1].tone_tags.is_empty(),
        "ASR 模型不得保留 tone_tags"
    );

    let toml_text = toml::to_string(&clean).expect("序列化成功");
    let restored: VoiceConfig = toml::from_str(&toml_text).expect("反序列化成功");
    assert_eq!(restored, clean);
}
