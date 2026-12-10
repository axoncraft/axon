//! `axon setup location` 参数定义。

use super::{Args, OutputFormat, ValueEnum};
use axon_config::{LOCATION_PROVIDER_AMAP, LOCATION_PROVIDER_TENCENT};

/// `axon setup location` 支持的地图逆地理编码服务商。
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum LocationProviderArg {
    /// 腾讯位置服务。
    Tencent,
    /// 高德开放平台。
    Amap,
}

impl LocationProviderArg {
    pub(crate) const fn as_config_value(self) -> &'static str {
        match self {
            Self::Tencent => LOCATION_PROVIDER_TENCENT,
            Self::Amap => LOCATION_PROVIDER_AMAP,
        }
    }
}

/// `axon setup location` 参数，可读写 `[location]` 段与相邻 `.env` 密钥（含腾讯 SK）。
#[derive(Debug, Clone, Default, Args, PartialEq, Eq)]
pub struct LocationSetupCommand {
    /// 输出格式；省略时继承上层 setup 设置。
    #[arg(long, value_enum)]
    pub format: Option<OutputFormat>,
    /// 开启或关闭地理位置上下文（true / false）。
    #[arg(long)]
    pub enabled: Option<bool>,
    /// 逆地理编码地图服务商（tencent 或 amap）。
    #[arg(long, value_enum)]
    pub provider: Option<LocationProviderArg>,
    /// 当前服务商 API Key 的环境变量名。
    #[arg(long)]
    pub api_key_env: Option<String>,
    /// 写入相邻 `.env` 的当前服务商 API Key 密钥。
    #[arg(long)]
    pub api_key: Option<String>,
    /// 从相邻 `.env` 清除当前服务商 API Key 密钥。
    #[arg(long, conflicts_with = "api_key")]
    pub clear_api_key: bool,
    /// 腾讯签名密钥（SK）环境变量名；传空串或 "none" 清空并关闭签名。
    #[arg(long)]
    pub secret_key_env: Option<String>,
    /// 写入相邻 `.env` 的腾讯签名密钥（SK）。
    #[arg(long)]
    pub secret_key: Option<String>,
    /// 从相邻 `.env` 清除腾讯签名密钥（SK）。
    #[arg(long, conflicts_with = "secret_key")]
    pub clear_secret_key: bool,
    /// 执行一次基准坐标逆地理编码连通性测试。
    #[arg(long)]
    pub test: bool,
    /// 重置 `[location]` 段为默认值。
    #[arg(long)]
    pub reset: bool,
}

impl LocationSetupCommand {
    /// 是否带有配置或 `.env` 密钥写入意图。
    #[must_use]
    pub fn has_mutation(&self) -> bool {
        self.reset
            || self.enabled.is_some()
            || self.provider.is_some()
            || self.api_key_env.is_some()
            || self.api_key.is_some()
            || self.clear_api_key
            || self.secret_key_env.is_some()
            || self.secret_key.is_some()
            || self.clear_secret_key
    }
}
