//! 运行时 token 估算校准：用 Provider 实测反推「每 token 对应多少 UTF-8 字节」。

use super::{TOKEN_ESTIMATE_DIVISOR, estimated_history_tokens_for_provider_with_capabilities};
use crate::{AgentModelMessage, ModelToolDefinition, PromptCacheProviderWireFormat};

/// 运行时 token 估算校准：用 Provider 实测反推「每 token 对应多少 UTF-8 字节」。
///
/// 固定除数（4 字节/token）只在英文语料成立；中文与代码场景实测可低至约 1 字符/token。
/// 该校准器用 EWMA 吸收真实样本，供估算、预算提醒、折叠与换窗共用同一把尺子；
/// 样本为零时行为与旧的固定除数完全一致，调用方可以无感切换。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EstimationCalibration {
    bytes_per_token: f64,
    samples: u32,
}

impl Default for EstimationCalibration {
    fn default() -> Self {
        Self::new()
    }
}

impl EstimationCalibration {
    /// 无样本时的默认比率：与 [`TOKEN_ESTIMATE_DIVISOR`] 一致。
    pub const DEFAULT_BYTES_PER_TOKEN: f64 = TOKEN_ESTIMATE_DIVISOR as f64;
    /// 样本权重：0.3，约 7 个样本收敛到八成真实比率。
    const EWMA_ALPHA: f64 = 0.3;
    /// 下界：中文与代码实测约 1 字符/token，留出安全余量。
    const MIN_BYTES_PER_TOKEN: f64 = 0.75;
    /// 上界：极端短英文样本不应把比率推得过高。
    const MAX_BYTES_PER_TOKEN: f64 = 8.0;

    /// 未吸收任何样本的初始状态。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes_per_token: Self::DEFAULT_BYTES_PER_TOKEN,
            samples: 0,
        }
    }

    /// 当前比率。
    #[cfg(test)]
    #[must_use]
    pub fn bytes_per_token(&self) -> f64 {
        self.bytes_per_token
    }

    /// 已吸收的样本数。
    #[cfg(test)]
    #[must_use]
    pub fn samples(&self) -> u32 {
        self.samples
    }

    /// 是否已有真实样本（决定估算能否当闸门用）。
    #[must_use]
    pub fn is_calibrated(&self) -> bool {
        self.samples > 0
    }

    /// 吸收一次真实请求：`payload_bytes` 是实际发出的请求体字节，
    /// `provider_input_tokens` 是 Provider 上报的输入 token。
    ///
    /// 任一为 0 时忽略（失败请求与只报输出的流帧都没有可用读数）；
    /// 比率按上下界夹断，避免个别异常样本把尺子带偏。
    pub fn observe(&mut self, payload_bytes: u64, provider_input_tokens: u64) {
        if payload_bytes == 0 || provider_input_tokens == 0 {
            return;
        }
        let observed = payload_bytes as f64 / provider_input_tokens as f64;
        let clamped = observed.clamp(Self::MIN_BYTES_PER_TOKEN, Self::MAX_BYTES_PER_TOKEN);
        self.bytes_per_token = if self.samples == 0 {
            clamped
        } else {
            self.bytes_per_token * (1.0 - Self::EWMA_ALPHA) + clamped * Self::EWMA_ALPHA
        };
        self.samples = self.samples.saturating_add(1);
    }

    /// 按当前比率把字节数折算为 token；向上取整，宁可高估不可低估。
    #[must_use]
    pub fn estimate(&self, payload_bytes: u64) -> u64 {
        if payload_bytes == 0 {
            return 0;
        }
        ((payload_bytes as f64) / self.bytes_per_token).ceil() as u64
    }
}

/// 按校准比率估算消息历史的 token 数。
///
/// 与 [`estimated_history_tokens_for_provider_with_capabilities`] 的差别只有一把尺子：
/// 未校准时两者结果逐位一致，因此可以按会话逐步切换，不会改变既有闸门的判定。
#[must_use]
pub fn estimated_history_tokens_calibrated(
    messages: &[AgentModelMessage],
    format: PromptCacheProviderWireFormat,
    model_tools: &[ModelToolDefinition],
    supports_vision: bool,
    calibration: &EstimationCalibration,
) -> u64 {
    let baseline = estimated_history_tokens_for_provider_with_capabilities(
        messages,
        format,
        model_tools,
        supports_vision,
    );
    scale_tokens_by_calibration(baseline, calibration)
}

/// 把按固定除数算出的 token 数换算到校准比率；未校准时原样返回。
///
/// 供「实测锚点 + 尾部估算」单独换算尾部使用：锚点本身就是 Provider 实测，
/// 不能再按比例放大一次。
#[must_use]
pub fn scale_tokens_by_calibration(tokens: u64, calibration: &EstimationCalibration) -> u64 {
    if tokens == 0 || !calibration.is_calibrated() {
        return tokens;
    }
    // 基准 token 是按固定除数算出来的，先还原成「字节等价量」，再按真实比率折回 token。
    calibration.estimate(tokens.saturating_mul(TOKEN_ESTIMATE_DIVISOR))
}

#[cfg(test)]
mod calibration_tests {
    use super::{
        EstimationCalibration, estimated_history_tokens_calibrated,
        estimated_history_tokens_for_provider_with_capabilities,
    };
    use crate::{AgentModelMessage, PromptCacheProviderWireFormat};

    fn sample_messages() -> Vec<AgentModelMessage> {
        vec![
            AgentModelMessage::context("system", "系统提示词与工作区约定。".repeat(40)),
            AgentModelMessage::text("user", "中文与代码混合的一段上下文\x08".repeat(40)),
        ]
    }

    #[test]
    fn uncalibrated_matches_legacy_estimator() {
        let messages = sample_messages();
        let calibration = EstimationCalibration::new();
        assert!(!calibration.is_calibrated());
        let legacy = estimated_history_tokens_for_provider_with_capabilities(
            &messages,
            PromptCacheProviderWireFormat::OpenAiCompatibleChat,
            &[],
            true,
        );
        let calibrated = estimated_history_tokens_calibrated(
            &messages,
            PromptCacheProviderWireFormat::OpenAiCompatibleChat,
            &[],
            true,
            &calibration,
        );
        assert_eq!(legacy, calibrated);
    }

    #[test]
    fn chinese_and_code_samples_converge_below_four_bytes_per_token() {
        let mut calibration = EstimationCalibration::new();
        // 实测样本：1.31M token 对应约 1.30M 字节（中文+代码，约 1 字节/token）。
        for _ in 0..10 {
            calibration.observe(1_300_000, 1_314_469);
        }
        assert!(calibration.is_calibrated());
        assert_eq!(calibration.samples(), 10);
        assert!(
            calibration.bytes_per_token() < 1.2,
            "样本应把比率压到 1 字节/token 附近，实际 {}",
            calibration.bytes_per_token()
        );
        // 同一段历史在校准后应按真实比率放大，而不是继续低估。
        let messages = sample_messages();
        let legacy = estimated_history_tokens_for_provider_with_capabilities(
            &messages,
            PromptCacheProviderWireFormat::OpenAiCompatibleChat,
            &[],
            true,
        );
        let calibrated = estimated_history_tokens_calibrated(
            &messages,
            PromptCacheProviderWireFormat::OpenAiCompatibleChat,
            &[],
            true,
            &calibration,
        );
        assert!(calibrated > legacy, "校准后估算必须不小于旧口径");
    }

    #[test]
    fn extreme_samples_are_clamped_and_zero_readings_ignored() {
        let mut calibration = EstimationCalibration::new();
        calibration.observe(0, 1_000);
        calibration.observe(1_000, 0);
        assert_eq!(calibration.samples(), 0);
        calibration.observe(1, 1_000_000);
        assert!(calibration.bytes_per_token() >= EstimationCalibration::MIN_BYTES_PER_TOKEN);
        calibration.observe(10_000_000, 1);
        assert!(calibration.bytes_per_token() <= EstimationCalibration::MAX_BYTES_PER_TOKEN);
    }

    #[test]
    fn zero_bytes_estimates_zero_tokens() {
        let calibration = EstimationCalibration::new();
        assert_eq!(calibration.estimate(0), 0);
    }
}
