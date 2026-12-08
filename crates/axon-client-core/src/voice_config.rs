//! 独立 `[voice]` 段的读写与档案级增删改 IPC。
//!
//! 形态完全对齐 `catalog.rs` 的供应商档案模式：一张语音供应商卡片等于一条渠道配置
//! 加上它名下的全部语音产品（ASR / TTS），保存时整卡一次经网关原子落盘，删除渠道时
//! 连带移除它名下产品，从结构上排除悬空引用。
//!
//! 安全边界：读写 DTO 与写入入参均不含 `api_key` 明文字段，密钥明文绝不穿越 IPC；
//! 既有直填明文在更新与改名时由后端按 `original_name` 原样保留，环境变量凭据状态
//! 通过网关 `/api/v1/secrets/status` 真实探测，不凭变量名非空假报已配置。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use axon_config::voice::{
    DEFAULT_ASR_END_SILENCE_MS, DEFAULT_VOICE_PROTOCOL, VOICE_CHANNEL_PROTOCOLS, VOICE_ROLES,
    describe_voice_error,
};
use axon_config::{ConfigLoader, VoiceChannelConfig, VoiceConfig, VoiceModelConfig};
use serde::{Deserialize, Serialize};

use crate::catalog::edit_config;
use crate::config::{ConfigReadResponse, ConfigWriteResponse};
use crate::config_gateway;

/// 语音渠道 DTO：统一双向流式 WebSocket，密钥只留变量名与真实配置状态，绝不含明文。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceChannelDto {
    /// 渠道名称，段内唯一。
    pub name: String,
    /// 是否参与语音路由。
    pub enabled: bool,
    /// 供应商协议（volcengine-ark-multimodal / dashscope）。
    pub protocol: String,
    /// WebSocket 接入地址。
    pub base_url: String,
    /// API Key 环境变量名；不携带明文。
    pub api_key_env: Option<String>,
    /// 该渠道是否已解析到真实密钥，仅用于展示。
    pub api_key_configured: bool,
    /// 渠道优先级。
    pub priority: i32,
    /// 同优先级权重。
    pub weight: u32,
}

/// 语音模型（产品）DTO。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceModelDto {
    /// 模型路由名称，段内唯一。
    pub name: String,
    /// 引用的渠道名称。
    pub channel: String,
    /// 上游语音产品 ID 或 Resource-Id。
    pub id: String,
    /// 语音能力角色：asr 或 tts。
    pub role: String,
    /// 音色标识；tts 必填，asr 留空。
    pub voice: String,
    /// 语速，范围 -50..=100（仅 tts 使用）。
    pub speech_rate: i32,
    /// 模型优先级，数值越大越优先。
    pub priority: i32,
    /// 同优先级模型的权重。
    pub weight: u32,
    /// 火山引擎云端热词表 ID（仅 asr 使用）。
    #[serde(default)]
    pub boosting_table_id: Option<String>,
    /// 火山引擎云端替换纠错表 ID（仅 asr 使用）。
    #[serde(default)]
    pub correct_table_id: Option<String>,
    /// 阿里百炼定制热词 ID（仅 asr 使用）。
    #[serde(default)]
    pub vocabulary_id: Option<String>,
    /// TTS 支持的语气标签清单（仅 tts 使用）。
    #[serde(default)]
    pub tone_tags: Vec<String>,
}

fn default_asr_correction() -> bool {
    true
}

fn default_asr_end_silence_ms() -> u32 {
    DEFAULT_ASR_END_SILENCE_MS
}

/// 整段语音配置 DTO：读取时附带权威候选清单，写回时忽略只读候选。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceConfigDto {
    /// 双脑前脑模型；留空表示自动回退至 `agent.default_model`。
    #[serde(default)]
    pub front_model: Option<String>,
    /// 用户自定义热词清单。
    #[serde(default)]
    pub hot_words: Vec<String>,
    /// 是否在服务端叠加本地神经降噪。
    #[serde(default)]
    pub uplink_denoise: bool,
    /// 是否启用轻量文本模型进行转写后处理纠错。
    #[serde(default = "default_asr_correction")]
    pub asr_correction: bool,
    /// 句末静音判停窗口（毫秒）。
    #[serde(default = "default_asr_end_silence_ms")]
    pub end_silence_ms: u32,
    /// 语音渠道目录。
    pub channels: Vec<VoiceChannelDto>,
    /// 语音模型目录。
    pub models: Vec<VoiceModelDto>,
    /// 支持的语音供应商协议候选值。
    #[serde(default)]
    pub protocols: Vec<String>,
    /// 支持的语音能力角色候选值（asr / tts）。
    #[serde(default)]
    pub roles: Vec<String>,
    /// 可用作语音前脑的启用非向量文本模型清单。
    #[serde(default)]
    pub text_models: Vec<String>,
    /// 当前配置的全局默认模型，用于在留空时向用户展示自动回退对象。
    #[serde(default)]
    pub default_model: String,
}

/// 语音渠道档案写入入参（不含明文密钥字段）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VoiceChannelInput {
    /// 渠道名称。
    pub name: String,
    /// 是否参与语音路由。
    pub enabled: bool,
    /// 供应商协议类型。
    pub protocol: String,
    /// WebSocket 接入地址。
    pub base_url: String,
    /// API Key 环境变量名。
    pub api_key_env: Option<String>,
    /// 渠道优先级。
    pub priority: i32,
    /// 渠道权重。
    pub weight: u32,
}

impl Default for VoiceChannelInput {
    fn default() -> Self {
        let base = VoiceChannelConfig::default();
        Self {
            name: base.name,
            enabled: base.enabled,
            protocol: base.protocol,
            base_url: base.base_url,
            api_key_env: base.api_key_env,
            priority: base.priority,
            weight: base.weight,
        }
    }
}

/// 语音模型写入入参。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VoiceModelInput {
    /// 模型路由名称，段内唯一。
    pub name: String,
    /// 上游语音产品 ID 或 Resource-Id。
    pub id: String,
    /// 语音能力角色：asr 或 tts。
    pub role: String,
    /// 音色标识；tts 必填。
    pub voice: String,
    /// 语速，范围 -50..=100。
    pub speech_rate: i32,
    /// 模型优先级。
    pub priority: i32,
    /// 模型权重。
    pub weight: u32,
    /// 火山引擎云端热词表 ID（仅 asr 使用）。
    pub boosting_table_id: Option<String>,
    /// 火山引擎云端替换纠错表 ID（仅 asr 使用）。
    pub correct_table_id: Option<String>,
    /// 阿里百炼定制热词 ID（仅 asr 使用）。
    pub vocabulary_id: Option<String>,
    /// TTS 支持的语气标签清单（仅 tts 使用）。
    pub tone_tags: Vec<String>,
}

impl Default for VoiceModelInput {
    fn default() -> Self {
        let base = VoiceModelConfig::default();
        Self {
            name: base.name,
            id: base.id,
            role: base.role,
            voice: base.voice,
            speech_rate: base.speech_rate,
            priority: base.priority,
            weight: base.weight,
            boosting_table_id: base.boosting_table_id,
            correct_table_id: base.correct_table_id,
            vocabulary_id: base.vocabulary_id,
            tone_tags: base.tone_tags,
        }
    }
}

fn supported_ws_url(url: &str) -> bool {
    url.starts_with("ws://") || url.starts_with("wss://")
}

fn enabled_text_models(config: &axon_config::AxonConfig) -> Vec<String> {
    let mut names = Vec::new();
    for model in config
        .models
        .iter()
        .filter(|model| config.model_is_enabled(model) && !model.supports_embedding)
    {
        let label = if model.name.trim().is_empty() {
            model.id.trim()
        } else {
            model.name.trim()
        };
        if !label.is_empty() && !names.iter().any(|existing| existing == label) {
            names.push(label.to_owned());
        }
    }
    names
}

fn to_dto_with_catalog(
    full: &axon_config::AxonConfig,
    probe_secret: impl Fn(&str) -> bool,
) -> VoiceConfigDto {
    let mut dto = to_dto_with_probe(&full.voice, probe_secret);
    dto.text_models = enabled_text_models(full);
    dto.default_model = full.agent.default_model.trim().to_owned();
    dto
}

fn to_dto_with_probe(config: &VoiceConfig, probe_secret: impl Fn(&str) -> bool) -> VoiceConfigDto {
    let unique_envs: BTreeSet<&str> = config
        .channels
        .iter()
        .filter_map(|channel| channel.api_key_env.as_deref().map(str::trim))
        .filter(|name| !name.is_empty())
        .collect();
    let probed: BTreeMap<&str, bool> = unique_envs
        .into_iter()
        .map(|name| (name, probe_secret(name)))
        .collect();

    VoiceConfigDto {
        front_model: config.normalized_front_model().map(str::to_owned),
        hot_words: config.normalized_hot_words(),
        uplink_denoise: config.uplink_denoise,
        asr_correction: config.asr_correction,
        end_silence_ms: config.end_silence_ms,
        channels: config
            .channels
            .iter()
            .map(|channel| {
                let env_configured = channel
                    .api_key_env
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|name| probed.get(name).copied().unwrap_or(false));
                VoiceChannelDto {
                    name: channel.name.clone(),
                    enabled: channel.enabled,
                    protocol: channel.protocol.clone(),
                    base_url: channel.base_url.clone(),
                    api_key_env: channel.api_key_env.clone(),
                    api_key_configured: channel.api_key.is_some() || env_configured,
                    priority: channel.priority,
                    weight: channel.weight,
                }
            })
            .collect(),
        models: config
            .models
            .iter()
            .map(|model| VoiceModelDto {
                name: model.name.clone(),
                channel: model.channel.clone(),
                id: model.id.clone(),
                role: model.role.clone(),
                voice: model.voice.clone(),
                speech_rate: model.speech_rate,
                priority: model.priority,
                weight: model.weight,
                boosting_table_id: model.boosting_table_id.clone(),
                correct_table_id: model.correct_table_id.clone(),
                vocabulary_id: model.vocabulary_id.clone(),
                tone_tags: if model.role == axon_config::voice::VOICE_ROLE_TTS {
                    axon_config::voice::normalize_tone_tags(&model.tone_tags)
                } else {
                    Vec::new()
                },
            })
            .collect(),
        protocols: VOICE_CHANNEL_PROTOCOLS
            .iter()
            .map(|item| (*item).to_owned())
            .collect(),
        roles: VOICE_ROLES.iter().map(|item| (*item).to_owned()).collect(),
        text_models: Vec::new(),
        default_model: String::new(),
    }
}

fn normalize_optional_field(raw: Option<String>) -> Option<String> {
    raw.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn from_dto(input: VoiceConfigDto, keys: &BTreeMap<String, Option<String>>) -> VoiceConfig {
    let channels: Vec<VoiceChannelConfig> = input
        .channels
        .into_iter()
        .map(|channel| {
            let name = channel.name.trim().to_owned();
            VoiceChannelConfig {
                api_key: keys.get(&name).cloned().flatten(),
                name,
                enabled: channel.enabled,
                protocol: channel.protocol.trim().to_owned(),
                base_url: channel.base_url.trim().to_owned(),
                api_key_env: channel
                    .api_key_env
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty()),
                priority: channel.priority,
                weight: channel.weight.max(1),
            }
        })
        .collect();
    let protocols_by_channel: BTreeMap<&str, &str> = channels
        .iter()
        .map(|channel| (channel.name.as_str(), channel.protocol.as_str()))
        .collect();
    VoiceConfig {
        front_model: input
            .front_model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        hot_words: input
            .hot_words
            .into_iter()
            .map(|w| w.trim().to_owned())
            .filter(|w| !w.is_empty())
            .collect(),
        uplink_denoise: input.uplink_denoise,
        asr_correction: input.asr_correction,
        end_silence_ms: input.end_silence_ms,
        models: input
            .models
            .into_iter()
            .map(|model| {
                let channel_name = model.channel.trim().to_owned();
                let protocol = protocols_by_channel
                    .get(channel_name.as_str())
                    .copied()
                    .unwrap_or_default();
                let mut built = VoiceModelConfig {
                    name: model.name.trim().to_owned(),
                    channel: channel_name,
                    id: model.id.trim().to_owned(),
                    role: model.role.trim().to_owned(),
                    voice: model.voice.trim().to_owned(),
                    speech_rate: model.speech_rate,
                    priority: model.priority,
                    weight: model.weight.max(1),
                    boosting_table_id: normalize_optional_field(model.boosting_table_id),
                    correct_table_id: normalize_optional_field(model.correct_table_id),
                    vocabulary_id: normalize_optional_field(model.vocabulary_id),
                    tone_tags: model.tone_tags,
                };
                axon_config::voice::normalize_model_fields_for_protocol(protocol, &mut built);
                built
            })
            .collect(),
        channels,
    }
}

fn build_channel(input: &VoiceChannelInput) -> Result<VoiceChannelConfig, String> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err("语音供应商名称不能为空".to_owned());
    }
    let base_url = input.base_url.trim();
    if base_url.is_empty() {
        return Err("语音供应商 WebSocket 地址不能为空".to_owned());
    }
    if !supported_ws_url(base_url) {
        return Err("WebSocket 地址必须以 ws:// 或 wss:// 开头".to_owned());
    }
    let protocol = if input.protocol.trim().is_empty() {
        DEFAULT_VOICE_PROTOCOL
    } else {
        input.protocol.trim()
    };
    let api_key_env = input
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);

    Ok(VoiceChannelConfig {
        name: name.to_owned(),
        enabled: input.enabled,
        protocol: protocol.to_owned(),
        base_url: base_url.to_owned(),
        api_key_env,
        api_key: None,
        priority: input.priority,
        weight: input.weight.max(1),
    })
}

fn build_model(
    input: &VoiceModelInput,
    channel_name: &str,
    channel_protocol: &str,
) -> Result<VoiceModelConfig, String> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err("语音模型名称不能为空".to_owned());
    }
    let id = input.id.trim();
    if id.is_empty() {
        return Err(format!("语音模型 {name} 缺少产品 ID 或 Resource-Id"));
    }
    let role = input.role.trim();
    let is_asr = role == axon_config::voice::VOICE_ROLE_ASR;
    let (voice, speech_rate) = if is_asr {
        (String::new(), 0)
    } else {
        (input.voice.trim().to_owned(), input.speech_rate)
    };
    let mut built = VoiceModelConfig {
        name: name.to_owned(),
        channel: channel_name.to_owned(),
        id: id.to_owned(),
        role: role.to_owned(),
        voice,
        speech_rate,
        priority: input.priority,
        weight: input.weight.max(1),
        boosting_table_id: normalize_optional_field(input.boosting_table_id.clone()),
        correct_table_id: normalize_optional_field(input.correct_table_id.clone()),
        vocabulary_id: normalize_optional_field(input.vocabulary_id.clone()),
        tone_tags: input.tone_tags.clone(),
    };
    axon_config::voice::normalize_model_fields_for_protocol(channel_protocol, &mut built);
    Ok(built)
}

fn upsert_voice_profile_into(
    config: &mut axon_config::AxonConfig,
    input: VoiceChannelInput,
    models: Vec<VoiceModelInput>,
    original_name: Option<String>,
) -> Result<(), String> {
    let channel = build_channel(&input)?;
    let mut built_models = Vec::with_capacity(models.len());
    for entry in &models {
        built_models.push(build_model(entry, &channel.name, &channel.protocol)?);
    }
    config
        .voice
        .upsert_channel_profile(channel, built_models, original_name.as_deref())
        .map_err(|error| format!("保存语音供应商失败：{}", describe_voice_error(&error)))
}

fn remove_voice_profile_from(
    config: &mut axon_config::AxonConfig,
    name: &str,
) -> Result<(), String> {
    config
        .voice
        .remove_channel_profile(name)
        .map(|_| ())
        .map_err(|error| format!("移除语音供应商失败：{}", describe_voice_error(&error)))
}

/// 离线路径读取（用于单测与 `--self-check`）。
///
/// # Errors
///
/// 配置文件无法解析时返回错误。
pub fn voice_config_read_at(path: &Path) -> Result<VoiceConfigDto, String> {
    if let Some(parent) = path.parent() {
        let _ = axon_config::load_provider_credentials_from_env_file(&parent.join(".env"));
    }
    let loaded =
        ConfigLoader::load_from_path(path).map_err(|error| format!("加载配置失败：{error:?}"))?;
    Ok(to_dto_with_catalog(&loaded.config, |name| {
        axon_config::provider_credential(name).is_some()
    }))
}

/// 离线路径保存语音渠道档案（用于单测与 `--self-check`）。
///
/// # Errors
///
/// 配置加载、校验或原子写入失败时返回错误。
pub fn voice_channel_profile_upsert_at(
    path: &Path,
    input: VoiceChannelInput,
    models: Vec<VoiceModelInput>,
    original_name: Option<String>,
) -> Result<ConfigWriteResponse, String> {
    let mut loaded =
        ConfigLoader::load_from_path(path).map_err(|error| format!("加载配置失败：{error:?}"))?;
    upsert_voice_profile_into(&mut loaded.config, input, models, original_name)?;
    loaded
        .config
        .validate()
        .map_err(|error| format!("配置校验未通过：{error:?}"))?;
    ConfigLoader::save_to_path(path, &loaded.config)
        .map_err(|error| format!("原子写配置失败：{error:?}"))?;
    Ok(ConfigWriteResponse {
        written: true,
        message: "已保存".to_owned(),
        backup_created: true,
    })
}

/// 离线路径移除语音渠道档案（用于单测与 `--self-check`）。
///
/// # Errors
///
/// 渠道不存在、校验或原子写入失败时返回错误。
pub fn voice_channel_profile_remove_at(
    path: &Path,
    name: &str,
) -> Result<ConfigWriteResponse, String> {
    let mut loaded =
        ConfigLoader::load_from_path(path).map_err(|error| format!("加载配置失败：{error:?}"))?;
    remove_voice_profile_from(&mut loaded.config, name)?;
    loaded
        .config
        .validate()
        .map_err(|error| format!("配置校验未通过：{error:?}"))?;
    ConfigLoader::save_to_path(path, &loaded.config)
        .map_err(|error| format!("原子写配置失败：{error:?}"))?;
    Ok(ConfigWriteResponse {
        written: true,
        message: "已保存".to_owned(),
        backup_created: true,
    })
}

/// 读取脱敏后的整段语音配置（凭据状态经网关真实探测）。
///
/// # Errors
///
/// 网关不可达、回执结构不符或后台配置无法解析。
pub fn voice_config_read() -> Result<VoiceConfigDto, String> {
    let receipt = config_gateway::get_json(config_gateway::CONFIG_PATH)?;
    let read: ConfigReadResponse = config_gateway::decode(receipt)?;
    let loaded = ConfigLoader::load_from_str(&read.toml_content)
        .map_err(|error| format!("后台配置无法解析：{error:?}"))?;
    Ok(to_dto_with_catalog(&loaded.config, |name| {
        crate::secrets::secret_status_of(name.to_owned()).unwrap_or(false)
    }))
}

/// 整段替换语音配置并落盘，密钥明文按渠道名保留。
///
/// # Errors
///
/// 语音配置校验未通过、网关不可达或后台服务写入失败。
pub fn voice_config_apply(input: VoiceConfigDto) -> Result<ConfigWriteResponse, String> {
    edit_config(move |config| {
        let keys = config
            .voice
            .channels
            .iter()
            .map(|channel| (channel.name.clone(), channel.api_key.clone()))
            .collect();
        let next = from_dto(input, &keys);
        config.voice = next;
        config
            .validate()
            .map_err(|error| format!("语音配置校验未通过：{}", describe_voice_error(&error)))?;
        Ok(())
    })
}

/// 整体保存一个语音供应商档案（渠道参数 + 该渠道名下全部模型）。
///
/// # Errors
///
/// 入参不合法、名称冲突、网关不可达或后台服务拒绝落盘。
pub fn voice_channel_profile_upsert(
    input: VoiceChannelInput,
    models: Vec<VoiceModelInput>,
    original_name: Option<String>,
) -> Result<ConfigWriteResponse, String> {
    edit_config(move |config| upsert_voice_profile_into(config, input, models, original_name))
}

/// 移除一个语音供应商及其名下全部模型。
///
/// # Errors
///
/// 渠道不存在、网关不可达或后台服务拒绝落盘。
pub fn voice_channel_profile_remove(name: String) -> Result<ConfigWriteResponse, String> {
    edit_config(move |config| remove_voice_profile_from(config, &name))
}

#[cfg(test)]
#[path = "voice_config_tests.rs"]
mod tests;
