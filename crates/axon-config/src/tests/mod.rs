use super::{
    AxonConfig, ConfigLoader, ConfigValue, ModelConfig, REASONING_EFFORT_VALUES, USER_AXON_DIR,
    USER_CONFIG_FILE, config_key_specs, default_user_axon_root_path_from_env, get_config_value,
    set_config_value,
};

#[test]
fn log_level_warning_alias_is_canonicalized_without_duplicate_options() {
    let mut config = AxonConfig::default();
    set_config_value(&mut config, "agent.log_level", "warning").unwrap();
    assert_eq!(config.agent.log_level, "warn");
    let spec = config_key_specs()
        .iter()
        .find(|spec| spec.key == "agent.log_level")
        .unwrap();
    assert_eq!(spec.options, &["trace", "debug", "info", "warn", "error"]);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    config.agent.log_level = "warning".to_owned();
    ConfigLoader::save_to_path(&path, &config).unwrap();
    assert_eq!(
        ConfigLoader::load_from_path(&path)
            .unwrap()
            .config
            .agent
            .log_level,
        "warn"
    );
}

#[test]
fn default_loader_records_config_sources() {
    let loaded = ConfigLoader::load_defaults().unwrap();

    assert!(loaded.config.validate().is_ok());
    assert!(loaded.report.ensure_no_secret_plaintext().is_ok());
    assert!(
        loaded
            .report
            .entries
            .iter()
            .all(|entry| entry.key != "goals")
    );
}

#[test]
fn config_accepts_official_reasoning_effort_union_only() {
    for effort in REASONING_EFFORT_VALUES {
        let mut config = AxonConfig::default();
        config.agent.reasoning_effort = (*effort).to_owned();
        assert!(config.validate().is_ok(), "应接受 {effort}");
    }
    for effort in ["ultra", "think-high", "maximum"] {
        let mut config = AxonConfig::default();
        config.agent.reasoning_effort = effort.to_owned();
        assert!(config.validate().is_err(), "应拒绝 {effort}");
    }
}

#[test]
fn root_config_example_toml_is_loadable() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let example_path = manifest_dir
        .parent()
        .and_then(std::path::Path::parent)
        .expect("crate 应位于 workspace/crates/axon-config")
        .join("config.example.toml");

    /*
     * 先确认示例文件真的在，再解析。
     *
     * `ConfigLoader::load_from_path` 对不存在的路径回落到 `AxonConfig::default()`，
     * 于是文件缺失只会表现成「default_model 是空串」这种看不出所以然的断言失败。
     * 示例文件是仓库资产，缺失只可能是并发改动（git 操作、备份/索引进程）或真的被删：
     * 短暂缺失先重试一次，仍然不在就带着确切路径失败。
     */
    let mut attempts = 0;
    while !example_path.is_file() && attempts < 2 {
        attempts += 1;
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        example_path.is_file(),
        "仓库根的 config.example.toml 缺失：{}",
        example_path.display()
    );

    let loaded = ConfigLoader::load_from_path(&example_path).unwrap();

    assert_eq!(loaded.config.agent.default_model, "gpt-4o-coding");
    assert!(loaded.config.validate().is_ok());
}

#[test]
fn invalid_limits_fail_closed() {
    let mut config = AxonConfig::default();
    config.agent.max_subagent_threads = 0;
    assert!(config.validate().is_err());

    let mut config = AxonConfig::default();
    config.agent.max_subagent_active_turns = 0;
    assert!(config.validate().is_err());

    let mut config = AxonConfig::default();
    config.agent.primary_turn_max_concurrency = 0;
    assert!(config.validate().is_err());
}

#[test]
fn config_key_registry_exposes_editability() {
    let specs = config_key_specs();
    let editable_keys = [
        "agent.max_subagent_threads",
        "agent.max_subagent_active_turns",
        "agent.primary_turn_max_concurrency",
        "channel_balancer.failure_threshold",
        "channel_balancer.cooldown_ms",
        "channel_balancer.affinity_ttl_ms",
        "memory.embedding.enabled",
        "memory.embedding.model",
        "memory.embedding.dimension",
        "remote.gateway.http_bind",
        "remote.tunnel.enabled",
        "remote.tunnel.relay_urls",
        "remote.push.enabled",
        "remote.push.relay_url",
        "remote.push.default_privacy_mode",
    ];

    for key in editable_keys {
        assert_config_key_editability(specs, key, true);
    }
    let memory_keys: Vec<&str> = specs
        .iter()
        .filter_map(|spec| spec.key.strip_prefix("memory.").map(|_| spec.key))
        .collect();
    assert_eq!(
        memory_keys,
        [
            "memory.embedding.enabled",
            "memory.embedding.model",
            "memory.embedding.dimension"
        ]
    );
    let mut dim_cfg = AxonConfig::default();
    assert!(set_config_value(&mut dim_cfg, "memory.embedding.dimension", "384").is_ok());
    assert_eq!(dim_cfg.memory.embedding.dimension, 384);
    assert!(set_config_value(&mut dim_cfg, "memory.embedding.dimension", "0").is_ok());
    assert!(set_config_value(&mut dim_cfg, "memory.embedding.dimension", "bad").is_err());
    let dim_spec = specs
        .iter()
        .find(|spec| spec.key == "memory.embedding.dimension")
        .expect("dimension spec 应存在");
    assert_eq!(dim_spec.setup_module, "");
    assert_target_config_keys_removed(specs);
    assert!(specs.iter().all(|spec| !spec.key.starts_with("goals.")));
    assert!(specs.iter().all(|spec| !spec.key.starts_with("lsp.")));
    assert!(
        specs
            .iter()
            .all(|spec| !spec.key.starts_with("apply_edit."))
    );
    assert!(
        specs
            .iter()
            .all(|spec| !spec.key.starts_with("attachment."))
    );
    assert!(specs.iter().all(|spec| spec.key != "memory.enabled"));
    assert!(specs.iter().all(|spec| !spec.key.starts_with("terminal.")));
    assert!(
        specs
            .iter()
            .all(|spec| spec.key != "apply_edit.require_fresh_diagnostics")
    );
    assert!(
        specs
            .iter()
            .all(|spec| spec.key != "apply_edit.post_apply_verify_diagnostics")
    );
    assert!(
        specs
            .iter()
            .all(|spec| spec.key != "channel_balancer.enable_failover")
    );
}

fn assert_config_key_editability(specs: &[super::ConfigKeySpec], key: &str, editable: bool) {
    assert!(
        specs
            .iter()
            .any(|spec| spec.key == key && spec.editable == editable),
        "配置键 {key} 的 editable 应为 {editable}"
    );
}

#[test]
fn rejects_unknown_config_keys() {
    let mut config = AxonConfig::default();

    assert!(set_config_value(&mut config, "unknown_namespace.unknown_key", "12000").is_err());
}

#[test]
fn agent_config_values_roundtrip_and_validate_bounds() {
    let mut config = AxonConfig::default();

    let value = set_config_value(&mut config, "agent.max_subagent_threads", "4").unwrap();
    assert_eq!(value, ConfigValue::Unsigned(4));
    assert_eq!(config.agent.max_subagent_threads, 4);

    let value = set_config_value(&mut config, "agent.max_subagent_active_turns", "2").unwrap();
    assert_eq!(value, ConfigValue::Unsigned(2));
    assert_eq!(config.agent.max_subagent_active_turns, 2);

    let value = set_config_value(&mut config, "agent.primary_turn_max_concurrency", "8").unwrap();
    assert_eq!(value, ConfigValue::Unsigned(8));
    assert_eq!(config.agent.primary_turn_max_concurrency, 8);

    assert_eq!(
        get_config_value(&config, "agent.max_subagent_threads"),
        Some(ConfigValue::Unsigned(4))
    );
    assert_eq!(
        get_config_value(&config, "agent.max_subagent_active_turns"),
        Some(ConfigValue::Unsigned(2))
    );
    assert_eq!(
        get_config_value(&config, "agent.primary_turn_max_concurrency"),
        Some(ConfigValue::Unsigned(8))
    );
    assert!(set_config_value(&mut config, "agent.max_subagent_threads", "0").is_err());
    assert!(set_config_value(&mut config, "agent.max_subagent_active_turns", "0").is_err());
    assert!(set_config_value(&mut config, "agent.primary_turn_max_concurrency", "0").is_err());
}

/// agent.log_level 往返：大小写归一小写，非法级别拒绝。
#[test]
fn agent_log_level_roundtrip_and_rejects_unknown_values() {
    let mut config = AxonConfig::default();

    let value = set_config_value(&mut config, "agent.log_level", " INFO ").unwrap();
    assert_eq!(value, ConfigValue::String("info".to_owned()));
    assert_eq!(config.agent.log_level, "info");
    assert_eq!(
        get_config_value(&config, "agent.log_level"),
        Some(ConfigValue::String("info".to_owned()))
    );

    set_config_value(&mut config, "agent.log_level", "WARN").unwrap();
    assert_eq!(config.agent.log_level, "warn");

    assert!(set_config_value(&mut config, "agent.log_level", "verbose").is_err());
    assert!(set_config_value(&mut config, "agent.log_level", "").is_err());
}

#[test]
fn memory_and_channel_balancer_config_values_roundtrip() {
    let mut config = AxonConfig::default();

    let value = set_config_value(&mut config, "channel_balancer.failure_threshold", "5").unwrap();
    assert_eq!(value, ConfigValue::Unsigned(5));
    assert_eq!(config.channel_balancer.failure_threshold, 5);

    let value = set_config_value(&mut config, "channel_balancer.cooldown_ms", "45000").unwrap();
    assert_eq!(value, ConfigValue::Unsigned(45_000));
    assert_eq!(config.channel_balancer.cooldown_ms, 45_000);
    assert!(set_config_value(&mut config, "channel_balancer.cooldown_ms", "0").is_err());

    assert_eq!(
        set_config_value(&mut config, "memory.embedding.enabled", "false").unwrap(),
        ConfigValue::Bool(false)
    );
    assert_eq!(
        get_config_value(&config, "memory.embedding.enabled"),
        Some(ConfigValue::Bool(false))
    );
}

#[test]
fn removed_runtime_config_keys_are_not_user_editable() {
    let mut config = AxonConfig::default();

    assert!(set_config_value(&mut config, "channel_balancer.enable_failover", "false").is_err());
    assert_eq!(
        get_config_value(&config, "channel_balancer.enable_failover"),
        None
    );
    assert!(set_config_value(&mut config, "memory.enabled", "false").is_err());
    assert_eq!(get_config_value(&config, "memory.enabled"), None);
    assert!(set_config_value(&mut config, "memory.concurrency", "12").is_err());
    assert_eq!(get_config_value(&config, "memory.concurrency"), None);
    assert_eq!(get_config_value(&config, "memory.internal_limit"), None);
    assert!(set_config_value(&mut config, "memory.internal_limit", "8").is_err());
    // 子代理不再持有派发工具，嵌套深度没有可约束的对象，该键已随配置项一起退役。
    assert!(set_config_value(&mut config, "agent.max_subagent_depth", "3").is_err());
    assert_eq!(get_config_value(&config, "agent.max_subagent_depth"), None);
}

#[test]
fn gateway_listener_addresses_roundtrip_and_validate() {
    let mut config = AxonConfig::default();
    set_config_value(&mut config, "remote.gateway.http_bind", "0.0.0.0:3143").unwrap();
    assert_eq!(
        get_config_value(&config, "remote.gateway.http_bind"),
        Some(ConfigValue::String("0.0.0.0:3143".to_owned()))
    );
    assert!(config.validate().is_ok());
}

#[test]
fn internal_lsp_and_diagnostics_keys_are_not_user_editable() {
    let mut config = AxonConfig::default();

    for key in [
        "lsp.read_file_mode",
        "apply_edit.require_fresh_diagnostics",
        "apply_edit.post_apply_verify_diagnostics",
        "apply_edit.require_pre_hash",
        "apply_edit.require_diff_complete",
    ] {
        assert_eq!(get_config_value(&config, key), None);
        assert!(set_config_value(&mut config, key, "true").is_err());
    }

    let toml = super::to_toml_string(&config).unwrap();
    assert!(!toml.contains("[lsp]"));
    assert!(!toml.contains("[apply_edit]"));
    assert!(!toml.contains("require_fresh_diagnostics"));
    assert!(!toml.contains("post_apply_verify_diagnostics"));
    assert!(!toml.contains("require_pre_hash"));
    assert!(!toml.contains("require_diff_complete"));
    assert!(!toml.contains("enable_failover"));
    assert!(!toml.contains("memory.enabled"));
}

#[test]
fn goal_config_namespace_is_absent() {
    let mut config = AxonConfig::default();

    assert_eq!(get_config_value(&config, "goals.workflow_budget"), None);
    assert!(set_config_value(&mut config, "goals.workflow_budget", "1").is_err());

    let toml = super::to_toml_string(&config).unwrap();
    assert!(!toml.contains("[goals]"));
}

#[test]
fn attachment_config_keys_are_not_user_editable() {
    let mut config = AxonConfig::default();

    for key in [
        "attachment.max_file_bytes",
        "attachment.max_inline_preview_bytes",
        "attachment.allowed_mime_types",
        "attachment.blob_ttl_ms",
        "attachment.default_prompt_policy",
        "attachment.remote_upload_default",
    ] {
        assert_eq!(get_config_value(&config, key), None);
        assert!(set_config_value(&mut config, key, "1").is_err());
    }

    let toml = super::to_toml_string(&config).unwrap();
    assert!(!toml.contains("[attachment]"));
    assert!(!toml.contains("max_file_bytes"));
    assert!(!toml.contains("max_inline_preview_bytes"));
    assert!(!toml.contains("allowed_mime_types"));
    assert!(!toml.contains("blob_ttl_ms"));
}

#[path = "persistence_tests.rs"]
mod persistence_tests;
fn config_backup_count(root: &std::path::Path) -> usize {
    std::fs::read_dir(root)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("config.toml.backup-")
        })
        .count()
}

#[test]
fn unknown_memory_pipeline_fields_are_ignored() {
    let path = axon_test_support::test_temp_root().join(format!(
        "axon-config-{}-memory-concurrency.toml",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    std::fs::write(
        &path,
        r"
[memory]
concurrency = 8
",
    )
    .unwrap();

    // 未声明字段只忽略，不阻断加载；保存时也不会被写回。
    let loaded = ConfigLoader::load_from_path(&path).unwrap();
    let serialized = crate::to_toml_string(&loaded.config).unwrap();
    assert!(!serialized.contains("concurrency"));

    let _ = std::fs::remove_file(path);
}

#[test]
fn removed_channel_balancer_and_remote_keys_are_rejected_in_toml_and_registry() {
    let invalid_cases = [
        (
            "channel_balancer.telemetry_persistence_enabled",
            "[channel_balancer]\ntelemetry_persistence_enabled = true\n",
        ),
        (
            "remote.gateway.api_token_env",
            "[remote.gateway]\napi_token_env = \"CUSTOM_TOKEN\"\n",
        ),
        (
            "remote.gateway.websocket_bind",
            "[remote.gateway]\nwebsocket_bind = \"0.0.0.0:3144\"\n",
        ),
        (
            "remote.gateway.auth_keys",
            "[remote.gateway]\nauth_keys = \"custom-keys.json\"\n",
        ),
        (
            "remote.gateway.legacy_token_enabled",
            "[remote.gateway]\nlegacy_token_enabled = false\n",
        ),
        (
            "remote.gateway.mdns_enabled",
            "[remote.gateway]\nmdns_enabled = true\n",
        ),
        (
            "remote.tunnel.p2p_enabled",
            "[remote.tunnel]\np2p_enabled = false\n",
        ),
        (
            "remote.tunnel.udp_reflect_addr",
            "[remote.tunnel]\nudp_reflect_addr = \"relay.example.com:3478\"\n",
        ),
        (
            "remote.push.relay_token_env",
            "[remote.push]\nrelay_token_env = \"CUSTOM_PUSH_TOKEN\"\n",
        ),
    ];

    let mut config = AxonConfig::default();
    for (removed, toml_snippet) in invalid_cases {
        assert!(
            toml::from_str::<AxonConfig>(toml_snippet).is_err(),
            "{removed} 在严格模式下应被 TOML 反序列化拒绝"
        );
        assert_eq!(
            get_config_value(&config, removed),
            None,
            "{removed} 应已从配置读取表移除"
        );
        assert!(
            set_config_value(&mut config, removed, "test").is_err(),
            "{removed} 应拒绝写入"
        );
    }
}

#[test]
fn voice_front_model_key_roundtrips_clears_and_validates() {
    let mut config = AxonConfig::default();
    config.providers.push(crate::ProviderConfig {
        name: "openai".to_owned(),
        protocol: crate::PROVIDER_PROTOCOL_OPENAI.to_owned(),
        base_url: "https://api.example.com/v1".to_owned(),
        enabled: true,
        ..crate::ProviderConfig::default()
    });
    config.models.push(crate::ModelConfig {
        name: "smart".to_owned(),
        id: "gpt-5.4".to_owned(),
        provider: "openai".to_owned(),
        ..crate::ModelConfig::default()
    });
    config.models.push(crate::ModelConfig {
        name: "fast-voice".to_owned(),
        id: "gpt-5.4-mini".to_owned(),
        provider: "openai".to_owned(),
        ..crate::ModelConfig::default()
    });
    config.agent.default_model = "smart".to_owned();
    config.agent.fast_model = "fast-voice".to_owned();

    assert_eq!(
        get_config_value(&config, "voice.front_model"),
        Some(ConfigValue::String(String::new()))
    );
    assert_eq!(
        set_config_value(&mut config, "voice.front_model", "fast-voice").unwrap(),
        ConfigValue::String("fast-voice".to_owned())
    );
    assert_eq!(config.voice.front_model.as_deref(), Some("fast-voice"));

    assert!(set_config_value(&mut config, "voice.front_model", "missing-model").is_err());

    assert_eq!(
        set_config_value(&mut config, "voice.front_model", "  ").unwrap(),
        ConfigValue::String(String::new())
    );
    assert_eq!(config.voice.front_model, None);
}

#[test]
fn remote_push_config_roundtrips_and_validates() {
    let mut config = AxonConfig::default();
    assert!(!config.remote.push.enabled);
    assert_eq!(config.remote.push.default_privacy_mode, "redacted");
    assert!(config.validate().is_ok());

    set_config_value(&mut config, "remote.push.enabled", "true").unwrap();
    set_config_value(
        &mut config,
        "remote.push.relay_url",
        "https://push-relay.example.com",
    )
    .unwrap();
    set_config_value(&mut config, "remote.push.default_privacy_mode", "summary").unwrap();

    assert_eq!(
        get_config_value(&config, "remote.push.enabled"),
        Some(ConfigValue::Bool(true))
    );
    assert_eq!(
        get_config_value(&config, "remote.push.relay_url"),
        Some(ConfigValue::String(
            "https://push-relay.example.com".to_owned()
        ))
    );
    assert_eq!(
        get_config_value(&config, "remote.push.default_privacy_mode"),
        Some(ConfigValue::String("summary".to_owned()))
    );

    assert!(set_config_value(&mut config, "remote.push.default_privacy_mode", "full").is_err());
    assert!(set_config_value(&mut config, "remote.push.relay_url", "ftp://invalid").is_err());
}

#[test]
fn location_secret_key_env_allows_clearing_and_rejects_plaintext() {
    let mut config = AxonConfig::default();
    assert_eq!(
        get_config_value(&config, "location.tencent_secret_key_env"),
        Some(ConfigValue::String("TENCENT_MAP_SECRET_KEY".to_owned()))
    );

    set_config_value(&mut config, "location.tencent_secret_key_env", "  ").unwrap();
    assert_eq!(config.location.tencent_secret_key_env, "");

    set_config_value(&mut config, "location.tencent_secret_key_env", "MY_QQ_SK").unwrap();
    assert_eq!(config.location.tencent_secret_key_env, "MY_QQ_SK");

    assert!(
        set_config_value(
            &mut config,
            "location.tencent_secret_key_env",
            "bad-plaintext-sk"
        )
        .is_err()
    );
}

fn assert_target_config_keys_removed(specs: &[super::ConfigKeySpec]) {
    assert!(specs.iter().all(|spec| spec.key.starts_with("agent.")
        || spec.key.starts_with("remote.")
        || spec.key.starts_with("tui.")
        || spec.key.starts_with("memory.")
        || spec.key.starts_with("channel_balancer.")
        || spec.key.starts_with("voice.")
        || spec.key.starts_with("location.")));
}
