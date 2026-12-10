//! Provider 最终可见请求的缓存形状诊断。
//!
//! 仅记录 SHA-256 与消息数量，不保留 prompt、tool schema 或消息正文。
//!
//! `cache_control` 是**断点位置**而不是内容：滚动断点每轮随尾部前移，若让它参与哈希，
//! 「断点正常前移」就会被误报成「前缀改写」，防回归门禁也就立不起来。因此计算形状前
//! 先做一次规范化剥离，断点覆盖范围单独作为一路信号输出。

use axon_crypto::sha256_hex;
use axon_domain::{AxonError, AxonResult};
use serde::Serialize;
use std::borrow::Cow;

use crate::ProviderStreamProtocol;

const BODY_MODEL_FIELD: &str = "model";
const BODY_INSTRUCTIONS_FIELD: &str = "instructions";
const BODY_SYSTEM_FIELD: &str = "system";
const BODY_TOOLS_FIELD: &str = "tools";
const BODY_INPUT_FIELD: &str = "input";
const BODY_MESSAGES_FIELD: &str = "messages";
const MESSAGE_ROLE_FIELD: &str = "role";
const MESSAGE_CONTENT_FIELD: &str = "content";
const MESSAGE_SYSTEM_ROLE: &str = "system";
/// Anthropic 断点标记键：位置信号，不属于 prompt 内容。
const CACHE_CONTROL_FIELD: &str = "cache_control";

const METADATA_PROTOCOL_FIELD: &str = "protocol";
const METADATA_MODEL_HASH_FIELD: &str = "modelHash";
const METADATA_SYSTEM_HASH_FIELD: &str = "systemHash";
const METADATA_TOOLS_HASH_FIELD: &str = "toolsHash";
const METADATA_OPTIONS_HASH_FIELD: &str = "optionsHash";
const METADATA_PROMPT_HASH_FIELD: &str = "promptHash";
const METADATA_MESSAGE_COUNT_FIELD: &str = "messageCount";
const METADATA_BREAK_REASON_FIELD: &str = "breakReason";
const METADATA_CACHE_BREAK_REASON_FIELD: &str = "cacheBreakReason";
const METADATA_PROJECTION_BREAK_REASON_FIELD: &str = "projectionBreakReason";
const METADATA_COMMON_PREFIX_MESSAGES_FIELD: &str = "commonPrefixMessages";
const METADATA_PREVIOUS_MESSAGE_COUNT_FIELD: &str = "previousMessageCount";
const METADATA_CURRENT_MESSAGE_COUNT_FIELD: &str = "currentMessageCount";
const METADATA_CANONICAL_PREFIX_HASH_FIELD: &str = "canonicalPrefixHash";
const METADATA_COVERED_MESSAGE_COUNT_FIELD: &str = "coveredMessageCount";
const METADATA_BREAKPOINT_COVERED_MESSAGES_FIELD: &str = "breakpointCoveredMessages";
const METADATA_CONVERSATION_REWRITTEN_FIELD: &str = "conversationRewritten";
const METADATA_MESSAGE_PREFIX_CHANGED_FIELD: &str = "messagePrefixChanged";

/// Provider 可见缓存形状发生变化的首要原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderVisibleCacheBreakReason {
    /// 当前 runtime 尚无上一轮请求。
    FirstRequest,
    /// 消息历史仅在尾部追加。
    HistoryAppended,
    /// Provider 可见缓存形状完全相同。
    ExactReplay,
    /// 压缩 projection 改写了 provider-visible 消息历史。
    CompactionProjection,
    /// Provider 协议发生变化。
    ProtocolChanged,
    /// 模型发生变化。
    ModelChanged,
    /// system/instructions 发生变化。
    SystemChanged,
    /// 工具定义发生变化。
    ToolsChanged,
    /// reasoning、prompt cache key 或其他 provider 能力选项发生变化。
    RequestOptionsChanged,
    /// 当前历史是上一轮历史的截断或清理结果。
    ConversationRewritten,
    /// 既有消息前缀发生变化。
    MessagePrefixChanged,
}

/// 两次 Provider 可见缓存形状的比较结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderVisibleCacheShapeComparison {
    /// 首要变化原因。
    pub reason: ProviderVisibleCacheBreakReason,
    /// 两轮消息哈希的最长公共前缀长度。
    pub common_prefix_messages: usize,
    /// 上一轮消息数。
    pub previous_message_count: usize,
    /// 当前轮消息数。
    pub current_message_count: usize,
    /// 当前历史是否比上一轮更短。
    pub conversation_rewritten: bool,
    /// 既有消息公共前缀是否发生变化。
    pub message_prefix_changed: bool,
}

/// 从最终 Provider 请求体提取的隐私安全缓存形状。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderVisibleCacheShape {
    /// Provider 请求协议。
    pub protocol: ProviderStreamProtocol,
    /// 模型字段哈希。
    pub model_hash: String,
    /// system/instructions 字段哈希。
    pub system_hash: String,
    /// system 数组逐块指纹：只哈希变化发生在哪一块，用于把「前缀变了」归因到具体静态段。
    ///
    /// 顺序即 provider 可见顺序；`system` 是字符串（OpenAI Responses 的 instructions）时只有一条。
    pub system_block_fingerprints: Vec<String>,
    /// tools 字段哈希。
    pub tools_hash: String,
    /// reasoning、prompt cache key 与能力选项哈希。
    pub options_hash: String,
    /// 按 Provider 可见顺序排列的非 system 消息哈希。
    pub message_hashes: Vec<String>,
    /// 由上述缓存相关字段构成的聚合哈希。
    pub prompt_hash: String,
    /// canonical provider-visible 消息前缀哈希。
    pub canonical_prefix_hash: String,
    /// 已覆盖的 provider-visible 消息数量。
    pub covered_message_count: usize,
    /// 最后一处 `cache_control` 断点覆盖到的消息数（0 表示整轮没有断点）。
    pub breakpoint_covered_messages: usize,
}

impl ProviderVisibleCacheShape {
    /// 从最终序列化请求体提取缓存形状。
    pub fn from_serialized_request(
        protocol: ProviderStreamProtocol,
        body_text: &str,
    ) -> AxonResult<Self> {
        let body: serde_json::Value = serde_json::from_str(body_text)
            .map_err(|_| AxonError::provider_failure("Provider 可见缓存形状无法解析最终请求体"))?;
        let model = required_field(&body, BODY_MODEL_FIELD)?;
        let tools = required_field(&body, BODY_TOOLS_FIELD)?;
        let (system, messages) = visible_sections(protocol, &body)?;
        // 断点标记先剥离：它描述「缓存到哪」，不描述「内容是什么」。
        let system = without_cache_control(&system);
        let tools = without_cache_control(tools);
        let model_hash = hash_json(model)?;
        let system_hash = hash_json(system.as_ref())?;
        let system_block_fingerprints = hash_visible_blocks(system.as_ref())?;
        let tools_hash = hash_json(tools.as_ref())?;
        let options_hash = hash_request_options(&body)?;
        let (message_hashes, breakpoint_covered_messages) = hash_visible_messages(&messages)?;
        // 聚合指纹直接拼逐条消息哈希：既不受断点位置影响，也省掉对整段历史的再次序列化。
        let prompt_hash = hash_json(&serde_json::json!({
            BODY_MODEL_FIELD: model,
            BODY_SYSTEM_FIELD: &system_hash,
            BODY_TOOLS_FIELD: &tools_hash,
            BODY_MESSAGES_FIELD: &message_hashes,
            METADATA_OPTIONS_HASH_FIELD: &options_hash,
        }))?;
        let canonical_prefix_hash = hash_json(&serde_json::json!({
            BODY_MODEL_FIELD: model_hash,
            BODY_SYSTEM_FIELD: system_hash,
            BODY_TOOLS_FIELD: tools_hash,
            METADATA_OPTIONS_HASH_FIELD: options_hash,
            METADATA_PROTOCOL_FIELD: protocol_name(protocol),
        }))?;
        let covered_message_count = messages.len();
        Ok(Self {
            protocol,
            model_hash,
            system_hash,
            system_block_fingerprints,
            tools_hash,
            options_hash,
            message_hashes,
            prompt_hash,
            canonical_prefix_hash,
            covered_message_count,
            breakpoint_covered_messages,
        })
    }

    /// 与上一轮缓存形状比较。
    #[must_use]
    pub fn compare(&self, previous: Option<&Self>) -> ProviderVisibleCacheShapeComparison {
        let Some(previous) = previous else {
            return comparison(ProviderVisibleCacheBreakReason::FirstRequest, 0, 0, self);
        };
        let common_prefix_messages = previous
            .message_hashes
            .iter()
            .zip(&self.message_hashes)
            .take_while(|(left, right)| left == right)
            .count();
        let message_prefix_changed =
            common_prefix_messages < self.message_hashes.len().min(previous.message_hashes.len());
        let conversation_rewritten = previous.message_hashes.len() > self.message_hashes.len()
            || (self.message_hashes.len() <= previous.message_hashes.len()
                && message_prefix_changed);
        let reason = if previous.protocol != self.protocol {
            ProviderVisibleCacheBreakReason::ProtocolChanged
        } else if previous.model_hash != self.model_hash {
            ProviderVisibleCacheBreakReason::ModelChanged
        } else if previous.system_hash != self.system_hash {
            ProviderVisibleCacheBreakReason::SystemChanged
        } else if previous.tools_hash != self.tools_hash {
            ProviderVisibleCacheBreakReason::ToolsChanged
        } else if previous.options_hash != self.options_hash {
            ProviderVisibleCacheBreakReason::RequestOptionsChanged
        } else if previous.message_hashes == self.message_hashes {
            ProviderVisibleCacheBreakReason::ExactReplay
        } else if common_prefix_messages == previous.message_hashes.len()
            && self.message_hashes.len() > previous.message_hashes.len()
        {
            ProviderVisibleCacheBreakReason::HistoryAppended
        } else if common_prefix_messages == self.message_hashes.len()
            && self.message_hashes.len() < previous.message_hashes.len()
        {
            ProviderVisibleCacheBreakReason::ConversationRewritten
        } else {
            ProviderVisibleCacheBreakReason::MessagePrefixChanged
        };
        ProviderVisibleCacheShapeComparison {
            reason,
            common_prefix_messages,
            previous_message_count: previous.message_hashes.len(),
            current_message_count: self.message_hashes.len(),
            conversation_rewritten,
            message_prefix_changed,
        }
    }

    /// 投影为可写入既有 ProviderCompleted 事件的诊断元数据。
    ///
    /// 只描述缓存形状与断裂原因：压缩前后的 token 读数已整体下线，事件里不再出现
    /// `sourceTokens` / `resultTokens` / `savedTokens`。
    ///
    /// `projected` 表示本轮确实发生过一次压缩投影：只有它为真时，历史被改写才归因为
    /// `compaction_projection`，否则沿用比较本身给出的原因。
    #[must_use]
    pub fn event_metadata(
        &self,
        comparison: &ProviderVisibleCacheShapeComparison,
        projected: bool,
    ) -> serde_json::Value {
        let projection_break_reason = (projected
            && matches!(
                comparison.reason,
                ProviderVisibleCacheBreakReason::ConversationRewritten
                    | ProviderVisibleCacheBreakReason::MessagePrefixChanged
            ))
        .then_some(ProviderVisibleCacheBreakReason::CompactionProjection);
        let cache_break_reason = projection_break_reason.unwrap_or(comparison.reason);
        serde_json::json!({
            METADATA_PROTOCOL_FIELD: protocol_name(self.protocol),
            METADATA_MODEL_HASH_FIELD: self.model_hash,
            METADATA_SYSTEM_HASH_FIELD: self.system_hash,
            METADATA_TOOLS_HASH_FIELD: self.tools_hash,
            METADATA_OPTIONS_HASH_FIELD: self.options_hash,
            METADATA_PROMPT_HASH_FIELD: self.prompt_hash,
            METADATA_MESSAGE_COUNT_FIELD: self.message_hashes.len(),
            METADATA_BREAK_REASON_FIELD: comparison.reason,
            METADATA_CACHE_BREAK_REASON_FIELD: cache_break_reason,
            METADATA_PROJECTION_BREAK_REASON_FIELD: projection_break_reason,
            METADATA_COMMON_PREFIX_MESSAGES_FIELD: comparison.common_prefix_messages,
            METADATA_PREVIOUS_MESSAGE_COUNT_FIELD: comparison.previous_message_count,
            METADATA_CURRENT_MESSAGE_COUNT_FIELD: comparison.current_message_count,
            METADATA_CONVERSATION_REWRITTEN_FIELD:
                comparison.conversation_rewritten,
            METADATA_MESSAGE_PREFIX_CHANGED_FIELD:
                comparison.message_prefix_changed,
            METADATA_CANONICAL_PREFIX_HASH_FIELD: self.canonical_prefix_hash,
            METADATA_COVERED_MESSAGE_COUNT_FIELD: self.covered_message_count,
            METADATA_BREAKPOINT_COVERED_MESSAGES_FIELD: self.breakpoint_covered_messages,
        })
    }
}

fn visible_sections(
    protocol: ProviderStreamProtocol,
    body: &serde_json::Value,
) -> AxonResult<(serde_json::Value, Vec<serde_json::Value>)> {
    match protocol {
        ProviderStreamProtocol::OpenAiResponses => Ok((
            body.get(BODY_INSTRUCTIONS_FIELD)
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            required_array(body, BODY_INPUT_FIELD)?.to_vec(),
        )),
        ProviderStreamProtocol::OpenAiCompatible => {
            let messages = required_array(body, BODY_MESSAGES_FIELD)?;
            let system = messages
                .iter()
                .filter(|message| {
                    message
                        .get(MESSAGE_ROLE_FIELD)
                        .and_then(serde_json::Value::as_str)
                        == Some(MESSAGE_SYSTEM_ROLE)
                })
                .cloned()
                .collect::<Vec<_>>();
            let conversation = messages
                .iter()
                .filter(|message| {
                    message
                        .get(MESSAGE_ROLE_FIELD)
                        .and_then(serde_json::Value::as_str)
                        != Some(MESSAGE_SYSTEM_ROLE)
                })
                .cloned()
                .collect();
            Ok((serde_json::Value::Array(system), conversation))
        }
        ProviderStreamProtocol::AnthropicMessages => Ok((
            body.get(BODY_SYSTEM_FIELD)
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            required_array(body, BODY_MESSAGES_FIELD)?.to_vec(),
        )),
    }
}

fn required_field<'a>(
    body: &'a serde_json::Value,
    field: &str,
) -> AxonResult<&'a serde_json::Value> {
    body.get(field).ok_or_else(|| {
        AxonError::provider_failure(format!("Provider 可见缓存形状缺少 {field} 字段"))
    })
}

fn required_array<'a>(
    body: &'a serde_json::Value,
    field: &str,
) -> AxonResult<&'a [serde_json::Value]> {
    required_field(body, field)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| {
            AxonError::provider_failure(format!("Provider 可见缓存形状的 {field} 字段必须为数组"))
        })
}

fn hash_json(value: &serde_json::Value) -> AxonResult<String> {
    serde_json::to_vec(value)
        .map(sha256_hex)
        .map_err(|_| AxonError::provider_failure("Provider 可见缓存形状序列化失败"))
}

/// 逐块计算 system 数组的哈希：数组按元素、字符串整体作为一块。
fn hash_visible_blocks(system: &serde_json::Value) -> AxonResult<Vec<String>> {
    match system {
        serde_json::Value::Array(blocks) => {
            blocks.iter().map(hash_json).collect::<AxonResult<Vec<_>>>()
        }
        serde_json::Value::Null => Ok(Vec::new()),
        other => Ok(vec![hash_json(other)?]),
    }
}

/// 逐条计算剥离断点后的消息哈希，并记录最后一处断点覆盖到第几条消息。
///
/// 剥离开销按「消息是否带断点」判定：`without_cache_control` 只在真的带断点时才复制，
/// 因此这里直接用它的返回值判断断点位置，不再单独遍历一遍消息树。
fn hash_visible_messages(messages: &[serde_json::Value]) -> AxonResult<(Vec<String>, usize)> {
    let mut hashes = Vec::with_capacity(messages.len());
    let mut breakpoint_covered_messages = 0_usize;
    for (index, message) in messages.iter().enumerate() {
        let stripped = without_cache_control(message);
        if matches!(stripped, Cow::Owned(_)) {
            breakpoint_covered_messages = index.saturating_add(1);
        }
        hashes.push(hash_json(stripped.as_ref())?);
    }
    Ok((hashes, breakpoint_covered_messages))
}

/// 去掉 `cache_control` 后的视图：没有断点时零拷贝借用，只有真的带断点才复制。
fn without_cache_control(value: &serde_json::Value) -> Cow<'_, serde_json::Value> {
    if !contains_cache_control(value) {
        return Cow::Borrowed(value);
    }
    let mut stripped = value.clone();
    strip_cache_control(&mut stripped);
    Cow::Owned(stripped)
}

/// 判断容器里是否存在块级断点。
///
/// 只有块级位置才会出现 Anthropic 的 `cache_control`：容器元素（system 块、消息、工具定义）
/// 本身，以及消息 `content` 数组下的块。更深层的同名键属于工具入参等业务数据（例如某个
/// 工具的入参恰好叫 `cache_control`），照常参与哈希，不能被当成断点剥离。
fn contains_cache_control(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().any(block_carries_cache_control),
        other => block_carries_cache_control(other),
    }
}

fn block_carries_cache_control(value: &serde_json::Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    if map.contains_key(CACHE_CONTROL_FIELD) {
        return true;
    }
    match map.get(MESSAGE_CONTENT_FIELD) {
        Some(serde_json::Value::Array(blocks)) => blocks.iter().any(|block| {
            block
                .as_object()
                .is_some_and(|block| block.contains_key(CACHE_CONTROL_FIELD))
        }),
        _ => false,
    }
}

/// 按同一口径剥离块级断点：只删容器元素与其 `content` 块的 `cache_control`。
fn strip_cache_control(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                strip_block_cache_control(item);
            }
        }
        other => strip_block_cache_control(other),
    }
}

fn strip_block_cache_control(block: &mut serde_json::Value) {
    let Some(map) = block.as_object_mut() else {
        return;
    };
    map.remove(CACHE_CONTROL_FIELD);
    if let Some(serde_json::Value::Array(blocks)) = map.get_mut(MESSAGE_CONTENT_FIELD) {
        for block in blocks {
            if let Some(block) = block.as_object_mut() {
                block.remove(CACHE_CONTROL_FIELD);
            }
        }
    }
}

fn hash_request_options(body: &serde_json::Value) -> AxonResult<String> {
    let excluded = [
        BODY_MODEL_FIELD,
        BODY_INSTRUCTIONS_FIELD,
        BODY_SYSTEM_FIELD,
        BODY_TOOLS_FIELD,
        BODY_INPUT_FIELD,
        BODY_MESSAGES_FIELD,
        "previous_response_id",
    ];
    let options = body
        .as_object()
        .ok_or_else(|| AxonError::provider_failure("Provider 请求体必须为 JSON 对象"))?
        .iter()
        .filter(|(field, _)| !excluded.contains(&field.as_str()))
        .map(|(field, value)| (field.clone(), value.clone()))
        .collect::<std::collections::BTreeMap<_, _>>();
    hash_json(&serde_json::Value::Object(options.into_iter().collect()))
}

fn comparison(
    reason: ProviderVisibleCacheBreakReason,
    common_prefix_messages: usize,
    previous_message_count: usize,
    current: &ProviderVisibleCacheShape,
) -> ProviderVisibleCacheShapeComparison {
    ProviderVisibleCacheShapeComparison {
        reason,
        common_prefix_messages,
        previous_message_count,
        current_message_count: current.message_hashes.len(),
        conversation_rewritten: false,
        message_prefix_changed: false,
    }
}

fn protocol_name(protocol: ProviderStreamProtocol) -> &'static str {
    match protocol {
        ProviderStreamProtocol::OpenAiResponses => "openai_responses",
        ProviderStreamProtocol::OpenAiCompatible => "openai_compatible",
        ProviderStreamProtocol::AnthropicMessages => "anthropic_messages",
    }
}

#[cfg(test)]
mod event_metadata_tests {
    use super::{
        ProviderStreamProtocol, ProviderVisibleCacheBreakReason, ProviderVisibleCacheShape,
        ProviderVisibleCacheShapeComparison,
    };

    fn shape() -> ProviderVisibleCacheShape {
        ProviderVisibleCacheShape {
            protocol: ProviderStreamProtocol::OpenAiCompatible,
            model_hash: "m".to_owned(),
            system_hash: "s".to_owned(),
            system_block_fingerprints: Vec::new(),
            tools_hash: "t".to_owned(),
            options_hash: "o".to_owned(),
            message_hashes: Vec::new(),
            prompt_hash: "p".to_owned(),
            canonical_prefix_hash: "c".to_owned(),
            covered_message_count: 0,
            breakpoint_covered_messages: 0,
        }
    }

    fn comparison(reason: ProviderVisibleCacheBreakReason) -> ProviderVisibleCacheShapeComparison {
        ProviderVisibleCacheShapeComparison {
            reason,
            common_prefix_messages: 1,
            previous_message_count: 4,
            current_message_count: 3,
            conversation_rewritten: true,
            message_prefix_changed: false,
        }
    }

    /// 断点位置只是位置信号：同一份内容换一处 `cache_control`，消息哈希与前缀哈希都不变。
    ///
    /// 这是防回归门禁的前提：滚动断点每轮随尾部前移，若位置进入哈希，「正常前移」就会被
    /// 误报成「前缀改写」。
    #[test]
    fn breakpoint_position_is_not_part_of_the_hashed_content() {
        let first = ProviderVisibleCacheShape::from_serialized_request(
            ProviderStreamProtocol::AnthropicMessages,
            r#"{"model":"m","tools":[],"system":[{"type":"text","text":"S"}],
                "messages":[
                    {"role":"user","content":[{"type":"text","text":"A","cache_control":{"type":"ephemeral"}}]},
                    {"role":"assistant","content":[{"type":"text","text":"B"}]}
                ]}"#,
        )
        .expect("首轮形状");
        let second = ProviderVisibleCacheShape::from_serialized_request(
            ProviderStreamProtocol::AnthropicMessages,
            r#"{"model":"m","tools":[],"system":[{"type":"text","text":"S"}],
                "messages":[
                    {"role":"user","content":[{"type":"text","text":"A"}]},
                    {"role":"assistant","content":[{"type":"text","text":"B","cache_control":{"type":"ephemeral"}}]}
                ]}"#,
        )
        .expect("次轮形状");

        assert_eq!(
            first.message_hashes, second.message_hashes,
            "断点位置不得进入消息哈希"
        );
        assert_eq!(
            first.prompt_hash, second.prompt_hash,
            "断点位置不得进入聚合指纹"
        );
        assert_eq!(first.breakpoint_covered_messages, 1);
        assert_eq!(second.breakpoint_covered_messages, 2);
        assert_eq!(
            second.compare(Some(&first)).reason,
            ProviderVisibleCacheBreakReason::ExactReplay
        );
    }

    /// 工具入参里的同名键是业务数据而不是断点：必须照常参与哈希，也不能被算成断点覆盖。
    #[test]
    fn nested_cache_control_inside_tool_input_stays_content() {
        let body = |value: &str| {
            format!(
                r#"{{"model":"m","tools":[],"system":[],"messages":[
                    {{"role":"assistant","content":[
                        {{"type":"tool_use","id":"c1","name":"t","input":{{"cache_control":"{value}"}}}}
                    ]}}
                ]}}"#
            )
        };
        let first = ProviderVisibleCacheShape::from_serialized_request(
            ProviderStreamProtocol::AnthropicMessages,
            &body("keep"),
        )
        .expect("首份形状");
        let second = ProviderVisibleCacheShape::from_serialized_request(
            ProviderStreamProtocol::AnthropicMessages,
            &body("drop"),
        )
        .expect("次份形状");

        assert_ne!(
            first.message_hashes, second.message_hashes,
            "入参里的 cache_control 属于内容，改动必须被哈希看见"
        );
        assert_eq!(
            first.breakpoint_covered_messages, 0,
            "深层同名键不得被当成块级断点"
        );
    }

    /// system 逐块指纹能把「前缀变了」定位到具体静态段：改一块只应移动一块的指纹。
    #[test]
    fn system_block_fingerprints_attribute_drift_to_a_single_block() {
        let body = |second: &str| {
            format!(
                r#"{{"model":"m","tools":[],"system":[
                    {{"type":"text","text":"SOUL"}},
                    {{"type":"text","text":"{second}"}},
                    {{"type":"text","text":"SKILLS"}}
                ],"messages":[]}}"#
            )
        };
        let baseline = ProviderVisibleCacheShape::from_serialized_request(
            ProviderStreamProtocol::AnthropicMessages,
            &body("AGENTS v1"),
        )
        .expect("基线形状");
        let drifted = ProviderVisibleCacheShape::from_serialized_request(
            ProviderStreamProtocol::AnthropicMessages,
            &body("AGENTS v2"),
        )
        .expect("漂移形状");

        assert_eq!(baseline.system_block_fingerprints.len(), 3);
        assert_ne!(baseline.system_hash, drifted.system_hash);
        assert_eq!(
            baseline.system_block_fingerprints[0],
            drifted.system_block_fingerprints[0]
        );
        assert_ne!(
            baseline.system_block_fingerprints[1], drifted.system_block_fingerprints[1],
            "变化必须落在真正被改的那一块上"
        );
        assert_eq!(
            baseline.system_block_fingerprints[2],
            drifted.system_block_fingerprints[2]
        );
    }

    /// 只有本轮确实做过压缩投影，历史改写才归因为 `compaction_projection`。
    #[test]
    fn compaction_projection_attribution_requires_a_real_projection() {
        let rewritten = comparison(ProviderVisibleCacheBreakReason::ConversationRewritten);

        let projected = shape().event_metadata(&rewritten, true);
        assert_eq!(projected["cacheBreakReason"], "compaction_projection");
        assert_eq!(projected["projectionBreakReason"], "compaction_projection");

        let not_projected = shape().event_metadata(&rewritten, false);
        assert_eq!(not_projected["cacheBreakReason"], "conversation_rewritten");
        assert!(
            not_projected["projectionBreakReason"].is_null(),
            "没有投影时不得冒充压缩投影"
        );
    }
}
