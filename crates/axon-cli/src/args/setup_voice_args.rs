//! `axon setup voice` 参数定义。

use super::{Args, OutputFormat, ValueEnum};
use axon_config::voice::{VOICE_ROLE_ASR, VOICE_ROLE_TTS};
use axon_config::{PROVIDER_PROTOCOL_DASHSCOPE, PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL};

/// `axon setup voice` 支持的语音供应商协议（一期：火山引擎与阿里百炼）。
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum VoiceProviderProtocolArg {
    /// 火山引擎（豆包流式 ASR / TTS）。
    #[value(name = "volcengine-ark-multimodal")]
    VolcengineArkMultimodal,
    /// 阿里百炼（Qwen / CosyVoice / Paraformer 语音服务）。
    #[value(name = "dashscope")]
    Dashscope,
}

impl VoiceProviderProtocolArg {
    pub(crate) const fn as_config_value(self) -> &'static str {
        match self {
            Self::VolcengineArkMultimodal => PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL,
            Self::Dashscope => PROVIDER_PROTOCOL_DASHSCOPE,
        }
    }
}

/// `axon setup voice` 语音产品能力角色取值（仅 ASR / TTS）。
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum VoiceRoleArg {
    /// 语音识别（ASR）。
    Asr,
    /// 语音合成（TTS）。
    Tts,
}

impl VoiceRoleArg {
    pub(crate) const fn as_config_value(self) -> &'static str {
        match self {
            Self::Asr => VOICE_ROLE_ASR,
            Self::Tts => VOICE_ROLE_TTS,
        }
    }
}

/// `axon setup voice` 参数，可读写独立 `[voice]` 段与相邻 `.env` 密钥。
#[derive(Debug, Clone, Default, Args, PartialEq, Eq)]
pub struct VoiceSetupCommand {
    /// 输出格式；省略时继承上层 setup 设置。
    #[arg(long, value_enum)]
    pub format: Option<OutputFormat>,
    /// 语音供应商标识名称；新增或编辑供应商参数时必须指定。
    #[arg(long)]
    pub channel: Option<String>,
    /// 将 `--channel` 指定的语音供应商重命名为新名称，并同步名下语音产品归属。
    #[arg(long)]
    pub rename_channel: Option<String>,
    /// 启用或停用指定语音供应商（true / false）。
    #[arg(long)]
    pub channel_enabled: Option<bool>,
    /// 供应商协议（volcengine-ark-multimodal 或 dashscope）。
    #[arg(long, value_enum)]
    pub protocol: Option<VoiceProviderProtocolArg>,
    /// 供应商双向流式 WebSocket 地址；新建省略时按协议自动填入默认地址。
    #[arg(long)]
    pub base_url: Option<String>,
    /// API Key 环境变量名；新建省略时按协议自动填入 ARK_KEY 或 DASHSCOPE_API_KEY。
    #[arg(long)]
    pub api_key_env: Option<String>,
    /// 写入相邻 `.env` 的供应商 API Key 密钥。
    #[arg(long)]
    pub api_key: Option<String>,
    /// 从相邻 `.env` 清除该供应商对应的 API Key 密钥。
    #[arg(long, conflicts_with = "api_key")]
    pub clear_api_key: bool,
    /// 供应商调度优先级（高级选项），数值越大越优先。
    #[arg(long)]
    pub channel_priority: Option<i32>,
    /// 供应商调度权重（高级选项），同优先级内权重越大越优先（至少为 1）。
    #[arg(long)]
    pub channel_weight: Option<u32>,
    /// 移除指定语音供应商及其名下全部语音产品。
    #[arg(long)]
    pub remove_channel: Option<String>,
    /// 语音产品路由名称；新增或编辑产品参数时必须指定。
    #[arg(long)]
    pub model: Option<String>,
    /// 上游语音产品 ID 或 Resource-Id；新建省略时默认与 `--model` 相同。
    #[arg(long)]
    pub id: Option<String>,
    /// 语音产品能力类型：asr（识别）或 tts（合成）。
    #[arg(long, value_enum)]
    pub role: Option<VoiceRoleArg>,
    /// 音色标识；tts 角色必填。
    #[arg(long)]
    pub speaker: Option<String>,
    /// 语速，范围 -50..=100（仅 tts 使用）。
    #[arg(long)]
    pub rate: Option<i32>,
    /// 产品调度优先级（高级选项），数值越大越优先。
    #[arg(long)]
    pub model_priority: Option<i32>,
    /// 产品调度权重（高级选项），同优先级内权重越大越优先（至少为 1）。
    #[arg(long)]
    pub model_weight: Option<u32>,
    /// 火山引擎云端热词表 ID（仅 asr 使用，传 "none" 清空）。
    #[arg(long)]
    pub boosting_table_id: Option<String>,
    /// 火山引擎云端替换纠错表 ID（仅 asr 使用，传 "none" 清空）。
    #[arg(long)]
    pub correct_table_id: Option<String>,
    /// 阿里百炼定制热词 vocabulary_id（仅 asr 使用，传 "none" 清空）。
    #[arg(long)]
    pub vocabulary_id: Option<String>,
    /// TTS 支持的语气标签清单，逗号分隔（仅 tts 使用，传 "none" 或空串清空）。
    #[arg(long)]
    pub tone_tags: Option<String>,
    /// 移除指定语音产品。
    #[arg(long)]
    pub remove_model: Option<String>,
    /// 指定语音双脑前脑模型（引用 [[models]] 路由名；传 "none"/"default"/空串恢复自动回退默认模型）。
    #[arg(long)]
    pub front_model: Option<String>,
    /// 是否在服务端叠加本地神经降噪（true / false）。
    #[arg(long)]
    pub uplink_denoise: Option<bool>,
    /// 是否启用轻量文本模型做语音转写纠错（true / false）。
    #[arg(long)]
    pub asr_correction: Option<bool>,
    /// 云端 ASR 句末静音判停阈值（毫秒，范围 400..=3000）。
    #[arg(long)]
    pub end_silence_ms: Option<u32>,
    /// 用户自定义热词清单，逗号分隔（传 "none" 或空串清空）。
    #[arg(long)]
    pub hot_words: Option<String>,
    /// 重置整个 `[voice]` 段为默认值。
    #[arg(long)]
    pub reset: bool,
}

impl VoiceSetupCommand {
    /// 是否包含需要依赖 `--channel` 的供应商字段修改。
    #[must_use]
    pub fn has_channel_field_mutation(&self) -> bool {
        self.rename_channel.is_some()
            || self.channel_enabled.is_some()
            || self.protocol.is_some()
            || self.base_url.is_some()
            || self.api_key_env.is_some()
            || self.api_key.is_some()
            || self.clear_api_key
            || self.channel_priority.is_some()
            || self.channel_weight.is_some()
    }

    /// 是否包含需要依赖 `--model` 的产品字段修改。
    #[must_use]
    pub fn has_model_field_mutation(&self) -> bool {
        self.id.is_some()
            || self.role.is_some()
            || self.speaker.is_some()
            || self.rate.is_some()
            || self.model_priority.is_some()
            || self.model_weight.is_some()
            || self.boosting_table_id.is_some()
            || self.correct_table_id.is_some()
            || self.vocabulary_id.is_some()
            || self.tone_tags.is_some()
    }

    /// 是否带有任何写入意图。
    #[must_use]
    pub fn has_mutation(&self) -> bool {
        self.reset
            || self.channel.is_some()
            || self.remove_channel.is_some()
            || self.model.is_some()
            || self.remove_model.is_some()
            || self.front_model.is_some()
            || self.uplink_denoise.is_some()
            || self.asr_correction.is_some()
            || self.end_silence_ms.is_some()
            || self.hot_words.is_some()
            || self.has_channel_field_mutation()
            || self.has_model_field_mutation()
    }
}
