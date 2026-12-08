//! `axon setup voice` 实现：读写独立 `[voice]` 段与相邻 `.env` 密钥，复用 setup 受锁事务。
//!
//! 能力面与 LLM 供应商/模型配置对齐：聚焦火山引擎与阿里百炼两家语音供应商及名下
//! ASR / TTS 语音产品，支持新增、编辑、改名同步、启停、清除可选字段、写入/清除
//! `.env` 密钥、移除供应商（连带移除其名下产品）、移除单产品以及整段重置。
//!
//! 安全红线：JSON 与文本报告均对渠道凭据脱敏，只呈现环境变量名与配置状态，绝不回显明文。

use std::fs;
use std::path::Path;

use axon_config::setup::{EnvKeyChange, SETUP_SECRET_PRESENT, render_env_from, secret_status};
use axon_config::voice::{
    VOICE_ROLE_ASR, default_voice_api_key_env, default_voice_base_url, describe_voice_error,
};
use axon_config::{
    AxonConfig, ConfigLoader, VoiceChannelConfig, VoiceConfig, VoiceModelConfig, to_toml_string,
};
use axon_display::display_path;
use serde::Serialize;

use super::bootstrap::SetupTransaction;
use super::{env_path_for_config, format_error_result, resolved_setup_config_path};
use crate::management_commands::json_result;
use crate::{OutputFormat, VoiceSetupCommand};

/// 校验环境变量名：只允许字母、数字与下划线，且不以数字开头。
fn validate_env_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("环境变量名不能为空".to_owned());
    }
    let mut chars = trimmed.chars();
    let first_ok = chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_');
    if !first_ok || !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
        return Err(format!(
            "环境变量名非法：{trimmed}（只能包含字母、数字与下划线且不能以数字开头）"
        ));
    }
    Ok(trimmed)
}

/// 把参数意图落到候选配置上，返回变更摘要与待写入 `.env` 的密钥变更。
pub(super) fn apply_voice_mutation(
    config: &mut AxonConfig,
    command: &VoiceSetupCommand,
) -> Result<(Vec<String>, Vec<EnvKeyChange>), String> {
    let mut changed = Vec::new();
    let mut env_changes = Vec::new();

    if command.channel.is_none() && command.has_channel_field_mutation() {
        return Err("修改语音供应商参数时必须使用 --channel 指定供应商名称".to_owned());
    }
    if command.model.is_none() && command.has_model_field_mutation() {
        return Err("修改语音产品参数时必须使用 --model 指定产品名称".to_owned());
    }

    if command.reset {
        config.voice = VoiceConfig::default();
        changed.push("voice.reset".to_owned());
    }

    if let Some(raw_remove_channel) = &command.remove_channel {
        let name = raw_remove_channel.trim();
        let removed_models = config
            .voice
            .remove_channel_profile(name)
            .map_err(|error| format!("移除语音供应商失败：{}", describe_voice_error(&error)))?;
        changed.push(format!(
            "voice.channel.removed:{name} (连带移除 {removed_models} 条产品)"
        ));
    }

    if let Some(raw_remove_model) = &command.remove_model {
        let name = raw_remove_model.trim();
        config
            .voice
            .remove_model(name)
            .map_err(|error| format!("移除语音产品失败：{}", describe_voice_error(&error)))?;
        changed.push(format!("voice.model.removed:{name}"));
    }

    let mut effective_channel_name: Option<String> = None;
    if let Some(raw_channel_name) = &command.channel {
        let name = raw_channel_name.trim();
        if name.is_empty() {
            return Err("语音供应商名称不能为空".to_owned());
        }
        let (index, created_channel) = match config
            .voice
            .channels
            .iter()
            .position(|item| item.name == name)
        {
            Some(index) => (index, false),
            None => {
                config.voice.channels.push(VoiceChannelConfig {
                    name: name.to_owned(),
                    ..VoiceChannelConfig::default()
                });
                (config.voice.channels.len() - 1, true)
            }
        };

        let mut target_name = name.to_owned();
        if let Some(raw_new_name) = &command.rename_channel {
            let new_name = raw_new_name.trim();
            if new_name.is_empty() {
                return Err("新的语音供应商名称不能为空".to_owned());
            }
            if new_name != name
                && config
                    .voice
                    .channels
                    .iter()
                    .enumerate()
                    .any(|(at, item)| at != index && item.name == new_name)
            {
                return Err(format!("语音供应商名称重复：{new_name}"));
            }
            config.voice.channels[index].name = new_name.to_owned();
            for model in &mut config.voice.models {
                if model.channel == name {
                    model.channel = new_name.to_owned();
                }
            }
            target_name = new_name.to_owned();
            changed.push(format!("voice.channel.renamed:{name}->{new_name}"));
        }

        let channel = &mut config.voice.channels[index];
        if let Some(enabled) = command.channel_enabled {
            channel.enabled = enabled;
        }
        if let Some(protocol) = command.protocol {
            channel.protocol = protocol.as_config_value().to_owned();
        }
        if let Some(base_url) = &command.base_url {
            channel.base_url = base_url.trim().to_owned();
        } else if created_channel
            && channel.base_url.trim().is_empty()
            && let Some(default_url) = default_voice_base_url(&channel.protocol)
        {
            channel.base_url = default_url.to_owned();
        }
        if let Some(env) = &command.api_key_env {
            let trimmed = env.trim();
            if trimmed.is_empty() {
                channel.api_key_env = None;
            } else {
                let valid = validate_env_name(trimmed)?;
                channel.api_key_env = Some(valid.to_owned());
            }
        } else if created_channel
            && channel.api_key_env.is_none()
            && let Some(default_env) = default_voice_api_key_env(&channel.protocol)
        {
            channel.api_key_env = Some(default_env.to_owned());
        }
        if let Some(priority) = command.channel_priority {
            channel.priority = priority;
        }
        if let Some(weight) = command.channel_weight {
            channel.weight = weight.max(1);
        }

        if let Some(secret) = &command.api_key {
            let trimmed_secret = secret.trim();
            if trimmed_secret.is_empty() {
                return Err("API key 密钥值不能为空".to_owned());
            }
            channel.api_key = None;
            let env_name = resolve_channel_env_name(channel)?;
            env_changes.push(EnvKeyChange::Set(
                env_name.clone(),
                trimmed_secret.to_owned(),
            ));
            changed.push(format!("voice.secret.set:{env_name}"));
        } else if command.clear_api_key {
            channel.api_key = None;
            let env_name = resolve_channel_env_name(channel)?;
            env_changes.push(EnvKeyChange::Clear(env_name.clone()));
            changed.push(format!("voice.secret.cleared:{env_name}"));
        }

        effective_channel_name = Some(target_name.clone());
        changed.push(format!("voice.channel.{target_name}"));
    }

    if let Some(raw_model_name) = &command.model {
        let name = raw_model_name.trim();
        if name.is_empty() {
            return Err("语音产品名称不能为空".to_owned());
        }
        let existing_index = config
            .voice
            .models
            .iter()
            .position(|item| item.name == name);
        let (index, created_model) = match existing_index {
            Some(index) => (index, false),
            None => {
                let channel = effective_channel_name
                    .clone()
                    .or_else(|| config.voice.channels.first().map(|item| item.name.clone()))
                    .ok_or_else(|| "配置语音产品前必须先用 --channel 指定供应商".to_owned())?;
                config.voice.models.push(VoiceModelConfig {
                    name: name.to_owned(),
                    channel,
                    ..VoiceModelConfig::default()
                });
                (config.voice.models.len() - 1, true)
            }
        };
        let model = &mut config.voice.models[index];
        if let Some(channel_name) = &effective_channel_name {
            model.channel = channel_name.clone();
        }
        if let Some(id) = &command.id {
            model.id = id.trim().to_owned();
        } else if created_model && model.id.trim().is_empty() {
            model.id = name.to_owned();
        }
        if let Some(role) = command.role {
            model.role = role.as_config_value().to_owned();
        }
        if let Some(speaker) = &command.speaker {
            model.voice = speaker.trim().to_owned();
        }
        if let Some(rate) = command.rate {
            model.speech_rate = rate;
        }
        if model.role == VOICE_ROLE_ASR {
            model.voice.clear();
            model.speech_rate = 0;
        }
        if let Some(priority) = command.model_priority {
            model.priority = priority;
        }
        if let Some(weight) = command.model_weight {
            model.weight = weight.max(1);
        }
        if let Some(val) = &command.boosting_table_id {
            model.boosting_table_id = normalize_clearable_arg(val);
        }
        if let Some(val) = &command.correct_table_id {
            model.correct_table_id = normalize_clearable_arg(val);
        }
        if let Some(val) = &command.vocabulary_id {
            model.vocabulary_id = normalize_clearable_arg(val);
        }
        if let Some(raw_tags) = &command.tone_tags {
            let trimmed = raw_tags.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                model.tone_tags.clear();
            } else {
                model.tone_tags = axon_config::voice::split_tone_tags_input(raw_tags);
            }
        }
        changed.push(format!("voice.model.{name}"));
    }

    if let Some(raw_front_model) = &command.front_model {
        let trimmed = raw_front_model.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("none")
            || trimmed.eq_ignore_ascii_case("default")
        {
            config.voice.front_model = None;
            changed.push("voice.front_model.cleared".to_owned());
        } else {
            config.voice.front_model = Some(trimmed.to_owned());
            changed.push(format!("voice.front_model:{trimmed}"));
        }
    }
    if let Some(denoise) = command.uplink_denoise {
        config.voice.uplink_denoise = denoise;
        changed.push(format!("voice.uplink_denoise:{denoise}"));
    }
    if let Some(correction) = command.asr_correction {
        config.voice.asr_correction = correction;
        changed.push(format!("voice.asr_correction:{correction}"));
    }
    if let Some(silence) = command.end_silence_ms {
        config.voice.end_silence_ms = silence;
        changed.push(format!("voice.end_silence_ms:{silence}"));
    }
    if let Some(raw_hot_words) = &command.hot_words {
        let trimmed = raw_hot_words.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            config.voice.hot_words.clear();
            changed.push("voice.hot_words.cleared".to_owned());
        } else {
            config.voice.hot_words = raw_hot_words
                .split([',', '，', '、'])
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect();
            config.voice.hot_words = config.voice.normalized_hot_words();
            changed.push(format!("voice.hot_words:{}", config.voice.hot_words.len()));
        }
    }

    let protocols_by_channel: std::collections::BTreeMap<String, String> = config
        .voice
        .channels
        .iter()
        .map(|channel| (channel.name.clone(), channel.protocol.clone()))
        .collect();
    for model in &mut config.voice.models {
        let protocol = protocols_by_channel
            .get(&model.channel)
            .map(String::as_str)
            .unwrap_or_default();
        axon_config::voice::normalize_model_fields_for_protocol(protocol, model);
    }

    config
        .validate()
        .map_err(|error| format!("语音配置校验失败：{}", describe_voice_error(&error)))?;
    Ok((changed, env_changes))
}

fn normalize_clearable_arg(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn resolve_channel_env_name(channel: &mut VoiceChannelConfig) -> Result<String, String> {
    if let Some(existing) = channel
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Ok(validate_env_name(existing)?.to_owned());
    }
    if let Some(default_env) = default_voice_api_key_env(&channel.protocol) {
        channel.api_key_env = Some(default_env.to_owned());
        return Ok(default_env.to_owned());
    }
    Err("请同时用 --api-key-env 指定该语音供应商的密钥环境变量名".to_owned())
}

/// 运行 `axon setup voice`。
pub(super) fn run_voice_setup(
    command: &VoiceSetupCommand,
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
        match apply_voice_mutation(&mut candidate, command) {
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

    let report = VoiceSetupReport::new(
        &path,
        &env_path,
        &candidate,
        changed,
        config_changed,
        env_changed,
    );
    match format {
        OutputFormat::Json => json_result(&report),
        OutputFormat::Text => crate::CliRunResult {
            exit_code: 0,
            stdout: render_text(&report),
            stderr: String::new(),
        },
    }
}

/// 脱敏供应商视图：绝不包含明文 `api_key`。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RedactedVoiceChannel {
    name: String,
    enabled: bool,
    protocol: String,
    base_url: String,
    api_key_env: Option<String>,
    api_key_configured: bool,
    priority: i32,
    weight: u32,
}

/// 脱敏语音配置段：用于 JSON 与文本报告，守住密钥红线。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RedactedVoiceConfig {
    front_model: Option<String>,
    hot_words: Vec<String>,
    uplink_denoise: bool,
    asr_correction: bool,
    end_silence_ms: u32,
    channels: Vec<RedactedVoiceChannel>,
    models: Vec<VoiceModelConfig>,
}

impl RedactedVoiceConfig {
    fn from_config(voice: &VoiceConfig, env_path: &Path) -> Self {
        let channels = voice
            .channels
            .iter()
            .map(|channel| {
                let env_ready = channel
                    .api_key_env
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .is_some_and(|name| secret_status(env_path, name) == SETUP_SECRET_PRESENT);
                RedactedVoiceChannel {
                    name: channel.name.clone(),
                    enabled: channel.enabled,
                    protocol: channel.protocol.clone(),
                    base_url: channel.base_url.clone(),
                    api_key_env: channel.api_key_env.clone(),
                    api_key_configured: channel.api_key.is_some() || env_ready,
                    priority: channel.priority,
                    weight: channel.weight,
                }
            })
            .collect();
        Self {
            front_model: voice.normalized_front_model().map(str::to_owned),
            hot_words: voice.normalized_hot_words(),
            uplink_denoise: voice.uplink_denoise,
            asr_correction: voice.asr_correction,
            end_silence_ms: voice.end_silence_ms,
            channels,
            models: voice.models.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct VoiceSetupReport {
    status: &'static str,
    config_path: String,
    env_path: String,
    available: bool,
    channels: usize,
    models: usize,
    config_changed: bool,
    env_changed: bool,
    changed: Vec<String>,
    mode: &'static str,
    voice: RedactedVoiceConfig,
    next_commands: Vec<String>,
    summary: Vec<String>,
}

impl VoiceSetupReport {
    fn new(
        path: &Path,
        env_path: &Path,
        config: &AxonConfig,
        changed: Vec<String>,
        config_changed: bool,
        env_changed: bool,
    ) -> Self {
        let mut next_commands = Vec::new();
        if config.voice.models.is_empty() {
            next_commands.push(
                "axon setup voice --channel volcengine --protocol volcengine-ark-multimodal --api-key <密钥> --model doubao-tts --id seed-tts-2.0 --role tts --speaker <音色>"
                    .to_owned(),
            );
        }
        Self {
            status: "ok",
            config_path: display_path(path),
            env_path: display_path(env_path),
            available: config.voice.is_available(),
            channels: config.voice.channels.len(),
            models: config.voice.models.len(),
            config_changed,
            env_changed,
            changed,
            mode: "local",
            voice: RedactedVoiceConfig::from_config(&config.voice, env_path),
            next_commands,
            summary: vec![format!(
                "语音配置：供应商 {} 个，语音产品 {} 个",
                config.voice.channels.len(),
                config.voice.models.len()
            )],
        }
    }
}

fn render_text(report: &VoiceSetupReport) -> String {
    let mut text = String::from("Axon 语音配置\n");
    text.push_str(&format!(
        "  状态：{}\n",
        if report.available {
            "已配置"
        } else {
            "未配置"
        }
    ));
    text.push_str(&format!(
        "  前台模型：{}\n",
        report
            .voice
            .front_model
            .as_deref()
            .unwrap_or("自动回退默认模型")
    ));
    text.push_str(&format!(
        "  识别优化：智能纠错={}，本地二次降噪={}，判停窗口={}ms，热词={}条\n",
        if report.voice.asr_correction {
            "开启"
        } else {
            "关闭"
        },
        if report.voice.uplink_denoise {
            "开启"
        } else {
            "关闭"
        },
        report.voice.end_silence_ms,
        report.voice.hot_words.len()
    ));
    text.push_str(&format!(
        "  供应商：{} 个，语音产品：{} 个\n",
        report.channels, report.models
    ));
    text.push_str(&format!("  配置：{}\n", report.config_path));
    text.push_str(&format!("  密钥：{}\n", report.env_path));
    if !report.changed.is_empty() {
        text.push_str(&format!("  变更：{}\n", report.changed.join("，")));
    }
    if !report.voice.channels.is_empty() {
        text.push_str("\n语音供应商：\n");
        for channel in &report.voice.channels {
            let status = if channel.enabled { "启用" } else { "停用" };
            let key_label = match channel.api_key_env.as_deref() {
                Some(env) if channel.api_key_configured => format!("{env} [已就绪]"),
                Some(env) => format!("{env} [缺失]"),
                None if channel.api_key_configured => "已配置".to_owned(),
                None => "未设置".to_owned(),
            };
            text.push_str(&format!(
                "  - {} [{}] protocol={} priority={} weight={} key={} url={}\n",
                channel.name,
                status,
                channel.protocol,
                channel.priority,
                channel.weight,
                key_label,
                if channel.base_url.is_empty() {
                    "-"
                } else {
                    channel.base_url.as_str()
                }
            ));
        }
    }
    if !report.voice.models.is_empty() {
        text.push_str("\n语音产品：\n");
        for model in &report.voice.models {
            if model.role == VOICE_ROLE_ASR {
                text.push_str(&format!(
                    "  - {} [{}] channel={} id={} priority={} weight={}\n",
                    model.name,
                    model.role,
                    model.channel,
                    if model.id.is_empty() { "-" } else { &model.id },
                    model.priority,
                    model.weight
                ));
            } else {
                let tone_suffix = if model.tone_tags.is_empty() {
                    String::new()
                } else {
                    format!(" tone_tags={}", model.tone_tags.len())
                };
                text.push_str(&format!(
                    "  - {} [{}] channel={} id={} voice={} rate={} priority={} weight={}{}\n",
                    model.name,
                    model.role,
                    model.channel,
                    if model.id.is_empty() { "-" } else { &model.id },
                    if model.voice.is_empty() {
                        "-"
                    } else {
                        &model.voice
                    },
                    model.speech_rate,
                    model.priority,
                    model.weight,
                    tone_suffix
                ));
            }
        }
    }
    for command in &report.next_commands {
        text.push_str(&format!("\n  下一步：{command}\n"));
    }
    text
}

#[cfg(test)]
#[path = "voice_tests.rs"]
mod tests;
