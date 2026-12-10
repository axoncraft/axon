//! `axon setup location` 实现：读写 `[location]` 段与相邻 `.env` 密钥（含腾讯签名 SK）。
//!
//! 安全红线：JSON 与文本报告均对凭据脱敏，只呈现环境变量名与配置状态，绝不回显明文。

use std::fs;
use std::path::Path;

use axon_config::setup::{EnvKeyChange, SETUP_SECRET_PRESENT, render_env_from, secret_status};
use axon_config::{
    AxonConfig, ConfigLoader, LOCATION_PROVIDER_AMAP, LOCATION_PROVIDER_TENCENT, LocationConfig,
    is_valid_env_var_name, to_toml_string,
};
use axon_display::display_path;
use axon_geolocation::GeocodeProvider;
use axon_geolocation::reverse_geocode::GeocodeCredentials;
use serde::Serialize;

use super::bootstrap::SetupTransaction;
use super::{env_path_for_config, format_error_result, resolved_setup_config_path};
use crate::location_service::{LocationTestResponse, run_reverse_geocode_test};
use crate::management_commands::json_result;
use crate::{LocationSetupCommand, OutputFormat};

fn validate_env_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("环境变量名不能为空".to_owned());
    }
    if !is_valid_env_var_name(trimmed) {
        return Err(format!(
            "环境变量名非法：{trimmed}（只能包含字母、数字与下划线且不能以数字开头）"
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_secret_value(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} 不能为空"));
    }
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return Err(format!("{label} 不能包含换行符"));
    }
    Ok(trimmed.to_owned())
}

/// 把 `axon setup location` 意图落到候选配置上，返回变更摘要与待写入 `.env` 的密钥变更。
pub(super) fn apply_location_mutation(
    config: &mut AxonConfig,
    command: &LocationSetupCommand,
) -> Result<(Vec<String>, Vec<EnvKeyChange>), String> {
    let mut changed = Vec::new();
    let mut env_changes = Vec::new();

    if command.reset {
        config.location = LocationConfig::default();
        changed.push("location.reset".to_owned());
    }
    if let Some(enabled) = command.enabled {
        config.location.enabled = enabled;
        changed.push(format!("location.enabled:{enabled}"));
    }
    if let Some(provider) = command.provider {
        let next = provider.as_config_value().to_owned();
        config.location.provider = next.clone();
        changed.push(format!("location.provider:{next}"));
    }
    if let Some(raw_env) = &command.api_key_env {
        let valid = validate_env_name(raw_env)?;
        match config.location.provider.trim() {
            LOCATION_PROVIDER_AMAP => {
                config.location.amap_api_key_env = valid.clone();
                changed.push(format!("location.amap_api_key_env:{valid}"));
            }
            _ => {
                config.location.tencent_api_key_env = valid.clone();
                changed.push(format!("location.tencent_api_key_env:{valid}"));
            }
        }
    }
    if let Some(raw_sk_env) = &command.secret_key_env {
        let trimmed = raw_sk_env.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            config.location.tencent_secret_key_env.clear();
            changed.push("location.tencent_secret_key_env.cleared".to_owned());
        } else {
            let valid = validate_env_name(trimmed)?;
            config.location.tencent_secret_key_env = valid.clone();
            changed.push(format!("location.tencent_secret_key_env:{valid}"));
        }
    }

    if let Some(secret) = &command.api_key {
        let value = validate_secret_value(secret, "API Key 密钥值")?;
        let env_name = config.location.active_api_key_env().to_owned();
        env_changes.push(EnvKeyChange::Set(env_name.clone(), value));
        changed.push(format!("location.api_key.set:{env_name}"));
    } else if command.clear_api_key {
        let env_name = config.location.active_api_key_env().to_owned();
        env_changes.push(EnvKeyChange::Clear(env_name.clone()));
        changed.push(format!("location.api_key.cleared:{env_name}"));
    }

    if let Some(secret) = &command.secret_key {
        let sk_env = config.location.tencent_secret_key_env.trim().to_owned();
        if sk_env.is_empty() {
            return Err(
                "腾讯签名密钥变量名当前为空（未启用签名），请先用 --secret-key-env 指定环境变量名"
                    .to_owned(),
            );
        }
        let value = validate_secret_value(secret, "签名密钥（SK）值")?;
        env_changes.push(EnvKeyChange::Set(sk_env.clone(), value));
        changed.push(format!("location.secret_key.set:{sk_env}"));
    } else if command.clear_secret_key {
        let sk_env = config.location.tencent_secret_key_env.trim().to_owned();
        if sk_env.is_empty() {
            return Err("腾讯签名密钥变量名当前为空，无需清除 SK".to_owned());
        }
        env_changes.push(EnvKeyChange::Clear(sk_env.clone()));
        changed.push(format!("location.secret_key.cleared:{sk_env}"));
    }

    config.validate().map_err(|error| {
        format!(
            "位置配置校验失败：{}",
            axon_config::voice::describe_voice_error(&error)
        )
    })?;
    Ok((changed, env_changes))
}

/// 读取进程环境 + 指定 `.env` + 内存暂存变更，合成用于测试的逆地理编码凭据（不污染全局凭据仓）。
pub(super) fn resolve_location_credentials_for_test(
    location: &LocationConfig,
    env_path: &Path,
    pending_env_changes: &[EnvKeyChange],
) -> Option<GeocodeCredentials> {
    let provider = GeocodeProvider::parse(location.provider.as_str())?;
    let api_key_env = location.active_api_key_env();
    let api_key = read_effective_secret(api_key_env, env_path, pending_env_changes)?;
    let secret_key = match provider {
        GeocodeProvider::Amap => None,
        GeocodeProvider::Tencent => {
            let sk_env = location.tencent_secret_key_env.trim();
            if sk_env.is_empty() {
                None
            } else {
                read_effective_secret(sk_env, env_path, pending_env_changes)
            }
        }
    };
    Some(GeocodeCredentials::new(api_key, secret_key.as_deref()))
}

fn read_effective_secret(
    key: &str,
    env_path: &Path,
    pending_env_changes: &[EnvKeyChange],
) -> Option<String> {
    if key.trim().is_empty() {
        return None;
    }
    for change in pending_env_changes.iter().rev() {
        match change {
            EnvKeyChange::Set(name, value) if name == key => {
                let trimmed = value.trim();
                return (!trimmed.is_empty()).then(|| trimmed.to_owned());
            }
            EnvKeyChange::Clear(name) if name == key => return None,
            _ => {}
        }
    }
    if let Ok(value) = std::env::var(key) {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    read_secret_from_env_file(env_path, key)
}

fn read_secret_from_env_file(env_path: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(env_path).ok()?;
    let mut found = None;
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let rest = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        let Some((name, raw_value)) = rest.split_once('=') else {
            continue;
        };
        if name.trim() == key {
            let value = strip_quotes(raw_value.trim());
            found = (!value.is_empty()).then(|| value.to_owned());
        }
    }
    found
}

fn strip_quotes(value: &str) -> &str {
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\x27' && bytes[bytes.len() - 1] == b'\x27'))
    {
        return value[1..value.len() - 1].trim();
    }
    value
}

/// 运行 `axon setup location`。
pub(super) fn run_location_setup(
    command: &LocationSetupCommand,
    parent_format: OutputFormat,
    config_path: Option<&Path>,
) -> crate::CliRunResult {
    let format = command.format.unwrap_or(parent_format);
    let path = match resolved_setup_config_path(config_path) {
        Ok(path) => path,
        Err(error) => return format_error_result(format, error, Vec::new()),
    };
    let env_path = env_path_for_config(&path);
    let loaded = match ConfigLoader::load_from_path(&path) {
        Ok(loaded) => loaded,
        Err(error) => return format_error_result(format, &format!("{error:?}"), Vec::new()),
    };

    let mut candidate = loaded.config.clone();
    let (changed, env_changes) = if command.has_mutation() {
        match apply_location_mutation(&mut candidate, command) {
            Ok(outcome) => outcome,
            Err(error) => return format_error_result(format, &error, Vec::new()),
        }
    } else {
        (Vec::new(), Vec::new())
    };

    let config_changed = candidate != loaded.config;
    let raw_env = fs::read(&env_path).ok();
    let env_bytes_opt = render_env_from(raw_env.as_deref(), &env_changes);
    let env_changed = env_bytes_opt.is_some();

    if config_changed || env_changed {
        let cfg_bytes_opt = if config_changed {
            match to_toml_string(&candidate) {
                Ok(text) => Some(text.into_bytes()),
                Err(error) => {
                    return format_error_result(format, &format!("{error:?}"), Vec::new());
                }
            }
        } else {
            None
        };
        let mut transaction = match SetupTransaction::begin(&path, &env_path) {
            Ok(transaction) => transaction,
            Err(error) => return format_error_result(format, &error, Vec::new()),
        };
        if let Err(error) = transaction.prepare(cfg_bytes_opt.as_deref(), env_bytes_opt.as_deref())
        {
            transaction.abort_prepare();
            return format_error_result(format, &error, Vec::new());
        }
        if let Err(error) = transaction.commit() {
            let states = transaction.rollback();
            return format_error_result(format, &error, states);
        }
    }

    let test = if command.test {
        let provider = GeocodeProvider::parse(candidate.location.provider.as_str())
            .unwrap_or(GeocodeProvider::Tencent);
        let credentials =
            resolve_location_credentials_for_test(&candidate.location, &env_path, &[]);
        Some(run_reverse_geocode_test(provider, credentials.as_ref()))
    } else {
        None
    };

    let exit_code = u8::from(test.as_ref().is_some_and(|item| !item.ok));
    let report = LocationSetupReport::new(
        &path,
        &env_path,
        &candidate.location,
        changed,
        config_changed,
        env_changed,
        test,
    );
    match format {
        OutputFormat::Json => {
            let mut result = json_result(&report);
            result.exit_code = exit_code;
            result
        }
        OutputFormat::Text => crate::CliRunResult {
            exit_code,
            stdout: render_text(&report),
            stderr: String::new(),
        },
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RedactedLocationConfig {
    enabled: bool,
    provider: String,
    tencent_api_key_env: String,
    tencent_api_key_configured: bool,
    tencent_secret_key_env: String,
    tencent_secret_key_configured: bool,
    amap_api_key_env: String,
    amap_api_key_configured: bool,
}

impl RedactedLocationConfig {
    fn from_config(location: &LocationConfig, env_path: &Path) -> Self {
        let tencent_sk_env = location.tencent_secret_key_env.trim();
        let tencent_sk_configured = !tencent_sk_env.is_empty()
            && secret_status(env_path, tencent_sk_env) == SETUP_SECRET_PRESENT;
        Self {
            enabled: location.enabled,
            provider: location.provider.clone(),
            tencent_api_key_env: location.tencent_api_key_env.clone(),
            tencent_api_key_configured: secret_status(env_path, &location.tencent_api_key_env)
                == SETUP_SECRET_PRESENT,
            tencent_secret_key_env: location.tencent_secret_key_env.clone(),
            tencent_secret_key_configured: tencent_sk_configured,
            amap_api_key_env: location.amap_api_key_env.clone(),
            amap_api_key_configured: secret_status(env_path, &location.amap_api_key_env)
                == SETUP_SECRET_PRESENT,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LocationSetupReport {
    status: &'static str,
    config_path: String,
    env_path: String,
    config_changed: bool,
    env_changed: bool,
    changed: Vec<String>,
    mode: &'static str,
    location: RedactedLocationConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    test: Option<LocationTestResponse>,
}

impl LocationSetupReport {
    fn new(
        path: &Path,
        env_path: &Path,
        location: &LocationConfig,
        changed: Vec<String>,
        config_changed: bool,
        env_changed: bool,
        test: Option<LocationTestResponse>,
    ) -> Self {
        Self {
            status: if test.as_ref().is_some_and(|item| !item.ok) {
                "error"
            } else {
                "ok"
            },
            config_path: display_path(path),
            env_path: display_path(env_path),
            config_changed,
            env_changed,
            changed,
            mode: "local",
            location: RedactedLocationConfig::from_config(location, env_path),
            test,
        }
    }
}

fn secret_tag(configured: bool) -> &'static str {
    if configured {
        "[已就绪]"
    } else {
        "[缺失]"
    }
}

fn render_text(report: &LocationSetupReport) -> String {
    let loc = &report.location;
    let mut text = String::from("Axon 位置配置\n");
    text.push_str(&format!(
        "  状态：{}\n",
        if loc.enabled {
            "已启用"
        } else {
            "已关闭"
        }
    ));
    text.push_str(&format!(
        "  服务商：{}\n",
        if loc.provider == LOCATION_PROVIDER_TENCENT {
            "tencent（腾讯位置服务）"
        } else {
            "amap（高德开放平台）"
        }
    ));
    text.push_str(&format!(
        "  腾讯 API Key：{} {}\n",
        loc.tencent_api_key_env,
        secret_tag(loc.tencent_api_key_configured)
    ));
    let sk_line = if loc.tencent_secret_key_env.trim().is_empty() {
        "未启用签名（环境变量名为空）".to_owned()
    } else {
        format!(
            "{} {}",
            loc.tencent_secret_key_env,
            secret_tag(loc.tencent_secret_key_configured)
        )
    };
    text.push_str(&format!("  腾讯签名 SK：{sk_line}\n"));
    text.push_str(&format!(
        "  高德 API Key：{} {}\n",
        loc.amap_api_key_env,
        secret_tag(loc.amap_api_key_configured)
    ));
    text.push_str(&format!("  配置：{}\n", report.config_path));
    text.push_str(&format!("  密钥：{}\n", report.env_path));
    if !report.changed.is_empty() {
        text.push_str(&format!("  变更：{}\n", report.changed.join("，")));
    }
    if let Some(test) = &report.test {
        text.push_str(&format!(
            "  测试：{}（{}ms）\n",
            test.message, test.latency_ms
        ));
        if let Some(address) = &test.address {
            text.push_str(&format!("  地址：{address}\n"));
        }
    }
    text
}

#[cfg(test)]
#[path = "location_tests.rs"]
mod tests;
