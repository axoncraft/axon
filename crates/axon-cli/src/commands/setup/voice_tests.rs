use std::fs;

use axon_config::setup::EnvKeyChange;
use axon_config::{AxonConfig, ConfigLoader, VoiceChannelConfig, to_toml_string};

use super::{VoiceSetupReport, apply_voice_mutation, render_text, run_voice_setup};
use crate::{
    AxonCli, AxonCommand, OutputFormat, SetupSubcommand, VoiceProviderProtocolArg, VoiceRoleArg,
    VoiceSetupCommand,
};

fn voice_command(args: &[&str]) -> VoiceSetupCommand {
    let mut argv = vec!["axon", "setup", "voice"];
    argv.extend_from_slice(args);
    let cli = AxonCli::parse_from_args(argv);
    match cli.command {
        Some(AxonCommand::Setup(setup)) => match setup.command {
            Some(SetupSubcommand::Voice(voice)) => voice,
            _ => panic!("未解析到 voice 子命令"),
        },
        _ => panic!("未解析到 setup 命令"),
    }
}

#[test]
fn voice_mutation_roundtrip_auto_fills_provider_defaults() {
    let command = voice_command(&[
        "--channel",
        "volcengine",
        "--protocol",
        "volcengine-ark-multimodal",
        "--channel-priority",
        "100",
        "--channel-weight",
        "5",
        "--model",
        "doubao-seed-tts-2.0",
        "--role",
        "tts",
        "--speaker",
        "zh_female_shuangkuaisisi_uranus_bigtts",
        "--rate",
        "20",
        "--model-priority",
        "7",
        "--model-weight",
        "3",
    ]);
    let mut config = AxonConfig::default();
    let (changed, env_changes) = apply_voice_mutation(&mut config, &command).unwrap();

    assert!(env_changes.is_empty());
    assert!(config.voice.is_available());
    assert_eq!(config.voice.channels[0].name, "volcengine");
    assert_eq!(
        config.voice.channels[0].base_url,
        "wss://openspeech.bytedance.com"
    );
    assert_eq!(
        config.voice.channels[0].api_key_env.as_deref(),
        Some("ARK_KEY")
    );
    assert_eq!(config.voice.channels[0].priority, 100);
    assert_eq!(config.voice.channels[0].weight, 5);
    assert_eq!(config.voice.models[0].id, "doubao-seed-tts-2.0");
    assert_eq!(config.voice.models[0].priority, 7);
    assert_eq!(config.voice.models[0].weight, 3);
    assert_eq!(config.voice.models[0].role, "tts");
    assert_eq!(
        config.voice.models[0].voice,
        "zh_female_shuangkuaisisi_uranus_bigtts"
    );
    assert_eq!(config.voice.models[0].speech_rate, 20);
    assert!(
        changed
            .iter()
            .any(|item| item == "voice.channel.volcengine")
    );

    let text = to_toml_string(&config).unwrap();
    let restored: AxonConfig = toml::from_str(&text).unwrap();
    assert_eq!(restored, config);
}

#[test]
fn voice_mutation_supports_rename_enable_toggle_secret_and_removals() {
    let mut config = AxonConfig::default();
    let add = voice_command(&[
        "--channel",
        "bailian",
        "--protocol",
        "dashscope",
        "--model",
        "qwen-tts",
        "--id",
        "qwen-audio-3.1-tts-plus",
        "--role",
        "tts",
        "--speaker",
        "Cherry",
    ]);
    apply_voice_mutation(&mut config, &add).unwrap();
    assert_eq!(
        config.voice.channels[0].base_url,
        "wss://dashscope.aliyuncs.com/api-ws/v1/inference"
    );

    // 改名、停用并写入密钥
    let edit = voice_command(&[
        "--channel",
        "bailian",
        "--rename-channel",
        "bailian-main",
        "--channel-enabled",
        "false",
        "--api-key",
        "sk-demo-voice-secret",
    ]);
    let (_, env_changes) = apply_voice_mutation(&mut config, &edit).unwrap();
    assert_eq!(config.voice.channels[0].name, "bailian-main");
    assert!(!config.voice.channels[0].enabled);
    assert_eq!(
        config.voice.channels[0].api_key_env.as_deref(),
        Some("DASHSCOPE_API_KEY")
    );
    assert_eq!(
        config.voice.models[0].channel, "bailian-main",
        "供应商改名必须同步名下语音产品归属"
    );
    assert_eq!(
        env_changes,
        vec![EnvKeyChange::Set(
            "DASHSCOPE_API_KEY".to_owned(),
            "sk-demo-voice-secret".to_owned()
        )]
    );

    // 移除单条产品
    let remove_model = voice_command(&["--remove-model", "qwen-tts"]);
    apply_voice_mutation(&mut config, &remove_model).unwrap();
    assert!(config.voice.models.is_empty());

    // 再补一条 ASR 产品后整供应商移除，验证连带删除
    let readd_asr = voice_command(&[
        "--channel",
        "bailian-main",
        "--model",
        "qwen-asr",
        "--id",
        "qwen-audio-3.1-asr-flash-filetrans",
        "--role",
        "asr",
    ]);
    apply_voice_mutation(&mut config, &readd_asr).unwrap();
    let remove_channel = voice_command(&["--remove-channel", "bailian-main"]);
    apply_voice_mutation(&mut config, &remove_channel).unwrap();
    assert!(config.voice.channels.is_empty());
    assert!(config.voice.models.is_empty());
}

#[test]
fn voice_mutation_rejects_dangling_channel_or_model_flags() {
    let mut config = AxonConfig::default();
    let missing_channel = voice_command(&["--base-url", "wss://example.invalid"]);
    assert!(apply_voice_mutation(&mut config, &missing_channel).is_err());

    let missing_model = voice_command(&["--role", "tts", "--speaker", "v1"]);
    assert!(apply_voice_mutation(&mut config, &missing_model).is_err());
}

#[test]
fn voice_mutation_rejects_tts_model_without_speaker() {
    let command = voice_command(&[
        "--channel",
        "volcengine",
        "--model",
        "seed-tts-2.0",
        "--role",
        "tts",
    ]);
    let mut config = AxonConfig::default();
    assert!(apply_voice_mutation(&mut config, &command).is_err());
}

#[test]
fn voice_enum_arguments_map_to_config_values() {
    assert_eq!(VoiceRoleArg::Asr.as_config_value(), "asr");
    assert_eq!(VoiceRoleArg::Tts.as_config_value(), "tts");
    assert_eq!(
        VoiceProviderProtocolArg::VolcengineArkMultimodal.as_config_value(),
        "volcengine-ark-multimodal"
    );
    assert_eq!(
        VoiceProviderProtocolArg::Dashscope.as_config_value(),
        "dashscope"
    );
}

#[test]
fn voice_read_without_mutation_changes_nothing() {
    let command = voice_command(&[]);
    assert!(!command.has_mutation());
    let config = AxonConfig::default();
    let mut candidate = config.clone();
    let (changed, env_changes) = apply_voice_mutation(&mut candidate, &command).unwrap();
    assert!(changed.is_empty());
    assert!(env_changes.is_empty());
    assert_eq!(candidate, config);
}

#[test]
fn report_never_leaks_plaintext_api_key_in_json_or_text() {
    let dir = axon_test_support::test_temp_dir();
    let config_path = dir.path().join("config.toml");
    let env_path = dir.path().join(".env");
    let mut config = AxonConfig::default();
    config.voice.channels.push(VoiceChannelConfig {
        name: "secret-channel".to_owned(),
        api_key: Some("sk-top-secret-voice-value".to_owned()),
        api_key_env: Some("VOICE_TEST_ENV".to_owned()),
        base_url: "wss://openspeech.bytedance.com".to_owned(),
        ..VoiceChannelConfig::default()
    });
    let report = VoiceSetupReport::new(&config_path, &env_path, &config, Vec::new(), false, false);
    let json = serde_json::to_string(&report).unwrap();
    let text = render_text(&report);
    assert!(
        !json.contains("sk-top-secret-voice-value"),
        "JSON 报告不得泄露明文密钥"
    );
    assert!(
        !text.contains("sk-top-secret-voice-value"),
        "文本报告不得泄露明文密钥"
    );
    assert!(text.contains("secret-channel"));
}

#[test]
fn run_voice_setup_writes_config_and_env_atomically() {
    let dir = axon_test_support::test_temp_dir();
    let config_path = dir.path().join("config.toml");
    let env_path = dir.path().join(".env");

    let write_cmd = voice_command(&[
        "--channel",
        "bailian",
        "--protocol",
        "dashscope",
        "--api-key-env",
        "MY_VOICE_KEY",
        "--api-key",
        "sk-voice-test-12345",
        "--model",
        "qwen-tts",
        "--id",
        "qwen-audio-3.1-tts-plus",
        "--role",
        "tts",
        "--speaker",
        "Cherry",
    ]);
    let write_result = run_voice_setup(&write_cmd, OutputFormat::Json, Some(&config_path));
    assert_eq!(write_result.exit_code, 0, "stdout={}", write_result.stdout);
    assert!(!write_result.stdout.contains("sk-voice-test-12345"));
    assert!(
        fs::read_to_string(&env_path)
            .unwrap()
            .contains("MY_VOICE_KEY=sk-voice-test-12345")
    );

    let loaded = ConfigLoader::load_from_path(&config_path).unwrap();
    assert_eq!(loaded.config.voice.channels.len(), 1);
    assert_eq!(loaded.config.voice.models.len(), 1);

    let read_result = run_voice_setup(&voice_command(&[]), OutputFormat::Text, Some(&config_path));
    assert_eq!(read_result.exit_code, 0);
    assert!(read_result.stdout.contains("bailian"));
    assert!(read_result.stdout.contains("MY_VOICE_KEY [已就绪]"));
    assert!(read_result.stdout.contains("qwen-tts"));

    let clear_key = voice_command(&["--channel", "bailian", "--clear-api-key"]);
    let clear_result = run_voice_setup(&clear_key, OutputFormat::Text, Some(&config_path));
    assert_eq!(clear_result.exit_code, 0);
    assert!(clear_result.stdout.contains("MY_VOICE_KEY [缺失]"));
}

#[test]
fn setup_voice_front_model_sets_validates_and_clears() {
    let mut config = AxonConfig {
        providers: vec![axon_config::ProviderConfig::new(
            "openai",
            axon_config::PROVIDER_PROTOCOL_OPENAI,
            "https://api.example.invalid/v1",
        )],
        models: vec![axon_config::ModelConfig {
            name: "fast-voice".to_owned(),
            id: "gpt-5.4-mini".to_owned(),
            provider: "openai".to_owned(),
            ..axon_config::ModelConfig::default()
        }],
        ..AxonConfig::default()
    };
    config.agent.default_model = "fast-voice".to_owned();
    config.agent.fast_model = "fast-voice".to_owned();

    let set_cmd = voice_command(&["--front-model", "fast-voice"]);
    let (changed, _) = apply_voice_mutation(&mut config, &set_cmd).unwrap();
    assert_eq!(config.voice.normalized_front_model(), Some("fast-voice"));
    assert!(
        changed
            .iter()
            .any(|item| item == "voice.front_model:fast-voice")
    );

    let clear_cmd = voice_command(&["--front-model", "none"]);
    let (changed, _) = apply_voice_mutation(&mut config, &clear_cmd).unwrap();
    assert_eq!(config.voice.normalized_front_model(), None);
    assert!(
        changed
            .iter()
            .any(|item| item == "voice.front_model.cleared")
    );
}

#[test]
fn setup_voice_recognition_tuning_and_asr_tables_roundtrip() {
    let mut config = AxonConfig::default();
    let cmd = voice_command(&[
        "--channel",
        "volcengine",
        "--protocol",
        "volcengine-ark-multimodal",
        "--model",
        "doubao-asr",
        "--role",
        "asr",
        "--boosting-table-id",
        "boost-1",
        "--correct-table-id",
        "correct-2",
        "--uplink-denoise",
        "true",
        "--asr-correction",
        "false",
        "--end-silence-ms",
        "1400",
        "--hot-words",
        "Axon, Tauri，知微",
    ]);
    apply_voice_mutation(&mut config, &cmd).unwrap();
    assert!(config.voice.uplink_denoise);
    assert!(!config.voice.asr_correction);
    assert_eq!(config.voice.end_silence_ms, 1_400);
    assert_eq!(config.voice.hot_words, vec!["Axon", "Tauri", "知微"]);
    assert_eq!(
        config.voice.models[0].boosting_table_id.as_deref(),
        Some("boost-1")
    );
    assert_eq!(
        config.voice.models[0].correct_table_id.as_deref(),
        Some("correct-2")
    );

    let clear_words = voice_command(&["--hot-words", "none"]);
    apply_voice_mutation(&mut config, &clear_words).unwrap();
    assert!(config.voice.hot_words.is_empty());

    // 切换渠道协议到百炼并误传火山表 ID：自动剥离异构表 ID，仅保留百炼 vocabulary_id。
    let switch_to_dashscope = voice_command(&[
        "--channel",
        "volcengine",
        "--protocol",
        "dashscope",
        "--model",
        "doubao-asr",
        "--boosting-table-id",
        "stale-volc",
        "--vocabulary-id",
        "vocab-99",
    ]);
    apply_voice_mutation(&mut config, &switch_to_dashscope).unwrap();
    assert_eq!(config.voice.models[0].boosting_table_id, None);
    assert_eq!(config.voice.models[0].correct_table_id, None);
    assert_eq!(
        config.voice.models[0].vocabulary_id.as_deref(),
        Some("vocab-99")
    );

    // TTS 产品支持通过 --tone-tags 设置与清空（兼容空格分隔与「标签：含义」）；ASR 产品不会保留 tone_tags。
    let add_tts = voice_command(&[
        "--channel",
        "volcengine",
        "--model",
        "qwen-tts",
        "--role",
        "tts",
        "--speaker",
        "longanlingxin_v3.1",
        "--tone-tags",
        "[sad]: 悲伤 [amazed]：惊叹, [SAD]：重复",
    ]);
    apply_voice_mutation(&mut config, &add_tts).unwrap();
    assert_eq!(
        config.voice.models[1].tone_tags,
        vec!["[sad]：悲伤", "[amazed]：惊叹"]
    );

    let clear_tts_tags = voice_command(&["--model", "qwen-tts", "--tone-tags", "none"]);
    apply_voice_mutation(&mut config, &clear_tts_tags).unwrap();
    assert!(config.voice.models[1].tone_tags.is_empty());
}
