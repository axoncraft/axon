//! 网关对话协议载荷。
//!
//! 这里的字段名与序列化形态**逐字段对齐后端源码**，不做任何本地改名：
//! 提交信封是 camelCase，而服务端 WebSocket 事件帧的 `event_type` /
//! `payload_json` 是 snake_case（后端 `EventMessage` 只给 `type` 做了重命名）。
//! 协议改名属于后端契约变更，客户端只能如实跟随。

use serde::{Deserialize, Serialize};

/// 交互事件提交路径。
pub const EVENTS_PATH: &str = "/gateway/v1/events";
/// 会话事件 WebSocket 路径。
pub const WS_PATH: &str = "/gateway/v1/ws";
/// 车道 Interaction 枚举路径前缀。
pub const SESSIONS_PATH: &str = "/api/v1/sessions";
/// 工作台会话面前缀：按会话标识读取逐字稿。
/// 工作台交互面前缀：按交互标识读取历史帧页。
pub const INTERACTIONS_PATH: &str = "/api/v1/interactions";

/// 提交信封。
///
/// 与后端 `HttpEventRequest` 逐字段对齐，字段集合必须一致：后端 `deny_unknown_fields`，
/// 多一个字段整条提交就被判 `invalid_json` 400。会话标识不在这里：它由服务端按 Workspace
/// 落定；`workspaceId` 是用户在下拉里选定的 Workspace，决定本轮落到哪条会话。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventSubmission {
    /// 来源渠道。
    pub source_channel: String,
    /// 发起这一轮的客户端；桌面端固定为 `desktop`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// 客户端生成的稳定幂等键。
    pub event_id: String,
    /// 本轮目标会话；桌面端带上用户正在看的那条会话。
    ///
    /// 不带时服务端按 Workspace 新建一条主会话：会话身份不再按「最近活跃」推断。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// 本轮落到的 Workspace：服务端用它校验会话归属。
    pub workspace_id: String,
    /// 观测时间（毫秒）。
    pub observed_at_ms: u64,
    /// 失效时间（毫秒）。
    pub expires_at_ms: u64,
    /// 正文。
    pub content: String,
    /// 回复渠道，必须与来源渠道一致。
    pub reply_channel: String,
    /// 回复目标，即车道 destination。
    pub reply_destination: String,
    /// 已落地到磁盘的本地附件绝对路径。
    pub local_files: Vec<String>,
    /// 发起方显式指定的本轮模型（已配置模型的 `name` 或 `id`）。
    ///
    /// 桌面工作台的模型选择器把它随消息下发：只有用户在本会话里改过模型时才填写，
    /// 未填写时交给会话历史与 `agent.default_model` 决定。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 发起方显式指定的本轮推理强度（`agent.reasoning_effort` 的取值域）。
    ///
    /// 与 `model` 同源：只有用户在本会话里改过强度时才填写，未填写时交给
    /// `agent.reasoning_effort` 决定。它随本轮下发，不写回全局配置。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// 仅当 `location.enabled = true` 且本机硬件定位有效时附带的客户端位置采样。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_location: Option<crate::location::ClientLocationSubmission>,
}

/// 提交回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionReceipt {
    /// Interaction 标识；客户端无法预知，只能取自回执。
    pub interaction_id: String,
    /// 是否成功写入或命中已有记录。
    #[serde(default)]
    pub accepted: bool,
    /// 是否未新增 durable 记录：同一幂等键重复提交，或输入被注入到同车道正在运行的回合。
    #[serde(default)]
    pub deduplicated: bool,
}

/// WebSocket 客户端请求帧。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ClientFrame {
    /// 建立一条订阅。
    ///
    /// 变体级 `rename_all` 只作用于标签，结构体字段必须单独声明，
    /// 否则同一协议会出现两套命名。
    #[serde(rename_all = "camelCase")]
    Subscribe {
        /// 单连接内唯一的订阅标识；服务端在确认帧、事件帧与订阅级错误帧上原样回显。
        subscribe_id: String,
        /// 目标所属 Workspace，必须与目标的 scope 完全一致。
        workspace_id: String,
        /// 目标 Interaction；订阅正文时必填。
        #[serde(skip_serializing_if = "Option::is_none")]
        interaction_id: Option<String>,
        /// 断点续订游标；缺省表示从序号 0 全量重放。
        #[serde(skip_serializing_if = "Option::is_none")]
        resume_cursor: Option<String>,
    },
    /// 取消一条订阅；只影响该标识对应的那一路。
    #[serde(rename_all = "camelCase")]
    Unsubscribe {
        /// 要取消的订阅标识。
        subscribe_id: String,
    },
    /// 保活：服务端不主动发心跳，长时间静默的连接由客户端自行维持。
    Ping {},
}

/// WebSocket 服务端帧。
///
/// 只给 `subscribeId` 单独改名：服务端事件帧的 `event_type` / `payload_json`
/// 是既有 snake_case，协议改名属于后端契约变更，客户端只能如实跟随。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type")]
pub enum ServerFrame {
    /// 订阅已建立，随后开始重放与实时转发。
    #[serde(rename = "subscribed")]
    Subscribed {
        /// 被确认的订阅标识；服务端一律回显。
        #[serde(default, rename = "subscribeId")]
        subscribe_id: Option<String>,
        /// 订阅建立时的对齐锚点；只有轮次头订阅会带。
        ///
        /// 服务端在流建立那一刻读一次基线，把「已经知道的最新一轮」放进回执：
        /// 前端据此和自己的索引比对，落后就再读一次，因此「先读索引、后订阅」
        /// 也不会丢掉两次动作之间新建的那一轮。
        #[serde(default)]
        baseline: Option<serde_json::Value>,
        /// 这次 durable 回放是否没有追到尾巴；旧网关缺省为假。
        ///
        /// 真表示「客户端手上的历史是残缺的」：界面必须如实标注，并按下方的
        /// 续读游标补读，不得把它当完整历史渲染。
        #[serde(default, rename = "replayTruncated")]
        replay_truncated: bool,
        /// 截断时的真实续读位置；未截断或旧网关缺省。
        #[serde(default, rename = "resumeCursor")]
        resume_cursor: Option<String>,
    },
    /// 订阅流上的一条事件。
    #[serde(rename = "event")]
    Event {
        /// 该帧属于哪一路订阅；服务端一律回显。
        #[serde(default, rename = "subscribeId")]
        subscribe_id: Option<String>,
        /// 事件类型：durable 会话事件名，或 `interaction.status` / `runtime_observation`。
        event_type: String,
        /// 事件载荷：服务端直接内嵌的 JSON 对象。
        payload: serde_json::Value,
        /// durable 游标，用于断点续订；非 durable 事件为 null。
        #[serde(default)]
        cursor: Option<String>,
        /// 历史回放标记；旧网关缺省时保守地关闭通知。
        #[serde(default = "default_replay")]
        replay: bool,
    },
    /// 取消订阅已完成回执。
    #[serde(rename = "unsubscribed")]
    Unsubscribed {
        /// 被取消的订阅标识。
        #[serde(default, rename = "subscribeId")]
        subscribe_id: Option<String>,
    },
    /// 保活应答。
    #[serde(rename = "pong")]
    Pong,
    /// 服务端错误帧。
    #[serde(rename = "error")]
    Error {
        /// 错误码。
        error: String,
        /// 订阅级错误会带上出错的订阅标识；连接级错误（例如 `invalid_json`）不带。
        #[serde(default, rename = "subscribeId")]
        subscribe_id: Option<String>,
    },
    /// 其余帧类型（例如提交回执）在订阅连接上不参与投影。
    #[serde(other)]
    Other,
}

/// 推送给前端的会话流消息。
///
/// 一条 Tauri 事件通道承载全部订阅的帧，因此每条都带 `subscribeId`：
/// 前端按它过滤分发，属于别的目标的帧直接丢弃。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum StreamEvent {
    /// 订阅已建立。
    #[serde(rename_all = "camelCase")]
    Subscribed {
        /// 被确认的订阅标识。
        subscribe_id: String,
        /// 订阅建立时的对齐锚点：轮次头订阅带着「已经知道的最新一轮」，
        /// 前端据此和索引比对一次，补齐订阅建立之前新建的那一轮。
        #[serde(skip_serializing_if = "Option::is_none")]
        baseline: Option<serde_json::Value>,
        /// 这次 durable 回放是否没有追到尾巴：真表示前端手上的历史是残缺的。
        #[serde(default, skip_serializing_if = "is_false")]
        replay_truncated: bool,
        /// 截断时的真实续读位置；未截断时为缺省。
        #[serde(skip_serializing_if = "Option::is_none")]
        resume_cursor: Option<String>,
    },
    /// 订阅流上的一条事件。
    #[serde(rename_all = "camelCase")]
    Frame {
        /// 该帧属于哪一路订阅。
        subscribe_id: String,
        /// 事件类型。
        event_type: String,
        /// 事件载荷，JSON 文本。
        payload_json: String,
        /// durable 游标。
        cursor: Option<String>,
        /// 是否来自历史回放。
        replay: bool,
    },
    /// 订阅失败或断流。
    #[serde(rename_all = "camelCase")]
    Failure {
        /// 出问题的订阅标识。
        subscribe_id: String,
        /// 可读原因。
        message: String,
        /// 是否属于可重试的传输故障。
        retryable: bool,
    },
}

const fn default_replay() -> bool {
    true
}

/// 布尔字段为假时不占位：缺省与显式假在线上同形。
fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submission_envelope_uses_camel_case_fields() {
        let value = serde_json::to_value(EventSubmission {
            client: Some("desktop".to_owned()),
            source_channel: "desktop".to_owned(),
            event_id: "event-1".to_owned(),
            workspace_id: "workspace-a".to_owned(),
            session_id: Some("session-01ARZ3NDEKTSV4RRFFQ69G5FAV".to_owned()),
            observed_at_ms: 10,
            expires_at_ms: 20,
            content: "你好".to_owned(),
            reply_channel: "desktop".to_owned(),
            reply_destination: "workbench-1".to_owned(),
            local_files: Vec::new(),
            model: Some("balanced".to_owned()),
            reasoning_effort: Some("high".to_owned()),
            client_location: None,
        })
        .expect("提交信封应可序列化");
        assert_eq!(value["sourceChannel"], "desktop");
        assert_eq!(value["replyDestination"], "workbench-1");
        assert!(value["localFiles"].is_array(), "附件字段必须存在且为数组");
        assert_eq!(value["model"], "balanced");
        assert_eq!(value["reasoningEffort"], "high");
        assert!(value.get("clientLocation").is_none());
        // `workspaceId` 与 `sessionId` 一起决定本轮落到哪条会话。
        assert_eq!(value["workspaceId"], "workspace-a");
        assert_eq!(value["sessionId"], "session-01ARZ3NDEKTSV4RRFFQ69G5FAV");

        let with_location = serde_json::to_value(EventSubmission {
            client: Some("app".to_owned()),
            source_channel: "app".to_owned(),
            event_id: "event-2".to_owned(),
            workspace_id: "workspace-a".to_owned(),
            session_id: None,
            observed_at_ms: 10,
            expires_at_ms: 20,
            content: "定位测试".to_owned(),
            reply_channel: "app".to_owned(),
            reply_destination: "workbench-1".to_owned(),
            local_files: Vec::new(),
            model: None,
            reasoning_effort: None,
            client_location: Some(crate::location::ClientLocationSubmission {
                latitude: 31.2397,
                longitude: 121.4998,
                accuracy_meters: Some(25.0),
                source: "wifi".to_owned(),
                captured_at_ms: 10,
                cached_address: None,
                cached_provider: None,
                client_kind: "app".to_owned(),
            }),
        })
        .expect("带位置的提交信封应可序列化");
        assert_eq!(with_location["clientLocation"]["latitude"], 31.2397);
        assert_eq!(with_location["clientLocation"]["clientKind"], "app");
    }

    #[test]
    fn subscribe_frame_is_camel_case_and_omits_absent_cursor() {
        let frame = ClientFrame::Subscribe {
            subscribe_id: "interaction:interaction-1".to_owned(),
            workspace_id: "workspace-a".to_owned(),
            interaction_id: Some("interaction-1".to_owned()),
            resume_cursor: None,
        };
        let value = serde_json::to_value(frame).expect("订阅帧应可序列化");
        assert_eq!(value["type"], "subscribe");
        assert_eq!(value["subscribeId"], "interaction:interaction-1");
        assert_eq!(value["workspaceId"], "workspace-a");
        assert_eq!(value["interactionId"], "interaction-1");
        assert!(value.get("resumeCursor").is_none(), "缺省游标不得占位");
    }

    #[test]
    fn session_subscribe_identifies_the_interaction_never_the_session() {
        // 车道 API 的 `sessionId` 与 Interaction 的 `interactionId` 是两个不同的串，
        // 而订阅与事件回显用的都是后者。曾经前端拿车道标识当订阅标识去过滤帧，
        // 结果是帧全部到达、又被整批丢掉，界面永远停在「生成回复中」。
        let frame = ClientFrame::Subscribe {
            subscribe_id: "interaction:external-interaction-a212f001".to_owned(),
            workspace_id: "workspace-66867af015c61de4".to_owned(),
            interaction_id: Some("external-interaction-a212f001".to_owned()),
            resume_cursor: None,
        };
        let value = serde_json::to_value(frame).expect("订阅帧应可序列化");
        assert_eq!(
            value["subscribeId"],
            "interaction:external-interaction-a212f001"
        );
        assert_eq!(value["interactionId"], "external-interaction-a212f001");
        assert!(
            !value["subscribeId"]
                .as_str()
                .unwrap_or_default()
                .contains("session-session-"),
            "订阅标识不得由车道标识派生：服务端回显的是交互标识，两者不相等就会把帧全丢掉"
        );
    }

    #[test]
    fn unsubscribe_frame_carries_only_the_subscribe_id() {
        let frame = ClientFrame::Unsubscribe {
            subscribe_id: "session:parent--subagent--root".to_owned(),
        };
        let value = serde_json::to_value(frame).expect("取消订阅帧应可序列化");
        assert_eq!(value["type"], "unsubscribe");
        assert_eq!(value["subscribeId"], "session:parent--subagent--root");
        assert_eq!(
            value.as_object().map(serde_json::Map::len),
            Some(2),
            "取消订阅只交标识，不带任何目标字段"
        );
    }

    #[test]
    fn session_turns_subscribe_carries_only_the_derived_subscribe_id() {
        // 轮次头订阅的目标由 subscribeId 自身承载，帧里不再重复一个会话字段。
        let frame = ClientFrame::Subscribe {
            subscribe_id: "session-turns:parent--subagent--root_delegate_fast_1".to_owned(),
            workspace_id: "workspace-a".to_owned(),
            interaction_id: None,
            resume_cursor: None,
        };
        let value = serde_json::to_value(frame).expect("订阅帧应可序列化");
        assert_eq!(
            value["subscribeId"],
            "session-turns:parent--subagent--root_delegate_fast_1"
        );
        assert!(
            value.get("interactionId").is_none(),
            "轮次头订阅不得带 Interaction 占位"
        );
        assert!(
            value.get("sessionId").is_none(),
            "轮次头目标只由 subscribeId 推导，不重复会话字段"
        );
    }

    #[test]
    fn server_event_frame_carries_the_payload_as_a_nested_object() {
        let frame = serde_json::from_str::<ServerFrame>(
            r#"{"type":"event","subscribeId":"s1","event_type":"wire_event","payload":{"text":"ok"},"cursor":"c1"}"#,
        )
        .expect("服务端事件帧必须按真实字段名解析");
        assert_eq!(
            frame,
            ServerFrame::Event {
                subscribe_id: Some("s1".to_owned()),
                event_type: "wire_event".to_owned(),
                payload: serde_json::json!({ "text": "ok" }),
                cursor: Some("c1".to_owned()),
                replay: true,
            }
        );
    }

    #[test]
    fn server_subscription_frames_echo_the_subscribe_id() {
        assert_eq!(
            serde_json::from_str::<ServerFrame>(r#"{"type":"subscribed","subscribeId":"s1"}"#)
                .expect("确认帧应可解析"),
            ServerFrame::Subscribed {
                subscribe_id: Some("s1".to_owned()),
                baseline: None,
                replay_truncated: false,
                resume_cursor: None,
            }
        );
        assert_eq!(
            serde_json::from_str::<ServerFrame>(
                r#"{"type":"error","error":"subscribe_duplicate_id","subscribeId":"s1"}"#
            )
            .expect("订阅级错误帧应可解析"),
            ServerFrame::Error {
                error: "subscribe_duplicate_id".to_owned(),
                subscribe_id: Some("s1".to_owned()),
            }
        );
        assert_eq!(
            serde_json::from_str::<ServerFrame>(r#"{"type":"error","error":"invalid_json"}"#)
                .expect("连接级错误帧应可解析"),
            ServerFrame::Error {
                error: "invalid_json".to_owned(),
                subscribe_id: None,
            }
        );
    }

    #[test]
    fn subscription_receipt_carries_replay_truncation_and_resume_cursor() {
        // 网关在回执里带 `replayTruncated` 与真实续读游标：桌面端必须原样读到，
        // 否则「这次回放没追到尾」这条事实会在宿主层被吃掉，界面只能把残缺当完整。
        let frame = serde_json::from_str::<ServerFrame>(
            r#"{"type":"subscribed","subscribeId":"interaction:i1","replayTruncated":true,"resumeCursor":"{\"generation\":\"g\",\"sequence\":6230}"}"#,
        )
        .expect("带截断事实的确认帧应可解析");
        let ServerFrame::Subscribed {
            replay_truncated,
            resume_cursor,
            ..
        } = frame
        else {
            panic!("应为订阅确认帧");
        };
        assert!(replay_truncated);
        assert_eq!(
            resume_cursor.as_deref(),
            Some(r#"{"generation":"g","sequence":6230}"#)
        );

        // 透出给前端的事件保持驼峰命名；未截断时两个字段都不占位。
        let event = serde_json::to_value(StreamEvent::Subscribed {
            subscribe_id: "interaction:i1".to_owned(),
            baseline: None,
            replay_truncated: false,
            resume_cursor: None,
        })
        .expect("事件应可序列化");
        assert_eq!(event["kind"], "subscribed");
        assert_eq!(event["subscribeId"], "interaction:i1");
        assert!(event.get("replayTruncated").is_none());
        assert!(event.get("resumeCursor").is_none());

        let truncated = serde_json::to_value(StreamEvent::Subscribed {
            subscribe_id: "interaction:i1".to_owned(),
            baseline: None,
            replay_truncated: true,
            resume_cursor: Some("cursor-1".to_owned()),
        })
        .expect("事件应可序列化");
        assert_eq!(truncated["replayTruncated"], true);
        assert_eq!(truncated["resumeCursor"], "cursor-1");
    }

    #[test]
    fn unknown_server_frame_tags_do_not_break_the_stream() {
        assert_eq!(
            serde_json::from_str::<ServerFrame>(r#"{"type":"accepted","receipt":{}}"#)
                .expect("未知帧类型应被吸收"),
            ServerFrame::Other
        );
    }
}

/// 用户问题选项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserQuestionOption {
    /// 选项标签。
    pub label: String,
    /// 选项描述。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// 用户问题条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserQuestionItem {
    /// 问题 ID。
    pub id: String,
    /// 问题内容。
    pub question: String,
    /// 标题。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// 细节说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// 选项列表。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<UserQuestionOption>,
    /// 是否允许多选。
    #[serde(default)]
    pub multi_select: bool,
}

/// 单项问题作答。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserAnswerItem {
    /// 问题 ID。
    pub id: String,
    /// 选中的选项。
    #[serde(default)]
    pub selected: Vec<String>,
    /// 自定义回答。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<String>,
}

/// 用户问答交互事件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireUserQuestion {
    /// 稳定 part ID。
    pub part_id: String,
    /// 工具调用 ID。
    pub call_id: String,
    /// 问答状态。
    pub status: String,
    /// 提出的问题列表。
    pub questions: Vec<UserQuestionItem>,
    /// 作答列表。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<UserAnswerItem>,
    /// 挂起交接文本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<String>,
    /// 截止时间毫秒时间戳。
    pub deadline_at_ms: i64,
}
