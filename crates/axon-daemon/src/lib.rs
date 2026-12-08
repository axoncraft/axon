//! 通用后台 Session 宿主。
//!
//! DaemonHost 管理 ownership、Session Worker、调度和 IPC 端口；
//! 不包含 CLI 或 Agent prompt 逻辑。

pub mod application;
pub mod infrastructure;
pub mod model;
pub mod ports;

pub use application::{
    ActiveTurnSteerSink, DEFAULT_EXTERNAL_EVENT_MAX_CLOCK_SKEW_MS, DaemonHost, DaemonHostError,
    EventStreamBridge, EventStreamBridgeTelemetrySnapshot, EventStreamSubscription,
    ExternalEventEnvelope, ExternalEventIngress, ExternalEventIngressError,
    GatewayHostDependencies, GatewayNotificationService, HostTickReport, InteractionDelivery,
    InteractionIngressPolicy, InteractionIngressPolicyError, InteractionIngressReceipt,
    LeaseLostHook, NoActiveTurnSteerSink, PRIMARY_TURN_ACTION_KIND, PrimaryTurnErrorLayer,
    PrimaryTurnFailure, PrimaryTurnIngress, PrimaryTurnRequest, PrimaryTurnRunner,
    PrimaryTurnRunnerError, PrimaryTurnService, PrimaryTurnServiceError, PrimaryTurnTickReport,
    SessionAttachSnapshot, SessionEventObserver, StreamEvent, StreamNotification,
    primary_session_id_for_interaction,
};
pub use infrastructure::event_scripts::{
    EVENT_SCRIPT_OUTPUT_FIELDS, EVENT_SCRIPT_SCHEMA_JSON, EVENT_SCRIPT_TIMEOUT,
    EventProviderRegistry, EventScriptError, EventScriptEvent,
};
pub use infrastructure::gateway_auth::{GatewayAuth, GatewayAuthError};
pub use infrastructure::gateway_bridge::{
    DaemonGatewayBridge, EVENT_CONTENT_INLINE_LIMIT_CHARS, GatewayEventOptions,
};
pub use infrastructure::gateway_debounce::{GATEWAY_DEBOUNCE_DEFAULT_WINDOW, GatewayDebouncer};
pub use infrastructure::gateway_http::{
    AsrCorrectionRequest, DashscopeAsrConfig, DashscopeTtsConfig, FrontBrainHandoffSnapshot,
    FrontBrainMessage, FrontBrainPendingQuestion, FrontBrainRequest, FrontBrainRole,
    FrontBrainToolCall, FrontBrainToolSpec, FrontBrainTurnOutput, HttpGatewayAdapter,
    TOOL_ANSWER_QUESTION, TOOL_CANCEL_HANDOFF, TOOL_COMPACT_CONTEXT, TOOL_HANDOFF_TO_AGENT,
    TOOL_QUERY_HANDOFF, VoiceAsrConfig, VoiceFrontBrain, VoiceRuntime, VoiceRuntimeHandle,
    VoiceSessionControl, VoiceTtsCatalogEntry, VoiceTtsConfig, VolcAsrConfig, VolcTtsConfig,
    build_asr_correction_system_prompt, build_front_brain_system_prompt,
    build_front_brain_system_prompt_with_tone_tags, format_front_brain_handoff_snapshot,
    format_front_brain_session_context, format_front_brain_session_context_with_terms,
    front_brain_tools, should_skip_asr_correction,
};
pub use infrastructure::gateway_http_handler::{GatewayHttpResponse, GatewayHttpRouteHandler};
pub use infrastructure::gateway_kernel::{
    GatewayAdapter, GatewayConnectionLimiter, GatewayConnectionPermit, GatewayContext,
    GatewayEgress, GatewayEvent, GatewayEventStream, GatewayIngress, GatewayKernel,
    GatewayKernelError, GatewayLifecycle, GatewayMailbox, GatewaySubscriptionRequest,
};
pub use infrastructure::gateway_mdns::{MdnsAdvertisement, MdnsGatewayAdapter};
pub use infrastructure::gateway_websocket::WebSocketGatewayAdapter;
pub use infrastructure::log_sink::LogSink;
pub use infrastructure::mobile_push_dispatcher::{
    MobilePushDeliveryOutcome, MobilePushDispatcher, MobilePushDispatcherConfig,
    compute_hmac_sha256_header,
};
pub use infrastructure::mobile_push_inbox::{
    DEFAULT_MOBILE_PUSH_INBOX_RELATIVE_PATH, INBOX_ITEM_TTL_MS, MAX_INBOX_ITEMS, MobilePushInbox,
    MobilePushInboxDraft, MobilePushInboxItem, StoredMobilePushInboxRecord,
};
pub use infrastructure::mobile_push_store::{
    DEFAULT_MOBILE_PUSH_STORE_RELATIVE_PATH, MAX_PUSH_DEVICES, MobilePushDeviceRecord,
    MobilePushDeviceSummary, MobilePushStore, MobilePushStoreError, PushPrivacyMode, PushProvider,
    RegisterMobilePushDeviceInput, mask_push_token,
};
pub use model::{DaemonHostStatus, UpgradeAdmission};
pub use ports::{DaemonClock, ProcessIdentity};
