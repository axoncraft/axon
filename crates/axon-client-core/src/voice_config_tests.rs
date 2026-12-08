use super::*;

fn temp_config() -> (std::path::PathBuf, std::path::PathBuf) {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("axon-voice-config-{nonce}"));
    std::fs::create_dir_all(&dir).unwrap();
    (dir.clone(), dir.join("config.toml"))
}

#[test]
fn dto_roundtrip_never_carries_api_key_plaintext_and_probes_real_secret() {
    let mut config = VoiceConfig::default();
    config.channels.push(VoiceChannelConfig {
        name: "volcengine".to_owned(),
        api_key: Some("secret-value".to_owned()),
        api_key_env: Some("ARK_KEY".to_owned()),
        ..VoiceChannelConfig::default()
    });
    config.channels.push(VoiceChannelConfig {
        name: "unconfigured".to_owned(),
        api_key: None,
        api_key_env: Some("MISSING_VOICE_KEY".to_owned()),
        ..VoiceChannelConfig::default()
    });

    let dto = to_dto_with_probe(&config, |name| name == "ARK_KEY");
    let json = serde_json::to_string(&dto).expect("DTO 应可序列化");
    assert!(!json.contains("secret-value"), "密钥明文不得穿越 IPC");
    assert!(dto.channels[0].api_key_configured);
    assert!(
        !dto.channels[1].api_key_configured,
        "仅填写变量名但未配置真实密钥时必须如实报告 false"
    );
    assert_eq!(
        dto.protocols,
        vec![
            "volcengine-ark-multimodal".to_owned(),
            "dashscope".to_owned()
        ]
    );
    assert_eq!(dto.roles, vec!["asr".to_owned(), "tts".to_owned()]);

    let mut keys = BTreeMap::new();
    keys.insert("volcengine".to_owned(), Some("secret-value".to_owned()));
    let restored = from_dto(dto, &keys);
    assert_eq!(
        restored.channels[0].api_key.as_deref(),
        Some("secret-value")
    );
    assert_eq!(restored, config);
}

#[test]
fn voice_channel_profile_lifecycle_add_edit_rename_and_remove() {
    let (dir, config_path) = temp_config();

    let volc = VoiceChannelInput {
        name: "volcengine".to_owned(),
        enabled: true,
        protocol: "volcengine-ark-multimodal".to_owned(),
        base_url: "wss://openspeech.bytedance.com".to_owned(),
        api_key_env: Some("VOICE_TEST_UNSET_KEY".to_owned()),
        priority: 100,
        weight: 1,
    };
    let tts_model = VoiceModelInput {
        name: "doubao-tts".to_owned(),
        id: "seed-tts-2.0".to_owned(),
        role: "tts".to_owned(),
        voice: "zh_female_shuangkuaisisi_uranus_bigtts".to_owned(),
        speech_rate: 0,
        priority: 10,
        weight: 1,
        ..VoiceModelInput::default()
    };
    let asr_model = VoiceModelInput {
        name: "doubao-asr".to_owned(),
        id: "volc.seedasr.sauc.duration".to_owned(),
        role: "asr".to_owned(),
        voice: String::new(),
        speech_rate: 0,
        priority: 10,
        weight: 1,
        boosting_table_id: Some("boost-x".to_owned()),
        correct_table_id: Some("correct-y".to_owned()),
        ..VoiceModelInput::default()
    };

    // 1. 单张供应商卡片同时新增 TTS 与 ASR 产品
    voice_channel_profile_upsert_at(
        &config_path,
        volc.clone(),
        vec![tts_model.clone(), asr_model.clone()],
        None,
    )
    .expect("新增语音供应商档案必须成功");
    let after_add = voice_config_read_at(&config_path).unwrap();
    assert_eq!(after_add.channels.len(), 1);
    assert_eq!(after_add.models.len(), 2);
    assert!(!after_add.channels[0].api_key_configured);

    // 2. 编辑并改名：名下模型归属同步跟随
    let mut renamed = volc.clone();
    renamed.name = "volc-main".to_owned();
    renamed.priority = 200;
    let mut edited_tts = tts_model.clone();
    edited_tts.voice = "zh_male_m191_uranus_bigtts".to_owned();
    voice_channel_profile_upsert_at(
        &config_path,
        renamed,
        vec![edited_tts, asr_model],
        Some("volcengine".to_owned()),
    )
    .expect("改名更新必须成功");
    let after_edit = voice_config_read_at(&config_path).unwrap();
    assert_eq!(after_edit.channels[0].name, "volc-main");
    assert_eq!(after_edit.channels[0].priority, 200);
    assert!(
        after_edit
            .models
            .iter()
            .all(|item| item.channel == "volc-main")
    );
    assert_eq!(after_edit.models[0].voice, "zh_male_m191_uranus_bigtts");

    // 3. 缺音色的 TTS 必须被拒绝且不改磁盘
    let mut broken = tts_model;
    broken.voice.clear();
    assert!(
        voice_channel_profile_upsert_at(
            &config_path,
            volc,
            vec![broken],
            Some("volc-main".to_owned()),
        )
        .is_err()
    );
    assert_eq!(
        voice_config_read_at(&config_path).unwrap().channels[0].name,
        "volc-main"
    );

    // 4. 移除供应商：连带删除名下全部产品
    voice_channel_profile_remove_at(&config_path, "volc-main").expect("移除必须成功");
    let after_remove = voice_config_read_at(&config_path).unwrap();
    assert!(after_remove.channels.is_empty());
    assert!(after_remove.models.is_empty());

    // 5. 重复移除报错
    assert!(voice_channel_profile_remove_at(&config_path, "volc-main").is_err());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn front_model_is_projected_preserved_and_listed_in_text_models() {
    let (dir, config_path) = temp_config();
    let mut cfg = axon_config::AxonConfig {
        providers: vec![
            axon_config::ProviderConfig::new(
                "openai",
                axon_config::PROVIDER_PROTOCOL_OPENAI,
                "https://api.example.invalid/v1",
            ),
            axon_config::ProviderConfig {
                enabled: false,
                ..axon_config::ProviderConfig::new(
                    "disabled-p",
                    axon_config::PROVIDER_PROTOCOL_OPENAI,
                    "https://disabled.example.invalid/v1",
                )
            },
        ],
        models: vec![
            axon_config::ModelConfig {
                name: "fast-chat".to_owned(),
                id: "gpt-5.4-mini".to_owned(),
                provider: "openai".to_owned(),
                ..axon_config::ModelConfig::default()
            },
            axon_config::ModelConfig {
                name: "hidden-chat".to_owned(),
                id: "gpt-hidden".to_owned(),
                provider: "disabled-p".to_owned(),
                ..axon_config::ModelConfig::default()
            },
            axon_config::ModelConfig {
                name: "embed-m".to_owned(),
                id: "embed".to_owned(),
                provider: "openai".to_owned(),
                supports_embedding: true,
                embedding_dimension: 1536,
                ..axon_config::ModelConfig::default()
            },
        ],
        ..axon_config::AxonConfig::default()
    };
    cfg.agent.default_model = "fast-chat".to_owned();
    cfg.agent.fast_model = "fast-chat".to_owned();
    cfg.voice.front_model = Some("fast-chat".to_owned());
    ConfigLoader::save_to_path(&config_path, &cfg).unwrap();

    let dto = voice_config_read_at(&config_path).unwrap();
    assert_eq!(dto.front_model.as_deref(), Some("fast-chat"));
    assert_eq!(dto.default_model, "fast-chat");
    assert_eq!(dto.text_models, vec!["fast-chat".to_owned()]);
    assert!(dto.asr_correction);
    assert!(!dto.uplink_denoise);
    assert_eq!(dto.end_silence_ms, 1_100);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn protocol_switch_strips_foreign_asr_table_ids_in_dto_and_profile_upsert() {
    let dto = VoiceConfigDto {
        front_model: None,
        hot_words: Vec::new(),
        uplink_denoise: false,
        asr_correction: true,
        end_silence_ms: 1_100,
        channels: vec![VoiceChannelDto {
            name: "bailian".to_owned(),
            enabled: true,
            protocol: "dashscope".to_owned(),
            base_url: "wss://dashscope.aliyuncs.com/api-ws/v1/inference".to_owned(),
            api_key_env: Some("DASHSCOPE_API_KEY".to_owned()),
            api_key_configured: false,
            priority: 100,
            weight: 1,
        }],
        models: vec![VoiceModelDto {
            name: "asr-1".to_owned(),
            channel: "bailian".to_owned(),
            id: "qwen-audio-3.1-asr-flash-streaming".to_owned(),
            role: "asr".to_owned(),
            voice: String::new(),
            speech_rate: 0,
            priority: 0,
            weight: 1,
            boosting_table_id: Some("stale-boost".to_owned()),
            correct_table_id: Some("stale-correct".to_owned()),
            vocabulary_id: Some("  vocab-keep  ".to_owned()),
            tone_tags: vec!["开心".to_owned()],
        }],
        protocols: Vec::new(),
        roles: Vec::new(),
        text_models: Vec::new(),
        default_model: String::new(),
    };
    let restored = from_dto(dto, &BTreeMap::new());
    assert_eq!(restored.models[0].boosting_table_id, None);
    assert_eq!(restored.models[0].correct_table_id, None);
    assert_eq!(
        restored.models[0].vocabulary_id.as_deref(),
        Some("vocab-keep")
    );
    assert!(restored.models[0].tone_tags.is_empty());
}

#[test]
fn tts_tone_tags_roundtrip_and_normalize_across_dto_and_profile_upsert() {
    let (dir, config_path) = temp_config();
    let channel = VoiceChannelInput {
        name: "bailian".to_owned(),
        enabled: true,
        protocol: "dashscope".to_owned(),
        base_url: "wss://dashscope.aliyuncs.com/api-ws/v1/inference".to_owned(),
        api_key_env: Some("DASHSCOPE_API_KEY".to_owned()),
        priority: 100,
        weight: 1,
    };
    let tts = VoiceModelInput {
        name: "qwen-tts".to_owned(),
        id: "qwen-audio-3.1-tts-plus".to_owned(),
        role: "tts".to_owned(),
        voice: "longanlingxin_v3.1".to_owned(),
        tone_tags: vec![
            " happy ".to_owned(),
            "calm".to_owned(),
            "HAPPY".to_owned(),
            "".to_owned(),
        ],
        ..VoiceModelInput::default()
    };
    voice_channel_profile_upsert_at(&config_path, channel, vec![tts], None)
        .expect("保存带 tone_tags 的 TTS 产品应成功");
    let dto = voice_config_read_at(&config_path).unwrap();
    assert_eq!(dto.models[0].tone_tags, vec!["happy", "calm"]);

    let _ = std::fs::remove_dir_all(dir);
}
