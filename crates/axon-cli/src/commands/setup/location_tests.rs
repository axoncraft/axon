use std::fs;

use axon_config::{AxonConfig, ConfigLoader, setup::EnvKeyChange};

use super::{
    apply_location_mutation, render_text, resolve_location_credentials_for_test, run_location_setup,
};
use crate::{AxonCli, AxonCommand, LocationSetupCommand, OutputFormat, SetupSubcommand};

fn location_command(args: &[&str]) -> LocationSetupCommand {
    let mut argv = vec!["axon", "setup", "location"];
    argv.extend_from_slice(args);
    let cli = AxonCli::parse_from_args(argv);
    match cli.command {
        Some(AxonCommand::Setup(setup)) => match setup.command {
            Some(SetupSubcommand::Location(location)) => location,
            _ => panic!("未解析到 location 子命令"),
        },
        _ => panic!("未解析到 setup 命令"),
    }
}

#[test]
fn location_mutation_sets_and_clears_tencent_secret_key_env() {
    let mut config = AxonConfig::default();
    let set_cmd = location_command(&[
        "--enabled",
        "true",
        "--provider",
        "tencent",
        "--api-key-env",
        "CUSTOM_QQ_KEY",
        "--api-key",
        "key-plain-value",
        "--secret-key-env",
        "CUSTOM_QQ_SK",
        "--secret-key",
        "sk-plain-value",
    ]);

    let (changed, env_changes) = apply_location_mutation(&mut config, &set_cmd).expect("mutate");
    assert!(config.location.enabled);
    assert_eq!(config.location.provider, "tencent");
    assert_eq!(config.location.tencent_api_key_env, "CUSTOM_QQ_KEY");
    assert_eq!(config.location.tencent_secret_key_env, "CUSTOM_QQ_SK");
    assert!(changed.iter().any(|item| item.contains("secret_key.set")));
    assert_eq!(
        env_changes,
        vec![
            EnvKeyChange::Set("CUSTOM_QQ_KEY".to_owned(), "key-plain-value".to_owned()),
            EnvKeyChange::Set("CUSTOM_QQ_SK".to_owned(), "sk-plain-value".to_owned()),
        ]
    );

    let disable_signing = location_command(&["--secret-key-env", "none"]);
    apply_location_mutation(&mut config, &disable_signing).expect("clear sk env");
    assert_eq!(config.location.tencent_secret_key_env, "");
}

#[test]
fn location_mutation_rejects_secret_key_when_sk_env_is_empty() {
    let mut config = AxonConfig::default();
    config.location.tencent_secret_key_env.clear();

    let cmd = location_command(&["--secret-key", "sk-value"]);
    let error = apply_location_mutation(&mut config, &cmd).expect_err("should fail");
    assert!(error.contains("签名密钥变量名"));
}

#[test]
fn run_location_setup_writes_atomically_and_redacts_secrets_in_reports() {
    let temp = axon_test_support::test_temp_dir();
    let config_path = temp.path().join("config.toml");
    let env_path = temp.path().join(".env");

    let write_cmd = location_command(&[
        "--enabled",
        "true",
        "--provider",
        "tencent",
        "--api-key-env",
        "TEST_LOC_CLI_KEY",
        "--api-key",
        "super-secret-api-key",
        "--secret-key-env",
        "TEST_LOC_CLI_SK",
        "--secret-key",
        "super-secret-sk-value",
    ]);
    let write_result = run_location_setup(&write_cmd, OutputFormat::Json, Some(&config_path));
    assert_eq!(write_result.exit_code, 0, "{}", write_result.stdout);
    assert!(
        !write_result.stdout.contains("super-secret-api-key"),
        "JSON 报告严禁泄露 API Key 明文"
    );
    assert!(
        !write_result.stdout.contains("super-secret-sk-value"),
        "JSON 报告严禁泄露 SK 明文"
    );

    let json: serde_json::Value = serde_json::from_str(&write_result.stdout).expect("valid json");
    assert_eq!(json["location"]["enabled"], true);
    assert_eq!(json["location"]["tencentApiKeyConfigured"], true);
    assert_eq!(json["location"]["tencentSecretKeyConfigured"], true);

    let loaded = ConfigLoader::load_from_path(&config_path).expect("load config");
    assert_eq!(
        loaded.config.location.tencent_secret_key_env,
        "TEST_LOC_CLI_SK"
    );
    let env_raw = fs::read_to_string(&env_path).expect("read .env");
    assert!(env_raw.contains("TEST_LOC_CLI_KEY=super-secret-api-key"));
    assert!(env_raw.contains("TEST_LOC_CLI_SK=super-secret-sk-value"));

    let clear_sk = location_command(&["--clear-secret-key"]);
    let clear_result = run_location_setup(&clear_sk, OutputFormat::Text, Some(&config_path));
    assert_eq!(clear_result.exit_code, 0);
    assert!(clear_result.stdout.contains("TEST_LOC_CLI_SK [缺失]"));
    assert!(clear_result.stdout.contains("TEST_LOC_CLI_KEY [已就绪]"));
    let env_after_clear = fs::read_to_string(&env_path).expect("read .env after clear");
    assert!(!env_after_clear.contains("TEST_LOC_CLI_SK="));

    let read_result = run_location_setup(
        &location_command(&[]),
        OutputFormat::Json,
        Some(&config_path),
    );
    assert_eq!(read_result.exit_code, 0);
    let read_json: serde_json::Value = serde_json::from_str(&read_result.stdout).expect("json");
    assert_eq!(read_json["location"]["tencentSecretKeyConfigured"], false);
}

#[test]
fn resolve_credentials_applies_pending_env_changes_over_env_file() {
    let temp = axon_test_support::test_temp_dir();
    let env_path = temp.path().join(".env");
    fs::write(
        &env_path,
        "AXON_LOC_DRAFT_KEY=disk-key\nAXON_LOC_DRAFT_SK=disk-sk\n",
    )
    .expect("write .env");

    let location = axon_config::LocationConfig {
        tencent_api_key_env: "AXON_LOC_DRAFT_KEY".to_owned(),
        tencent_secret_key_env: "AXON_LOC_DRAFT_SK".to_owned(),
        ..Default::default()
    };

    let pending = vec![EnvKeyChange::Set(
        "AXON_LOC_DRAFT_SK".to_owned(),
        "draft-sk".to_owned(),
    )];
    let creds =
        resolve_location_credentials_for_test(&location, &env_path, &pending).expect("credentials");
    assert_eq!(creds.api_key, "disk-key");
    assert_eq!(creds.secret_key.as_deref(), Some("draft-sk"));

    let cleared = vec![EnvKeyChange::Clear("AXON_LOC_DRAFT_SK".to_owned())];
    let creds_cleared = resolve_location_credentials_for_test(&location, &env_path, &cleared)
        .expect("credentials without sk");
    assert_eq!(creds_cleared.api_key, "disk-key");
    assert_eq!(creds_cleared.secret_key, None);
}

#[test]
fn render_text_handles_disabled_signing_cleanly() {
    let temp = axon_test_support::test_temp_dir();
    let config_path = temp.path().join("config.toml");
    let cmd = location_command(&["--secret-key-env", "none"]);
    let res = run_location_setup(&cmd, OutputFormat::Json, Some(&config_path));
    assert_eq!(res.exit_code, 0);
    let read = run_location_setup(
        &location_command(&[]),
        OutputFormat::Text,
        Some(&config_path),
    );
    assert!(read.stdout.contains("未启用签名"));
    let _ = render_text;
}
