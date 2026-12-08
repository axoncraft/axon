//! `[voice]` 段配置常量、端点解析、归一化与校验辅助函数。

use std::collections::BTreeSet;

use axon_domain::{AxonError, AxonResult};

use super::VoiceModelConfig;
use crate::{PROVIDER_PROTOCOL_DASHSCOPE, PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL};

/// 语音能力角色：语音识别（ASR）。
pub const VOICE_ROLE_ASR: &str = "asr";
/// 语音能力角色：语音合成（TTS）。
pub const VOICE_ROLE_TTS: &str = "tts";

/// 火山引擎默认语音根域名（运行时按 ASR / TTS 自动补齐双向流式 WebSocket 端点）。
pub const DEFAULT_VOLC_VOICE_BASE_URL: &str = "wss://openspeech.bytedance.com";
/// 火山引擎默认双向流式合成端点路径。
pub const DEFAULT_VOLC_TTS_PATH: &str = "/api/v3/plan/tts/bidirection";
/// 火山引擎默认双向流式识别端点路径。
pub const DEFAULT_VOLC_ASR_PATH: &str = "/api/v3/plan/sauc/bigmodel_async";
/// 阿里百炼默认双向流式语音接入地址。
pub const DEFAULT_DASHSCOPE_VOICE_BASE_URL: &str =
    "wss://dashscope.aliyuncs.com/api-ws/v1/inference";

/// 语音渠道支持的供应商协议清单（一期：火山引擎与阿里百炼）。
pub const VOICE_CHANNEL_PROTOCOLS: [&str; 2] = [
    PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL,
    PROVIDER_PROTOCOL_DASHSCOPE,
];
/// 语音模型支持的能力角色清单（识别与合成）。
pub const VOICE_ROLES: [&str; 2] = [VOICE_ROLE_ASR, VOICE_ROLE_TTS];

/// 默认语音渠道协议。
pub const DEFAULT_VOICE_PROTOCOL: &str = PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL;
/// 语速下限。
pub const VOICE_SPEECH_RATE_MIN: i32 = -50;
/// 语速上限。
pub const VOICE_SPEECH_RATE_MAX: i32 = 100;
/// 句末静音判停默认阈值（毫秒）。
pub const DEFAULT_ASR_END_SILENCE_MS: u32 = 1_100;
/// 句末静音判停下限（毫秒）。
pub const VOICE_END_SILENCE_MIN_MS: u32 = 400;
/// 句末静音判停上限（毫秒）。
pub const VOICE_END_SILENCE_MAX_MS: u32 = 3_000;
/// 热词表条数上限（与协议控制帧一致）。
pub const VOICE_HOT_WORDS_MAX: usize = 200;
/// 单条热词最大字符数（与协议控制帧一致）。
pub const VOICE_HOT_WORD_MAX_CHARS: usize = 64;
/// 单条 TTS 产品最多配置的语气标签条数。
pub const VOICE_TONE_TAGS_MAX: usize = 32;
/// 单条语气标签最大字符数。
pub const VOICE_TONE_TAG_MAX_CHARS: usize = 64;

pub(super) fn default_asr_correction() -> bool {
    true
}

pub(super) fn default_asr_end_silence_ms() -> u32 {
    DEFAULT_ASR_END_SILENCE_MS
}

pub(super) fn is_default_asr_end_silence(value: &u32) -> bool {
    *value == DEFAULT_ASR_END_SILENCE_MS
}

pub(super) fn is_true(value: &bool) -> bool {
    *value
}

pub(super) fn is_false(value: &bool) -> bool {
    !*value
}

fn normalize_optional_id(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn strip_outer_tag_brackets(tag: &str) -> Option<(&str, &str, &str)> {
    let trimmed = tag.trim();
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return Some(("[", inner.trim(), "]"));
    }
    if let Some(inner) = trimmed
        .strip_prefix('【')
        .and_then(|s| s.strip_suffix('】'))
    {
        return Some(("【", inner.trim(), "】"));
    }
    None
}

fn contains_any_tag_bracket(text: &str) -> bool {
    text.chars().any(|ch| matches!(ch, '[' | ']' | '【' | '】'))
}

fn parse_tone_tag_entry_checked(raw: &str) -> Result<(String, Option<String>), &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("不能为空");
    }
    if trimmed
        .chars()
        .any(|ch| matches!(ch, '|' | '\n' | '\r') || ch.is_control())
    {
        return Err("不能包含 |、换行或控制字符");
    }

    let (raw_tag, raw_meaning) = match trimmed.find(['：', ':']) {
        Some(pos) => {
            let sep_len = trimmed[pos..].chars().next().map_or(1, char::len_utf8);
            let meaning = trimmed[pos + sep_len..].trim();
            (
                trimmed[..pos].trim(),
                (!meaning.is_empty()).then_some(meaning),
            )
        }
        None => (trimmed, None),
    };

    if raw_tag.is_empty() {
        return Err("标签名不能为空（请在冒号前填写标签，如 [sad]：悲伤）");
    }

    let normalized_tag = if contains_any_tag_bracket(raw_tag) {
        let Some((open, inner, close)) = strip_outer_tag_brackets(raw_tag) else {
            return Err("方括号必须成对包裹标签名（例如 [sad]：悲伤）");
        };
        if inner.is_empty() {
            return Err("方括号内的标签名不能为空");
        }
        if contains_any_tag_bracket(inner) {
            return Err("标签内只能有一组最外层方括号");
        }
        format!("{open}{inner}{close}")
    } else {
        raw_tag.to_owned()
    };

    if let Some(meaning) = raw_meaning {
        if contains_any_tag_bracket(meaning) {
            return Err("标签含义中不能包含方括号");
        }
        return Ok((normalized_tag, Some(meaning.to_owned())));
    }

    Ok((normalized_tag, None))
}

/// 解析单条 TTS 语气标签（支持 `[sad]：悲伤`、`sad: 悲伤` 或裸标签 `开心`）；非法条目返回 `None`。
#[must_use]
pub fn parse_tone_tag_entry(raw: &str) -> Option<(String, Option<String>)> {
    parse_tone_tag_entry_checked(raw).ok()
}

/// 生成语气标签的大小写无关去重与匹配键（剥除最外层成对 `[]`/`【】` 并转 ASCII 小写）。
#[must_use]
pub fn tone_tag_lookup_key(tag: &str) -> String {
    let inner = strip_outer_tag_brackets(tag)
        .map(|(_, body, _)| body)
        .unwrap_or_else(|| tag.trim());
    inner.trim().to_ascii_lowercase()
}

/// 按逗号、顿号、换行及「空白后紧跟左方括号」切分语气标签文本输入。
///
/// 支持 `"[sad]：悲伤 [amazed]：惊叹"` 这种空格分隔的方括号格式，同时保留含义内部的普通空格。
#[must_use]
pub fn split_tone_tags_input(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for segment in raw.split([',', '，', '、', '\r', '\n']) {
        let trimmed = segment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut start = 0;
        let mut saw_ws_after_token = false;
        for (idx, ch) in trimmed.char_indices() {
            if matches!(ch, ' ' | '\t' | '\u{3000}') {
                if !trimmed[start..idx].trim().is_empty() {
                    saw_ws_after_token = true;
                }
                continue;
            }
            if saw_ws_after_token && matches!(ch, '[' | '【') {
                let piece = trimmed[start..idx].trim();
                if !piece.is_empty() {
                    out.push(piece.to_owned());
                }
                start = idx;
            }
            saw_ws_after_token = false;
        }
        let tail = trimmed[start..].trim();
        if !tail.is_empty() {
            out.push(tail.to_owned());
        }
    }
    out
}

/// 归一化 TTS 语气标签列表（统一 `标签：含义` 格式、按标签键去重并保留首次拼写，上限 [`VOICE_TONE_TAGS_MAX`]）。
///
/// 合法格式保留为 `标签：含义` 或 `标签`；非空但格式异常的条目原样保留，交由 `validate_tone_tags` 显式报错。
#[must_use]
pub fn normalize_tone_tags(tags: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(tags.len().min(VOICE_TONE_TAGS_MAX));
    for raw in tags {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (normalized, key) = match parse_tone_tag_entry_checked(trimmed) {
            Ok((tag, Some(meaning))) => {
                let key = tone_tag_lookup_key(&tag);
                (format!("{tag}：{meaning}"), key)
            }
            Ok((tag, None)) => {
                let key = tone_tag_lookup_key(&tag);
                (tag, key)
            }
            Err(_) => (trimmed.to_owned(), trimmed.to_ascii_lowercase()),
        };
        if seen.insert(key) {
            out.push(normalized);
        }
        if out.len() >= VOICE_TONE_TAGS_MAX {
            break;
        }
    }
    out
}

/// 校验单条 TTS 产品的语气标签清单（条数、字符长度、`标签：含义` 结构与禁止符号）。
pub(super) fn validate_tone_tags(model_name: &str, tags: &[String]) -> AxonResult<()> {
    if tags.len() > VOICE_TONE_TAGS_MAX {
        return Err(AxonError::config_invalid(format!(
            "voice.models[{model_name}].tone_tags 条数不能超过 {VOICE_TONE_TAGS_MAX}"
        )));
    }
    for (index, tag) in tags.iter().enumerate() {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            return Err(AxonError::config_invalid(format!(
                "voice.models[{model_name}].tone_tags[{index}] 不能为空"
            )));
        }
        if trimmed.chars().count() > VOICE_TONE_TAG_MAX_CHARS {
            return Err(AxonError::config_invalid(format!(
                "voice.models[{model_name}].tone_tags[{index}] 长度不能超过 {VOICE_TONE_TAG_MAX_CHARS} 个字符"
            )));
        }
        if let Err(reason) = parse_tone_tag_entry_checked(trimmed) {
            return Err(AxonError::config_invalid(format!(
                "voice.models[{model_name}].tone_tags[{index}] {reason}"
            )));
        }
    }
    Ok(())
}

/// 按供应商协议与角色清理 ASR 云端热词/纠错表 ID，防止切换厂商协议后旧表 ID 残留。
pub fn normalize_asr_table_ids_for_protocol(protocol: &str, model: &mut VoiceModelConfig) {
    if model.role != VOICE_ROLE_ASR {
        model.boosting_table_id = None;
        model.correct_table_id = None;
        model.vocabulary_id = None;
        return;
    }
    match protocol.trim() {
        PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL => {
            model.boosting_table_id = normalize_optional_id(model.boosting_table_id.as_deref());
            model.correct_table_id = normalize_optional_id(model.correct_table_id.as_deref());
            model.vocabulary_id = None;
        }
        PROVIDER_PROTOCOL_DASHSCOPE => {
            model.boosting_table_id = None;
            model.correct_table_id = None;
            model.vocabulary_id = normalize_optional_id(model.vocabulary_id.as_deref());
        }
        _ => {
            model.boosting_table_id = None;
            model.correct_table_id = None;
            model.vocabulary_id = None;
        }
    }
}

/// 按供应商协议与能力角色归一化模型专属字段（含 ASR 表 ID 与 TTS 语气标签）。
pub fn normalize_model_fields_for_protocol(protocol: &str, model: &mut VoiceModelConfig) {
    normalize_asr_table_ids_for_protocol(protocol, model);
    if model.role == VOICE_ROLE_TTS {
        model.tone_tags = normalize_tone_tags(&model.tone_tags);
    } else {
        model.tone_tags.clear();
    }
}

/// 按供应商协议推导默认密钥环境变量名；未知协议返回 None。
#[must_use]
pub fn default_voice_api_key_env(protocol: &str) -> Option<&'static str> {
    match protocol {
        PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL => Some("ARK_KEY"),
        PROVIDER_PROTOCOL_DASHSCOPE => Some("DASHSCOPE_API_KEY"),
        _ => None,
    }
}

/// 按供应商协议推导默认接入地址；未知协议返回 None。
#[must_use]
pub fn default_voice_base_url(protocol: &str) -> Option<&'static str> {
    match protocol {
        PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL => Some(DEFAULT_VOLC_VOICE_BASE_URL),
        PROVIDER_PROTOCOL_DASHSCOPE => Some(DEFAULT_DASHSCOPE_VOICE_BASE_URL),
        _ => None,
    }
}

fn is_origin_only_url(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let trimmed = rest.trim_end_matches('/');
    !trimmed.is_empty() && !trimmed.contains('/') && !trimmed.contains('?')
}

/// 按供应商协议与角色解析实际运行端点。
///
/// 火山引擎填写根域名（如 `wss://openspeech.bytedance.com`）时，自动按 ASR / TTS 补齐
/// 默认流式端点，使单张供应商卡片可同时承载识别与合成；填写完整端点时原样保留。
#[must_use]
pub fn resolve_voice_endpoint(protocol: &str, raw_base_url: &str, role: &str) -> String {
    let trimmed = raw_base_url.trim();
    if protocol == PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL && is_origin_only_url(trimmed) {
        let host = trimmed.trim_end_matches('/');
        let suffix = match role {
            VOICE_ROLE_TTS => DEFAULT_VOLC_TTS_PATH,
            VOICE_ROLE_ASR => DEFAULT_VOLC_ASR_PATH,
            _ => "",
        };
        if !suffix.is_empty() {
            return format!("{host}{suffix}");
        }
    }
    trimmed.to_owned()
}

/// 将面向用户的语音产品型号归一为上游协议所需的 Resource-Id。
///
/// 火山引擎填写 `doubao-seed-tts-2.0` 自动映射为 `seed-tts-2.0`，
/// `doubao-seed-asr-2.0` 自动映射为 `volc.seedasr.sauc.duration`；其余取值原样透传。
#[must_use]
pub fn resolve_voice_resource_id(protocol: &str, model_id: &str) -> String {
    let trimmed = model_id.trim();
    if protocol == PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL {
        return match trimmed {
            "doubao-seed-tts-2.0" => "seed-tts-2.0".to_owned(),
            "doubao-seed-asr-2.0" => "volc.seedasr.sauc.duration".to_owned(),
            _ => trimmed.to_owned(),
        };
    }
    trimmed.to_owned()
}

pub(super) fn voice_protocol_supported(protocol: &str) -> bool {
    VOICE_CHANNEL_PROTOCOLS.contains(&protocol)
}

pub(super) fn voice_ws_url_allowed(url: &str) -> bool {
    url.starts_with("ws://") || url.starts_with("wss://")
}

/// 将语音配置领域错误提取为面向界面的中文说明，避免调用方直接依赖 `axon-domain`。
#[must_use]
pub fn describe_voice_error(error: &AxonError) -> String {
    match error {
        AxonError::Config(axon_domain::ConfigError::InvalidConfiguration(message))
        | AxonError::Config(axon_domain::ConfigError::ParseError(message))
        | AxonError::Config(axon_domain::ConfigError::ConfigFileNotFound(message)) => {
            message.clone()
        }
        AxonError::Config(axon_domain::ConfigError::MissingRequired(field)) => {
            format!("缺少必填项：{field}")
        }
        other => format!("{other:?}"),
    }
}
