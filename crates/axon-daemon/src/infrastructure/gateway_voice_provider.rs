//! 云端语音提供方端口：火山引擎与阿里百炼双向流式 ASR / TTS 的唯一接入点。
//!
//! 识别与合成统一走双向流式 WebSocket 通道，由 `[voice]` 配置驱动并通过
//! [`VoiceRuntimeHandle`] 支持配置保存与密钥更新后热替换，无需重启 daemon。
//! 缺配置或凭据时如实留空并回报 `provider_unavailable`，不做隐式环境变量兜底。

use std::sync::{Arc, RwLock};

use super::gateway_voice_metrics::VoiceMetrics;
use super::gateway_voice_worker::BoxedTransport;
use super::voice_asr_dashscope::{DashscopeAsrConfig, DashscopeAsrTransport};
use super::voice_asr_volc::{VolcAsrConfig, VolcAsrTransport};
use super::voice_duplex_transport::DuplexVoiceTransport;
use super::voice_tts_dashscope::DashscopeTtsConfig;
use super::voice_tts_stream::TtsStreamHandle;
use super::voice_tts_volc::VolcTtsConfig;

/// 一次会话的提供方通道：传输、预热请求的族与模型标识。
pub(super) struct ProviderSession {
    /// 与提供方之间的帧传输。
    pub(super) transport: BoxedTransport,
    /// 预热请求的模型族（`asr`）。
    pub(super) family: &'static str,
    /// 预热请求的模型标识，由提供方配置给出。
    pub(super) model: String,
}

/// 双向流式语音识别提供方配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceAsrConfig {
    /// 火山引擎 Agent Plan 双向流式识别（`bigmodel_async`）。
    Volc(VolcAsrConfig),
    /// 阿里百炼实时双向流式识别（`run-task` / `finish-task`）。
    Dashscope(DashscopeAsrConfig),
}

impl VoiceAsrConfig {
    /// 上报给运行态与 `ready` 帧的模型标识。
    #[must_use]
    pub fn model(&self) -> &str {
        match self {
            Self::Volc(cfg) => &cfg.model,
            Self::Dashscope(cfg) => &cfg.model,
        }
    }

    /// 当前 ASR 配置的句末静音判停阈值（毫秒）。
    #[must_use]
    pub const fn end_silence_ms(&self) -> u32 {
        match self {
            Self::Volc(cfg) => cfg.end_window_ms,
            Self::Dashscope(cfg) => cfg.max_sentence_silence_ms,
        }
    }
}

/// 双向流式语音合成提供方配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceTtsConfig {
    /// 火山引擎 Agent Plan 双向流式合成（`BidirectionalTTS`）。
    Volc(VolcTtsConfig),
    /// 阿里百炼实时双向流式合成（`run-task` / `continue-task` / `finish-task`）。
    Dashscope(DashscopeTtsConfig),
}

impl VoiceTtsConfig {
    /// 当前合成条目的音色标识。
    #[must_use]
    pub fn speaker(&self) -> &str {
        match self {
            Self::Volc(cfg) => &cfg.speaker,
            Self::Dashscope(cfg) => &cfg.speaker,
        }
    }
}

/// 已就绪的 TTS 模型目录项：投影自 `[voice.models]`（`role = "tts"` 且凭据齐全）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceTtsCatalogEntry {
    /// 模型路由名称，对应 `[voice.models[].name]`。
    pub id: String,
    /// 展示名称。
    pub name: String,
    /// 配置项中直填的官方音色标识（`[voice.models[].voice]`）。
    pub speaker: String,
    /// 所属供应商协议（`volcengine-ark-multimodal` 或 `dashscope`）。
    pub provider: String,
    /// 该 TTS 产品配置的语气标签清单（留空则前脑不注入语气控制头）。
    pub tone_tags: Vec<String>,
    /// 实际合成连接参数。
    pub config: VoiceTtsConfig,
    /// 是否为当前排序第一的默认条目。
    pub is_default: bool,
}

/// 打开一次双工语音会话通道（识别上行 + 可选流式合成下行）。
///
/// # Errors
///
/// 缺少识别配置或握手失败时返回 `provider_unavailable`。
pub(super) fn open(
    runtime: &VoiceRuntime,
    tts_enabled: bool,
    metrics: Arc<VoiceMetrics>,
) -> Result<ProviderSession, &'static str> {
    let config = runtime.asr().ok_or("provider_unavailable")?;
    let asr: BoxedTransport = match config {
        VoiceAsrConfig::Volc(volc) => {
            Box::new(VolcAsrTransport::open(volc).map_err(|_| "provider_unavailable")?)
        }
        VoiceAsrConfig::Dashscope(dashscope) => {
            Box::new(DashscopeAsrTransport::open(dashscope).map_err(|_| "provider_unavailable")?)
        }
    };
    let tts = if tts_enabled {
        runtime.tts().cloned().map(TtsStreamHandle::spawn)
    } else {
        None
    };
    let transport: BoxedTransport = Box::new(DuplexVoiceTransport::with_uplink_denoise(
        asr,
        tts,
        metrics,
        runtime.uplink_denoise(),
    ));
    Ok(ProviderSession {
        transport,
        family: "asr",
        model: config.model().to_owned(),
    })
}

/// 语音运行参数快照：由 `[voice]` 配置段映射产生，支持经 [`VoiceRuntimeHandle`] 热替换。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceRuntime {
    tts_catalog: Vec<VoiceTtsCatalogEntry>,
    asr: Option<VoiceAsrConfig>,
    /// `SOUL.md` 路径：语音人格的唯一来源；为空时退回中性默认提示。
    soul_path: Option<std::path::PathBuf>,
    /// 是否在服务端叠加本地神经降噪（默认 `false`）。
    uplink_denoise: bool,
    /// 是否启用轻量文本模型进行语音转写后处理纠错（默认 `true`）。
    asr_correction: bool,
    /// 用户配置的领域热词清单。
    hot_words: Vec<String>,
}

impl Default for VoiceRuntime {
    fn default() -> Self {
        Self {
            tts_catalog: Vec::new(),
            asr: None,
            soul_path: None,
            uplink_denoise: false,
            asr_correction: true,
            hot_words: Vec::new(),
        }
    }
}

impl VoiceRuntime {
    /// 用已排序且凭据齐全的合成目录与识别配置装配。
    #[must_use]
    pub fn new(tts_catalog: Vec<VoiceTtsCatalogEntry>, asr: Option<VoiceAsrConfig>) -> Self {
        Self {
            tts_catalog,
            asr,
            ..Self::default()
        }
    }

    /// 绑定 `SOUL.md`：语音人格从这份文件抽茧。
    #[must_use]
    pub fn with_soul(mut self, soul_path: std::path::PathBuf) -> Self {
        self.soul_path = Some(soul_path);
        self
    }

    /// 配置识别增强参数：服务端二次降噪开关、轻量文本纠错开关及用户热词。
    #[must_use]
    pub fn with_recognition_options(
        mut self,
        uplink_denoise: bool,
        asr_correction: bool,
        hot_words: Vec<String>,
    ) -> Self {
        self.uplink_denoise = uplink_denoise;
        self.asr_correction = asr_correction;
        self.hot_words = hot_words;
        self
    }

    /// 是否在服务端叠加本地神经降噪。
    #[must_use]
    pub const fn uplink_denoise(&self) -> bool {
        self.uplink_denoise
    }

    /// 是否启用轻量文本模型做 ASR 定稿纠错。
    #[must_use]
    pub const fn asr_correction(&self) -> bool {
        self.asr_correction
    }

    /// 用户配置的领域热词清单。
    #[must_use]
    pub fn hot_words(&self) -> &[String] {
        &self.hot_words
    }

    /// 本次会话的语音人格：优先从 `SOUL.md` 抽茧，缺失时退回 `axon-prompts` 中性兜底提示。
    #[must_use]
    pub fn persona_instructions(&self) -> String {
        let Some(path) = self.soul_path.as_deref() else {
            return axon_prompts::render_voice_default_persona();
        };
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| axon_persona::SoulDocument::parse(&raw).ok())
            .map(|soul| axon_persona::render_voice_instructions(&soul.core))
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(axon_prompts::render_voice_default_persona)
    }

    /// 排序第一的默认合成渠道参数；未配置或缺少凭据时为 `None`。
    #[must_use]
    pub fn tts(&self) -> Option<&VoiceTtsConfig> {
        self.tts_catalog
            .iter()
            .find(|entry| entry.is_default)
            .or_else(|| self.tts_catalog.first())
            .map(|entry| &entry.config)
    }

    /// 当前全部可用的合成条目清单（已按渠道/模型优先级与权重排好序）。
    #[must_use]
    pub fn tts_catalog(&self) -> &[VoiceTtsCatalogEntry] {
        &self.tts_catalog
    }

    /// 默认合成模型路由名称；无可用合成配置时为 `None`。
    #[must_use]
    pub fn default_tts_id(&self) -> Option<&str> {
        self.tts_catalog
            .iter()
            .find(|entry| entry.is_default)
            .or_else(|| self.tts_catalog.first())
            .map(|entry| entry.id.as_str())
    }

    /// 默认合成模型直填的官方音色标识；无可用合成配置时为 `None`。
    #[must_use]
    pub fn default_voice(&self) -> Option<&str> {
        self.tts().map(VoiceTtsConfig::speaker)
    }

    /// 当前默认合成条目配置的语气标签清单；无可用合成配置或未配置时返回空切片。
    #[must_use]
    pub fn default_tone_tags(&self) -> &[String] {
        self.tts_catalog
            .iter()
            .find(|entry| entry.is_default)
            .or_else(|| self.tts_catalog.first())
            .map_or(&[], |entry| entry.tone_tags.as_slice())
    }

    /// 按可选模型路由名解析目标合成配置；为空时返回当前排序第一的默认条目。
    #[must_use]
    pub fn tts_for_model(&self, model: Option<&str>) -> TtsModelLookup<'_> {
        let Some(requested) = model.map(str::trim).filter(|id| !id.is_empty()) else {
            return match self.tts() {
                Some(config) => TtsModelLookup::Found(config),
                None => TtsModelLookup::Unavailable,
            };
        };
        match self.tts_catalog.iter().find(|entry| entry.id == requested) {
            Some(entry) => TtsModelLookup::Found(&entry.config),
            None => TtsModelLookup::Unknown,
        }
    }

    /// 识别渠道参数；未配置或缺少凭据时为 `None`。
    #[must_use]
    pub fn asr(&self) -> Option<&VoiceAsrConfig> {
        self.asr.as_ref()
    }

    /// 当前 ASR 的句末静音判停阈值（毫秒）；未配置识别时回落默认值 1100 ms。
    #[must_use]
    pub fn asr_end_silence_ms(&self) -> u32 {
        self.asr
            .as_ref()
            .map_or(1_100, VoiceAsrConfig::end_silence_ms)
    }
}

/// 合成模型查找结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TtsModelLookup<'a> {
    /// 命中已配置且凭据齐全的合成模型条目。
    Found(&'a VoiceTtsConfig),
    /// 未指定模型名且当前无任何可用合成配置。
    Unavailable,
    /// 指定了非空模型名，但在当前已配置的合成清单中不存在。
    Unknown,
}

/// 线程安全的语音运行态热更新句柄。
///
/// 每次请求通过 `snapshot()` 取走一份只读 `Arc<VoiceRuntime>`，写配置或密钥后通过
/// `replace()` 原子替换，无需重启 daemon 即可立即生效。
#[derive(Debug, Clone)]
pub struct VoiceRuntimeHandle {
    inner: Arc<RwLock<Arc<VoiceRuntime>>>,
}

impl Default for VoiceRuntimeHandle {
    fn default() -> Self {
        Self::new(VoiceRuntime::default())
    }
}

impl VoiceRuntimeHandle {
    /// 用初始语音运行态构造句柄。
    #[must_use]
    pub fn new(runtime: VoiceRuntime) -> Self {
        Self {
            inner: Arc::new(RwLock::new(Arc::new(runtime))),
        }
    }

    /// 获取当前只读运行态快照。
    #[must_use]
    pub fn snapshot(&self) -> Arc<VoiceRuntime> {
        Arc::clone(
            &self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// 原子替换为最新运行态快照。
    pub fn replace(&self, runtime: VoiceRuntime) {
        *self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(runtime);
    }
}

#[cfg(test)]
mod tests {
    use super::super::voice_asr_dashscope::DashscopeAsrConfig;
    use super::super::voice_asr_volc::VolcAsrConfig;
    use super::super::voice_tts_dashscope::DashscopeTtsConfig;
    use super::super::voice_tts_volc::VolcTtsConfig;
    use super::{
        TtsModelLookup, VoiceAsrConfig, VoiceRuntime, VoiceRuntimeHandle, VoiceTtsCatalogEntry,
        VoiceTtsConfig,
    };

    fn volc_entry(id: &str, speaker: &str, is_default: bool) -> VoiceTtsCatalogEntry {
        VoiceTtsCatalogEntry {
            id: id.to_owned(),
            name: id.to_owned(),
            speaker: speaker.to_owned(),
            provider: "volcengine-ark-multimodal".to_owned(),
            tone_tags: Vec::new(),
            config: VoiceTtsConfig::Volc(VolcTtsConfig {
                endpoint: "wss://example.invalid/tts".to_owned(),
                api_key: "key".to_owned(),
                resource_id: "seed-tts-2.0".to_owned(),
                speaker: speaker.to_owned(),
                speech_rate: 0,
            }),
            is_default,
        }
    }

    fn bailian_entry(id: &str, speaker: &str, is_default: bool) -> VoiceTtsCatalogEntry {
        VoiceTtsCatalogEntry {
            id: id.to_owned(),
            name: id.to_owned(),
            speaker: speaker.to_owned(),
            provider: "dashscope".to_owned(),
            tone_tags: Vec::new(),
            config: VoiceTtsConfig::Dashscope(DashscopeTtsConfig::new(
                "",
                "sk-bailian",
                "qwen-audio-3.1-tts-plus",
                speaker,
                0,
            )),
            is_default,
        }
    }

    #[test]
    fn missing_soul_falls_back_to_neutral_voice_instructions() {
        let runtime = VoiceRuntime::default();
        let text = runtime.persona_instructions();
        assert!(text.contains("不用 markdown"));
        assert!(!text.contains("知微"));
    }

    #[test]
    fn default_runtime_has_no_capabilities() {
        let runtime = VoiceRuntime::default();
        assert!(runtime.asr().is_none());
        assert!(runtime.tts().is_none());
        assert!(runtime.tts_catalog().is_empty());
        assert!(runtime.default_tts_id().is_none());
    }

    #[test]
    fn tts_model_resolution_supports_default_and_named_model_and_rejects_unknown() {
        let runtime = VoiceRuntime::new(
            vec![
                volc_entry("doubao-tts", "speaker-a", true),
                bailian_entry("qwen-tts", "Cherry", false),
            ],
            Some(VoiceAsrConfig::Dashscope(DashscopeAsrConfig::new(
                "",
                "sk-bailian",
                "paraformer-realtime-v2",
                "zh",
            ))),
        );
        assert_eq!(runtime.default_tts_id(), Some("doubao-tts"));
        assert_eq!(runtime.default_voice(), Some("speaker-a"));
        assert!(matches!(
            runtime.tts_for_model(None),
            TtsModelLookup::Found(cfg) if cfg.speaker() == "speaker-a"
        ));
        assert!(matches!(
            runtime.tts_for_model(Some("qwen-tts")),
            TtsModelLookup::Found(cfg) if cfg.speaker() == "Cherry"
        ));
        assert_eq!(
            runtime.tts_for_model(Some("unknown")),
            TtsModelLookup::Unknown
        );
        assert_eq!(
            VoiceRuntime::default().tts_for_model(None),
            TtsModelLookup::Unavailable
        );
        assert_eq!(
            runtime.asr().map(VoiceAsrConfig::model),
            Some("paraformer-realtime-v2")
        );
    }

    #[test]
    fn handle_replaces_snapshot_atomically() {
        let handle = VoiceRuntimeHandle::default();
        assert!(handle.snapshot().asr().is_none());
        handle.replace(VoiceRuntime::new(
            vec![volc_entry("doubao-tts", "speaker-a", true)],
            Some(VoiceAsrConfig::Volc(VolcAsrConfig::new(
                "wss://example.invalid/asr",
                "key",
                "volc.seedasr.sauc.duration",
                "doubao-seed-asr-2.0",
                "zh",
            ))),
        ));
        let snap = handle.snapshot();
        assert_eq!(
            snap.asr().map(VoiceAsrConfig::model),
            Some("doubao-seed-asr-2.0")
        );
        assert_eq!(snap.tts().map(VoiceTtsConfig::speaker), Some("speaker-a"));
    }
}
