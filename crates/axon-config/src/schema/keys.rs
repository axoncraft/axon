use std::fmt;

use axon_domain::{AxonError, AxonResult};
use serde::Serialize;

use crate::{AxonConfig, keys_specs::CONFIG_KEY_SPECS};

/// 配置值类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigValueKind {
    /// 布尔值。
    Bool,
    /// 无符号整数。
    Unsigned,
    /// 字符串。
    String,
    /// 字符串列表。
    StringList,
}

/// 配置键定义。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ConfigKeySpec {
    /// 点分配置键。
    pub key: &'static str,
    /// 值类型。
    pub kind: ConfigValueKind,
    /// 是否允许通过 `axon config set` 修改。
    pub editable: bool,
    /// 中文说明。
    pub description: &'static str,
    /// setup 模块名。
    pub setup_module: &'static str,
    /// setup 默认值说明。
    pub default_value: &'static str,
    /// 可选值说明；开放字符串使用空切片。
    pub options: &'static [&'static str],
    /// 联动说明。
    pub depends_on: &'static [&'static str],
}

/// 配置值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ConfigValue {
    /// 布尔值。
    Bool(bool),
    /// 无符号整数。
    Unsigned(u64),
    /// 字符串。
    String(String),
    /// 字符串列表。
    StringList(Vec<String>),
}

impl fmt::Display for ConfigValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(value) => write!(formatter, "{value}"),
            Self::Unsigned(value) => write!(formatter, "{value}"),
            Self::String(value) => write!(formatter, "{value}"),
            Self::StringList(values) => write!(formatter, "{}", values.join(",")),
        }
    }
}

/// 返回所有配置键定义。
#[must_use]
pub fn config_key_specs() -> &'static [ConfigKeySpec] {
    CONFIG_KEY_SPECS
}

/// 读取点分配置值。
#[must_use]
pub fn get_config_value(config: &AxonConfig, key: &str) -> Option<ConfigValue> {
    get_non_terminal_config_value(config, key)
}

fn get_non_terminal_config_value(config: &AxonConfig, key: &str) -> Option<ConfigValue> {
    match key {
        "agent.default_model" => Some(ConfigValue::String(config.agent.default_model.clone())),
        "agent.fast_model" => Some(ConfigValue::String(config.agent.fast_model.clone())),
        "agent.reasoning_effort" => {
            Some(ConfigValue::String(config.agent.reasoning_effort.clone()))
        }
        "agent.log_level" => Some(ConfigValue::String(config.agent.log_level.clone())),
        "agent.max_subagent_threads" => Some(ConfigValue::Unsigned(
            u64::try_from(config.agent.max_subagent_threads).unwrap_or(u64::MAX),
        )),
        "agent.max_subagent_active_turns" => Some(ConfigValue::Unsigned(
            u64::try_from(config.agent.max_subagent_active_turns).unwrap_or(u64::MAX),
        )),
        "agent.primary_turn_max_concurrency" => Some(ConfigValue::Unsigned(
            u64::try_from(config.agent.primary_turn_max_concurrency).unwrap_or(u64::MAX),
        )),
        "agent.post_turn_compact_threshold_percent" => Some(ConfigValue::Unsigned(u64::from(
            config
                .agent
                .post_turn_compact_threshold_percent
                .unwrap_or(0),
        ))),
        "channel_balancer.failure_threshold" => Some(ConfigValue::Unsigned(u64::from(
            config.channel_balancer.failure_threshold,
        ))),
        "channel_balancer.cooldown_ms" => {
            Some(ConfigValue::Unsigned(config.channel_balancer.cooldown_ms))
        }
        "channel_balancer.affinity_ttl_ms" => Some(ConfigValue::Unsigned(
            config.channel_balancer.affinity_ttl_ms,
        )),
        "memory.embedding.enabled" => Some(ConfigValue::Bool(config.memory.embedding.enabled)),
        "memory.embedding.model" => {
            Some(ConfigValue::String(config.memory.embedding.model.clone()))
        }
        "memory.embedding.dimension" => Some(ConfigValue::Unsigned(
            u64::try_from(config.memory.embedding.dimension).unwrap_or(u64::MAX),
        )),
        "remote.gateway.http_bind"
        | "remote.tunnel.enabled"
        | "remote.tunnel.relay_urls"
        | "remote.push.enabled"
        | "remote.push.relay_url"
        | "remote.push.default_privacy_mode" => get_remote_config_value(config, key),
        "voice.front_model" => Some(ConfigValue::String(
            config.voice.front_model.clone().unwrap_or_default(),
        )),
        "location.enabled" => Some(ConfigValue::Bool(config.location.enabled)),
        "location.provider" => Some(ConfigValue::String(config.location.provider.clone())),
        "location.amap_api_key_env" => Some(ConfigValue::String(
            config.location.amap_api_key_env.clone(),
        )),
        "location.tencent_api_key_env" => Some(ConfigValue::String(
            config.location.tencent_api_key_env.clone(),
        )),
        "location.tencent_secret_key_env" => Some(ConfigValue::String(
            config.location.tencent_secret_key_env.clone(),
        )),
        _ => None,
    }
}

fn get_remote_config_value(config: &AxonConfig, key: &str) -> Option<ConfigValue> {
    match key {
        "remote.gateway.http_bind" => {
            Some(ConfigValue::String(config.remote.gateway.http_bind.clone()))
        }
        "remote.tunnel.enabled" => Some(ConfigValue::Bool(config.remote.tunnel.enabled)),
        "remote.tunnel.relay_urls" => {
            Some(ConfigValue::String(config.remote.tunnel.relay_urls.clone()))
        }
        "remote.push.enabled" => Some(ConfigValue::Bool(config.remote.push.enabled)),
        "remote.push.relay_url" => Some(ConfigValue::String(config.remote.push.relay_url.clone())),
        "remote.push.default_privacy_mode" => Some(ConfigValue::String(
            config.remote.push.default_privacy_mode.clone(),
        )),
        _ => None,
    }
}

/// 设置点分配置值。
pub fn set_config_value(
    config: &mut AxonConfig,
    key: &str,
    raw_value: &str,
) -> AxonResult<ConfigValue> {
    ensure_editable_key(key)?;
    let mut candidate = config.clone();
    set_core_config_value(&mut candidate, key, raw_value)?;
    candidate.validate()?;
    let value = get_config_value(&candidate, key).ok_or(AxonError::config_invalid("未知配置键"))?;
    *config = candidate;
    Ok(value)
}

fn set_core_config_value(config: &mut AxonConfig, key: &str, raw_value: &str) -> AxonResult<()> {
    match key {
        "agent.default_model" => {
            config.agent.default_model = parse_string(raw_value)?;
        }
        "agent.fast_model" => {
            config.agent.fast_model = parse_string(raw_value)?;
        }
        "agent.reasoning_effort" => {
            config.agent.reasoning_effort = parse_string(raw_value)?;
        }
        "agent.log_level" => {
            config.agent.log_level = parse_log_level(raw_value)?;
        }
        "agent.max_subagent_threads" => {
            config.agent.max_subagent_threads = parse_usize(raw_value)?;
        }
        "agent.max_subagent_active_turns" => {
            config.agent.max_subagent_active_turns = parse_usize(raw_value)?;
        }
        "agent.primary_turn_max_concurrency" => {
            config.agent.primary_turn_max_concurrency = parse_usize(raw_value)?;
        }
        "agent.post_turn_compact_threshold_percent" => {
            let percent = parse_u32(raw_value)?;
            if percent > 100 {
                return Err(AxonError::config_invalid(
                    "turn 收口压缩阈值必须在 0-100 之间",
                ));
            }
            // 0 与「未配置」同义：都表示关闭，避免 UI 里出现两个等价的关闭态。
            config.agent.post_turn_compact_threshold_percent =
                (percent > 0).then(|| u8::try_from(percent).unwrap_or(0));
        }
        "channel_balancer.failure_threshold" => {
            config.channel_balancer.failure_threshold = parse_u32(raw_value)?;
        }
        "channel_balancer.cooldown_ms" => {
            config.channel_balancer.cooldown_ms = parse_u64(raw_value)?;
        }
        "channel_balancer.affinity_ttl_ms" => {
            config.channel_balancer.affinity_ttl_ms = parse_u64(raw_value)?;
        }
        "memory.embedding.enabled" => {
            config.memory.embedding.enabled = parse_bool(raw_value)?;
        }
        "memory.embedding.model" => {
            config.memory.embedding.model = parse_string(raw_value)?;
        }
        "memory.embedding.dimension" => {
            config.memory.embedding.dimension = parse_usize(raw_value)?;
        }
        "voice.front_model" => {
            let trimmed = raw_value.trim();
            config.voice.front_model = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        "location.enabled" => {
            config.location.enabled = parse_bool(raw_value)?;
        }
        "location.provider" => {
            config.location.provider = parse_string(raw_value)?;
        }
        "location.amap_api_key_env" => {
            config.location.amap_api_key_env = parse_string(raw_value)?;
        }
        "location.tencent_api_key_env" => {
            config.location.tencent_api_key_env = parse_string(raw_value)?;
        }
        "location.tencent_secret_key_env" => {
            config.location.tencent_secret_key_env = raw_value.trim().to_owned();
        }
        key if key.starts_with("remote.") => set_remote_config_value(config, key, raw_value)?,
        _ => return Err(AxonError::config_invalid("未知配置键")),
    }
    Ok(())
}

fn set_remote_config_value(config: &mut AxonConfig, key: &str, raw_value: &str) -> AxonResult<()> {
    match key {
        "remote.gateway.http_bind" => {
            config.remote.gateway.http_bind = parse_string(raw_value)?;
        }
        "remote.tunnel.enabled" => {
            config.remote.tunnel.enabled = parse_bool(raw_value)?;
        }
        "remote.tunnel.relay_urls" => {
            config.remote.tunnel.relay_urls = raw_value.trim().to_owned();
        }
        "remote.push.enabled" => {
            config.remote.push.enabled = parse_bool(raw_value)?;
        }
        "remote.push.relay_url" => {
            config.remote.push.relay_url = raw_value.trim().to_owned();
        }
        "remote.push.default_privacy_mode" => {
            config.remote.push.default_privacy_mode = parse_string(raw_value)?;
        }
        _ => return Err(AxonError::config_invalid("未知配置键")),
    }
    Ok(())
}

fn ensure_editable_key(key: &str) -> AxonResult<()> {
    match config_key_specs().iter().find(|spec| spec.key == key) {
        Some(spec) if spec.editable => Ok(()),
        Some(_) => Err(AxonError::config_invalid("配置键不可通过 CLI 修改")),
        None => Err(AxonError::config_invalid("未知配置键")),
    }
}

fn parse_string(raw_value: &str) -> AxonResult<String> {
    let value = raw_value.trim().to_owned();
    if value.is_empty() {
        Err(AxonError::config_invalid("配置值不能为空"))
    } else {
        Ok(value)
    }
}

fn parse_usize(raw_value: &str) -> AxonResult<usize> {
    raw_value
        .trim()
        .parse::<usize>()
        .map_err(|_| AxonError::config_invalid("无符号整数配置值无效"))
}

fn parse_u32(raw_value: &str) -> AxonResult<u32> {
    raw_value
        .trim()
        .parse::<u32>()
        .map_err(|_| AxonError::config_invalid("无符号整数配置值无效"))
}

fn parse_u64(raw_value: &str) -> AxonResult<u64> {
    raw_value
        .trim()
        .parse::<u64>()
        .map_err(|_| AxonError::config_invalid("无符号整数配置值无效"))
}

fn parse_log_level(raw_value: &str) -> AxonResult<String> {
    let value = raw_value.trim().to_ascii_lowercase();
    if value == crate::LOG_LEVEL_WARNING_ALIAS {
        Ok(crate::DEFAULT_AGENT_LOG_LEVEL.to_owned())
    } else if crate::LOG_LEVEL_VALUES.contains(&value.as_str()) {
        Ok(value)
    } else {
        Err(AxonError::config_invalid(
            "日志级别必须为 trace、debug、info、warn 或 error（兼容 warning）",
        ))
    }
}

fn parse_bool(raw_value: &str) -> AxonResult<bool> {
    match raw_value.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(AxonError::config_invalid("布尔配置值必须为 true 或 false")),
    }
}
