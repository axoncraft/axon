//! 独立 `[location]` 段：客户端与网关地理位置上下文的极简配置。
//!
//! 策略参数（三端缓存有效期、位移阈值、精度上限、HTTP 超时等）统一内置在底层
//! 运行时中，这里只保留总开关、服务商选择与对应 API Key 环境变量名。

use axon_domain::{AxonError, AxonResult};
use serde::{Deserialize, Serialize};

/// 逆地理编码服务商：高德开放平台。
pub const LOCATION_PROVIDER_AMAP: &str = "amap";
/// 逆地理编码服务商：腾讯位置服务。
pub const LOCATION_PROVIDER_TENCENT: &str = "tencent";
/// 支持的地理位置服务商候选清单。
pub const LOCATION_PROVIDERS: [&str; 2] = [LOCATION_PROVIDER_TENCENT, LOCATION_PROVIDER_AMAP];
/// 默认地理位置服务商。
pub const DEFAULT_LOCATION_PROVIDER: &str = LOCATION_PROVIDER_TENCENT;
/// 高德开放平台默认 API Key 环境变量名。
pub const DEFAULT_AMAP_API_KEY_ENV: &str = "AMAP_API_KEY";
/// 腾讯位置服务默认 API Key 环境变量名。
pub const DEFAULT_TENCENT_API_KEY_ENV: &str = "TENCENT_MAP_API_KEY";
/// 腾讯位置服务默认签名密钥（SK）环境变量名。
pub const DEFAULT_TENCENT_SECRET_KEY_ENV: &str = "TENCENT_MAP_SECRET_KEY";

/// 地理位置上下文配置（`[location]`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LocationConfig {
    /// 是否开启地理位置上下文；关闭时完全不采集、不传递也不解析位置。
    pub enabled: bool,
    /// 当前启用的逆地理编码厂商：`tencent` 或 `amap`。
    pub provider: String,
    /// 高德 API Key 环境变量名。
    pub amap_api_key_env: String,
    /// 腾讯位置服务 API Key 环境变量名。
    pub tencent_api_key_env: String,
    /// 腾讯位置服务签名密钥（SK）环境变量名；对应密钥为空时请求不附带签名。
    pub tencent_secret_key_env: String,
}

impl Default for LocationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: DEFAULT_LOCATION_PROVIDER.to_owned(),
            amap_api_key_env: DEFAULT_AMAP_API_KEY_ENV.to_owned(),
            tencent_api_key_env: DEFAULT_TENCENT_API_KEY_ENV.to_owned(),
            tencent_secret_key_env: DEFAULT_TENCENT_SECRET_KEY_ENV.to_owned(),
        }
    }
}

impl LocationConfig {
    /// 返回当前所选服务商对应的密钥环境变量名。
    #[must_use]
    pub fn active_api_key_env(&self) -> &str {
        match self.provider.trim() {
            LOCATION_PROVIDER_AMAP => self.amap_api_key_env.trim(),
            _ => self.tencent_api_key_env.trim(),
        }
    }

    /// 校验 `[location]` 配置段合法性。
    pub fn validate(&self) -> AxonResult<()> {
        let provider = self.provider.trim();
        if !LOCATION_PROVIDERS.contains(&provider) {
            return Err(AxonError::config_invalid(
                "location.provider 必须为 tencent 或 amap",
            ));
        }
        validate_env_var_name("location.amap_api_key_env", &self.amap_api_key_env, false)?;
        validate_env_var_name(
            "location.tencent_api_key_env",
            &self.tencent_api_key_env,
            false,
        )?;
        validate_env_var_name(
            "location.tencent_secret_key_env",
            &self.tencent_secret_key_env,
            true,
        )?;
        Ok(())
    }
}

/// 校验环境变量名：仅允许字母、数字与下划线，且不以数字开头（不含两端空白）。
#[must_use]
pub fn is_valid_env_var_name(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let valid_chars = trimmed
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    let starts_valid = trimmed
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_');
    valid_chars && starts_valid
}

fn validate_env_var_name(key: &str, raw: &str, allow_empty: bool) -> AxonResult<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        if allow_empty {
            return Ok(());
        }
        return Err(AxonError::config_invalid(format!("{key} 不能为空")));
    }
    if !is_valid_env_var_name(trimmed) {
        return Err(AxonError::config_invalid(format!(
            "{key} 必须是合法的环境变量名（不能直接填写密钥明文）"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_AMAP_API_KEY_ENV, DEFAULT_LOCATION_PROVIDER, DEFAULT_TENCENT_API_KEY_ENV,
        DEFAULT_TENCENT_SECRET_KEY_ENV, LOCATION_PROVIDER_AMAP, LocationConfig,
    };

    #[test]
    fn default_location_config_is_disabled_and_valid() {
        let cfg = LocationConfig::default();
        assert!(!cfg.enabled);
        assert_eq!(cfg.provider, DEFAULT_LOCATION_PROVIDER);
        assert_eq!(cfg.amap_api_key_env, DEFAULT_AMAP_API_KEY_ENV);
        assert_eq!(cfg.tencent_api_key_env, DEFAULT_TENCENT_API_KEY_ENV);
        assert_eq!(cfg.tencent_secret_key_env, DEFAULT_TENCENT_SECRET_KEY_ENV);
        assert_eq!(cfg.active_api_key_env(), DEFAULT_TENCENT_API_KEY_ENV);
        cfg.validate().expect("default config should be valid");
    }

    #[test]
    fn active_api_key_env_follows_selected_provider() {
        let cfg = LocationConfig {
            enabled: true,
            provider: LOCATION_PROVIDER_AMAP.to_owned(),
            ..LocationConfig::default()
        };
        assert_eq!(cfg.active_api_key_env(), DEFAULT_AMAP_API_KEY_ENV);
    }

    #[test]
    fn invalid_provider_and_plaintext_secret_env_are_rejected() {
        let bad_provider = LocationConfig {
            provider: "google".to_owned(),
            ..LocationConfig::default()
        };
        assert!(bad_provider.validate().is_err());

        let bad_env = LocationConfig {
            tencent_api_key_env: "ABCD-1234-SECRET".to_owned(),
            ..LocationConfig::default()
        };
        assert!(bad_env.validate().is_err());

        let bad_secret_env = LocationConfig {
            tencent_secret_key_env: "a b".to_owned(),
            ..LocationConfig::default()
        };
        assert!(bad_secret_env.validate().is_err());
    }

    #[test]
    fn empty_secret_env_means_unsigned_and_is_valid() {
        let cfg = LocationConfig {
            tencent_secret_key_env: String::new(),
            ..LocationConfig::default()
        };
        cfg.validate().expect("empty secret env disables signing");
    }
}
