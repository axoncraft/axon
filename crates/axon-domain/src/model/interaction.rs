use super::{
    AudienceContext, DaemonSessionId, InteractionKind, NotificationStatus, ReplyRoute, ScopeRef,
};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use std::fmt;

/// Interaction 标识的最大长度。
pub const MAX_INTERACTION_ID_LENGTH: usize = 128;

/// Interaction 内容的最大字符数。
pub const MAX_INTERACTION_CONTENT_LENGTH: usize = 100_000;

/// `wake` 字段缺省值：用户输入默认唤醒。
const fn default_wake() -> bool {
    true
}

/// 系统自身派发的 Interaction 渠道标识。
///
/// 该渠道的记录不参与「最近使用渠道」回落，避免完成通知投递目标自我循环。
pub const SYSTEM_SOURCE_CHANNEL: &str = "system";

/// 完成通知 steer Interaction 的来源 ID 前缀。
///
/// 这类 Interaction 由系统生成，只承载「把完成消息投递到某渠道」的指令，
/// 不属于用户真实渠道使用记录，因此「最近使用渠道」扫描必须排除它们。
pub const COMPLETION_STEER_SOURCE_PREFIX: &str = "completion-steer-";

/// 执行侧派发 Interaction 的渠道标识。
///
/// 子代理与目标执行的任务提示不是用户输入：它们落的是执行子会话，只作为
/// 「这条会话的输入事实」存在，既不属于用户真实渠道使用记录，也不进入主 turn 的领取队列。
pub const AGENT_DISPATCH_SOURCE_CHANNEL: &str = "agent";

/// 执行侧派发 Interaction 的来源 ID 前缀。
///
/// 键里含父子会话与代理路径，因此同一个代理路径在不同父会话下不会撞来源唯一索引。
pub const AGENT_DISPATCH_SOURCE_PREFIX: &str = "agent-dispatch:";

/// Cron 唤醒回合的来源 ID 前缀。
///
/// 唤醒回合由系统派生，不属于用户真实输入：它必须独立成一轮，绝不能插入用户正在
/// 进行的回合。
pub const CRON_WAKE_SOURCE_PREFIX: &str = "cron-wake:";

/// 后台 Shell 作业跨轮唤醒回合的来源 ID 前缀。
///
/// 临时后台 Shell 作业在原回合结束后完成时，系统向原车道提交该前缀的唤醒回合，
/// 必须独立成一轮，绝不能并入正在运行的用户输入。
pub const SHELL_JOB_WAKE_SOURCE_PREFIX: &str = "shell-job-wake:";

/// 用户提问迟到作答的来源 ID 前缀。
pub const QUESTION_ANSWER_SOURCE_PREFIX: &str = "question-answer-source:";

/// Cron 投递项的稳定 ID 前缀。
///
/// 只用于任务投递项自身的身份派生，不参与 Interaction 来源判定：投递项与唤醒回合
/// 是两套独立动作，混用前缀会让同一轮结果被重复登记。
pub const CRON_DELIVERY_ID_PREFIX: &str = "cron:";

/// Cron 投递项通知 ID 前缀。
pub const CRON_DELIVERY_NOTIFICATION_PREFIX: &str = "cron-delivery-";

/// 交互记录标识。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct InteractionId(String);

impl<'de> Deserialize<'de> for InteractionId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(D::Error::custom)
    }
}

impl InteractionId {
    /// 创建交互记录标识。
    pub fn new(value: impl Into<String>) -> Result<Self, InteractionError> {
        let value = value.into();
        if value.is_empty() {
            return Err(InteractionError::EmptyField("interaction_id"));
        }
        if value.chars().count() > MAX_INTERACTION_ID_LENGTH {
            return Err(InteractionError::FieldTooLong("interaction_id"));
        }
        Ok(Self(value))
    }

    /// 返回稳定的字符串视图。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 入口来源与幂等键。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct InteractionSource {
    channel: String,
    source_message_id: String,
    /// 发起这一轮的客户端（cli / desktop / tui / cron）。
    ///
    /// 与 `channel` 分工不同：`channel` 是会话表面的渠道（决定车道与投递路由），
    /// 客户端是「谁按下的发送」。同一车道被另一端的客户端续聊时两者会分叉，
    /// 逐轮来源标注与跨端混合统计都读这个字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client: Option<String>,
}

impl<'de> Deserialize<'de> for InteractionSource {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct InteractionSourceData {
            channel: String,
            source_message_id: String,
            #[serde(default)]
            client: Option<String>,
        }

        let data = InteractionSourceData::deserialize(deserializer)?;
        let source = Self::new(data.channel, data.source_message_id).map_err(D::Error::custom)?;
        match data.client {
            Some(client) if !client.trim().is_empty() => {
                source.with_client(client).map_err(D::Error::custom)
            }
            _ => Ok(source),
        }
    }
}

impl InteractionSource {
    /// 创建来源信息。
    pub fn new(
        channel: impl Into<String>,
        source_message_id: impl Into<String>,
    ) -> Result<Self, InteractionError> {
        let channel = validate_field(channel.into(), "channel")?;
        let source_message_id = validate_field(source_message_id.into(), "source_message_id")?;
        Ok(Self {
            channel,
            source_message_id,
            client: None,
        })
    }

    /// 返回来源渠道。
    #[must_use]
    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// 记下发起这一轮的客户端；空值视为没有客户端事实。
    pub fn with_client(mut self, client: impl Into<String>) -> Result<Self, InteractionError> {
        let client = validate_field(client.into(), "client")?;
        self.client = Some(client);
        Ok(self)
    }

    /// 返回发起这一轮的客户端；没有客户端事实时为 `None`。
    #[must_use]
    pub fn client(&self) -> Option<&str> {
        self.client.as_deref()
    }

    /// 本轮从哪个端进入：客户端优先，没有客户端时退回来源渠道。
    ///
    /// 这是**轮次**事实，与会话所属渠道是两件事：同一条会话被另一端续聊时，
    /// `channel` 不变而这里变。它与 `turn_metrics.origin_channel` 同一个口径
    /// （投影层用 `client` 列优先、空串退回 `source_channel` 复现同一条规则）。
    #[must_use]
    pub fn origin_channel(&self) -> &str {
        self.client().unwrap_or(&self.channel)
    }

    /// 返回来源消息幂等键。
    #[must_use]
    pub fn source_message_id(&self) -> &str {
        &self.source_message_id
    }
}

/// Interaction 处理状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionStatus {
    /// 已可靠接收。
    Received,
    /// 已被主 turn 领取处理。
    Processing,
    /// 已完成理解并产生语义结果。
    Understood,
    /// 因安全或校验原因拒绝。
    Rejected,
    /// 进程中断后无法继续处理。
    Interrupted,
}

/// 客户端采集并随轮上报的位置事实。
///
/// 经纬度与精度使用 `to_bits()` 参与等值判定，以满足 [`InteractionRecord`] 的 `Eq`
/// 约束（写入前由入站校验保证非 NaN/Inf）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientLocationPayload {
    /// WGS-84 纬度。
    pub latitude: f64,
    /// WGS-84 经度。
    pub longitude: f64,
    /// 误差半径（米）；部分移动端/网页定位源可能缺失该字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accuracy_meters: Option<f64>,
    /// 定位来源（`satellite` / `wifi` / `cellular` / `unknown`）。
    pub source: String,
    /// 采样时间戳（Unix 毫秒）。
    pub captured_at_ms: u64,
    /// 客户端 L1 已解析的街道文本（命中相同服务商时 Daemon 直接复用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_address: Option<String>,
    /// 解析出 `cached_address` 的服务商标识（`tencent` / `amap`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_provider: Option<String>,
    /// 发起方客户端类型（`desktop` / `app`），用于审计与防跨端位置串味。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_kind: Option<String>,
    /// 是否由本机回环直连桌面端上报（仅由网关入站层根据连接来源覆写，不信任客户端自报）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_loopback: Option<bool>,
}

impl PartialEq for ClientLocationPayload {
    fn eq(&self, other: &Self) -> bool {
        self.latitude.to_bits() == other.latitude.to_bits()
            && self.longitude.to_bits() == other.longitude.to_bits()
            && self.accuracy_meters.map(f64::to_bits) == other.accuracy_meters.map(f64::to_bits)
            && self.source == other.source
            && self.captured_at_ms == other.captured_at_ms
            && self.cached_address == other.cached_address
            && self.cached_provider == other.cached_provider
            && self.client_kind == other.client_kind
            && self.local_loopback == other.local_loopback
    }
}

impl Eq for ClientLocationPayload {}

/// 已持久化的自然语言交互。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InteractionRecord {
    /// 交互记录标识。
    pub interaction_id: InteractionId,
    /// 所属会话标识。
    ///
    /// 会话身份由客户端显式携带、服务端查表确认，不由投递目标派生；渠道属于轮次事实，
    /// 不参与会话身份。
    pub session_id: DaemonSessionId,
    /// 来源与幂等键。
    pub source: InteractionSource,
    /// 作用域。
    pub scope: ScopeRef,
    /// 受众与披露边界。
    pub audience: AudienceContext,
    /// 回复投递路由。
    pub reply_route: ReplyRoute,
    /// 原始交互内容。
    pub content: String,
    /// 渠道入站阶段下载并注入的本地附件绝对路径。
    ///
    /// 由渠道适配器在 durable append 之后、dispatch 之前填充，并投影为 Provider turn
    /// 的 `transportContext.files`：图片成为 vision 输入，文件成为可读附件。它只描述
    /// 输入素材，不携带任何调用方运行态身份字段。
    pub attachments: Vec<String>,
    /// 本轮显式指定的模型（已配置模型的 `name` 或 `id`）。
    ///
    /// 由入口在用户明确选择模型时填充，投影为 Provider turn 的 `transportContext.model`，
    /// 优先级高于会话记录的模型与 `agent.default_model`。`None` 表示入口没有显式选择，
    /// 模型完全由会话历史与配置决定。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 本轮显式指定的推理强度（例如 `low` / `medium` / `high`）。
    ///
    /// 与 `model` 同源：入口在用户明确选择时填充，投影为 Provider turn 的
    /// `transportContext.reasoningEffort`，优先于 `agent.reasoning_effort`。
    /// `None` 表示入口没有显式选择，强度完全由配置决定。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// 当前处理状态。
    pub status: InteractionStatus,
    /// 接收时间（毫秒）。
    pub received_at_ms: u64,
    /// 记录分型：用户输入 / 系统提示 / 通知。
    #[serde(default)]
    pub kind: InteractionKind,
    /// 通知标题；用户输入为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 通知状态；用户输入为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_status: Option<NotificationStatus>,
    /// 图标枚举字符串；用户输入为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// 是否允许唤醒主 turn；用户输入恒为 `true`。
    #[serde(default = "default_wake")]
    pub wake: bool,
    /// 通知聚合键；同键在端侧折叠为一条。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_key: Option<String>,
    /// 通知过期时间（Unix 毫秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    /// 进度、链接等扩展载荷（JSON 字符串；`Value` 不实现 `Eq`，这里保留原始 JSON）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<String>,
    /// 本轮客户端上报的位置信息（仅在开启地理位置开关且本端采集成功时写入）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_location: Option<ClientLocationPayload>,
}

impl<'de> Deserialize<'de> for InteractionRecord {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct InteractionRecordData {
            interaction_id: InteractionId,
            session_id: DaemonSessionId,
            source: InteractionSource,
            scope: ScopeRef,
            audience: AudienceContext,
            reply_route: ReplyRoute,
            content: String,
            #[serde(default)]
            attachments: Vec<String>,
            #[serde(default)]
            model: Option<String>,
            status: InteractionStatus,
            received_at_ms: u64,
            #[serde(default)]
            kind: InteractionKind,
            #[serde(default)]
            title: Option<String>,
            #[serde(default)]
            notify_status: Option<NotificationStatus>,
            #[serde(default)]
            icon: Option<String>,
            #[serde(default = "default_wake")]
            wake: bool,
            #[serde(default)]
            correlation_key: Option<String>,
            #[serde(default)]
            expires_at_ms: Option<u64>,
            #[serde(default)]
            payload: Option<String>,
            #[serde(default)]
            client_location: Option<ClientLocationPayload>,
        }

        let data = InteractionRecordData::deserialize(deserializer)?;
        let mut record = Self::new(
            data.session_id,
            data.interaction_id,
            data.source,
            data.scope,
            data.audience,
            data.reply_route,
            data.content,
            data.received_at_ms,
        )
        .map_err(D::Error::custom)?;
        record.attachments = data.attachments;
        record.model = data.model;
        record.status = data.status;
        record.kind = data.kind;
        record.title = data.title;
        record.notify_status = data.notify_status;
        record.icon = data.icon;
        record.wake = data.wake;
        record.correlation_key = data.correlation_key;
        record.expires_at_ms = data.expires_at_ms;
        record.payload = data.payload;
        record.client_location = data.client_location;
        Ok(record)
    }
}

impl InteractionRecord {
    /// 创建待处理的 Interaction。
    pub fn new(
        session_id: DaemonSessionId,
        interaction_id: InteractionId,
        source: InteractionSource,
        scope: ScopeRef,
        audience: AudienceContext,
        reply_route: ReplyRoute,
        content: impl Into<String>,
        received_at_ms: u64,
    ) -> Result<Self, InteractionError> {
        let content = content.into();
        if content.is_empty() {
            return Err(InteractionError::EmptyField("content"));
        }
        if content.chars().count() > MAX_INTERACTION_CONTENT_LENGTH {
            return Err(InteractionError::FieldTooLong("content"));
        }
        Ok(Self {
            interaction_id,
            session_id,
            source,
            scope,
            audience,
            reply_route,
            content,
            attachments: Vec::new(),
            model: None,
            reasoning_effort: None,
            status: InteractionStatus::Received,
            received_at_ms,
            kind: InteractionKind::UserInput,
            title: None,
            notify_status: None,
            icon: None,
            wake: true,
            correlation_key: None,
            expires_at_ms: None,
            payload: None,
            client_location: None,
        })
    }
}

/// Interaction 数据校验错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InteractionError {
    /// 字段为空。
    EmptyField(&'static str),
    /// 字段超过长度上限。
    FieldTooLong(&'static str),
}

impl fmt::Display for InteractionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyField(field) => write!(formatter, "{field} 不能为空"),
            Self::FieldTooLong(field) => write!(formatter, "{field} 超过长度上限"),
        }
    }
}

impl std::error::Error for InteractionError {}

fn validate_field(value: String, field: &'static str) -> Result<String, InteractionError> {
    if value.is_empty() {
        return Err(InteractionError::EmptyField(field));
    }
    if value.chars().count() > MAX_INTERACTION_ID_LENGTH {
        return Err(InteractionError::FieldTooLong(field));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudienceKind, DisclosurePolicy};

    fn sample() -> InteractionRecord {
        InteractionRecord::new(
            DaemonSessionId::new("01J8XQ7K3M4N5P6Q7R8S9T0V1W").expect("合法会话 ID"),
            InteractionId::new("interaction-1").expect("合法 ID"),
            InteractionSource::new("tui", "message-1").expect("合法来源"),
            ScopeRef::workspace("workspace-a").expect("合法作用域"),
            AudienceContext::new(AudienceKind::Private, DisclosurePolicy::PrivateOnly),
            ReplyRoute::new("tui", "terminal-1").expect("合法路由"),
            "请检查构建状态",
            42,
        )
        .expect("Interaction 应创建")
    }

    #[test]
    fn interaction_starts_received_and_round_trips() {
        let record = sample();
        assert_eq!(record.status, InteractionStatus::Received);
        let encoded = serde_json::to_value(&record).expect("Interaction 应可序列化");
        let decoded: InteractionRecord =
            serde_json::from_value(encoded).expect("Interaction 应可反序列化");
        assert_eq!(decoded, record);
    }

    #[test]
    fn explicit_model_survives_serialization_and_absent_model_stays_none() {
        let mut record = sample();
        record.model = Some("balanced".to_owned());
        let encoded = serde_json::to_value(&record).expect("Interaction 应可序列化");
        assert_eq!(encoded["model"], serde_json::json!("balanced"));

        let decoded: InteractionRecord =
            serde_json::from_value(encoded).expect("Interaction 应可反序列化");
        assert_eq!(decoded.model.as_deref(), Some("balanced"));

        // 没有显式模型的记录不写该键，既有载荷形状保持不变。
        let encoded = serde_json::to_value(sample()).expect("Interaction 应可序列化");
        assert!(encoded.get("model").is_none());
    }

    #[test]
    fn client_location_round_trips_and_omits_when_absent() {
        let mut record = sample();
        record.client_location = Some(ClientLocationPayload {
            latitude: 31.2397,
            longitude: 121.4998,
            accuracy_meters: Some(18.5),
            source: "wifi".to_owned(),
            captured_at_ms: 1_796_711_700_000,
            cached_address: Some("上海市浦东新区陆家嘴街道".to_owned()),
            cached_provider: Some("tencent".to_owned()),
            client_kind: Some("desktop".to_owned()),
            local_loopback: Some(true),
        });
        let encoded = serde_json::to_value(&record).expect("Interaction 应可序列化");
        assert_eq!(encoded["client_location"]["source"], "wifi");
        assert_eq!(encoded["client_location"]["localLoopback"], true);
        let decoded: InteractionRecord =
            serde_json::from_value(encoded).expect("Interaction 应可反序列化");
        assert_eq!(decoded.client_location, record.client_location);

        let mobile_no_accuracy: ClientLocationPayload = serde_json::from_value(serde_json::json!({
            "latitude": 31.2397,
            "longitude": 121.4998,
            "source": "unknown",
            "capturedAtMs": 1_796_711_700_000_u64,
            "clientKind": "app"
        }))
        .expect("缺失 accuracyMeters 的移动端上报应可反序列化");
        assert_eq!(mobile_no_accuracy.accuracy_meters, None);
        assert_eq!(mobile_no_accuracy.client_kind.as_deref(), Some("app"));
        assert_eq!(mobile_no_accuracy.local_loopback, None);

        let bare = serde_json::to_value(sample()).expect("Interaction 应可序列化");
        assert!(bare.get("client_location").is_none());
    }

    #[test]
    fn interaction_rejects_empty_or_oversized_content() {
        let base = sample();
        assert!(
            InteractionRecord::new(
                base.session_id.clone(),
                base.interaction_id.clone(),
                base.source.clone(),
                base.scope.clone(),
                base.audience.clone(),
                base.reply_route.clone(),
                "",
                42,
            )
            .is_err()
        );
        assert!(
            InteractionRecord::new(
                base.session_id,
                base.interaction_id,
                base.source,
                base.scope,
                base.audience,
                base.reply_route,
                "x".repeat(MAX_INTERACTION_CONTENT_LENGTH + 1),
                42,
            )
            .is_err()
        );
    }

    #[test]
    fn interaction_deserialization_rejects_invalid_nested_fields_and_content() {
        let mut value = serde_json::to_value(sample()).expect("Interaction 应可序列化");

        value["interaction_id"] = serde_json::json!("");
        assert!(serde_json::from_value::<InteractionRecord>(value.clone()).is_err());

        value = serde_json::to_value(sample()).expect("Interaction 应可序列化");
        value["source"]["source_message_id"] = serde_json::json!("");
        assert!(serde_json::from_value::<InteractionRecord>(value.clone()).is_err());

        value = serde_json::to_value(sample()).expect("Interaction 应可序列化");
        value["content"] = serde_json::json!("");
        assert!(serde_json::from_value::<InteractionRecord>(value).is_err());
    }

    #[test]
    fn interaction_deserialization_rejects_runtime_identity_fields() {
        for field in ["sessionId", "threadId", "runId"] {
            let mut value = serde_json::to_value(sample()).expect("Interaction 应可序列化");
            value[field] = serde_json::json!("runtime-identity");

            let error = serde_json::from_value::<InteractionRecord>(value)
                .expect_err("运行时身份字段必须被拒绝，不得静默忽略");

            assert!(
                error.to_string().contains(field),
                "错误信息应指向未知字段 {field}：{error}"
            );
        }
    }
}
