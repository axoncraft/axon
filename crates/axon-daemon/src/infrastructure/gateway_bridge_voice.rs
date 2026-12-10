//! 语音前脑轻量对话气泡的持久入账与实时事件投影。
//!
//! 从 `gateway_bridge.rs` 拆出：前脑快答不经过 `work_items` 排队，而是以已结算
//! `Understood` 交互身份写入 `inbox` 并向事件流追加带归属 `UserMessage` /
//! 瞬态 `AssistantMessage` 增量 / 终态定稿与 `turn_completed` 帧。

use super::super::gateway_kernel::GatewayKernelError;
use super::DaemonGatewayBridge;
use crate::application::event_stream_bridge::LiveStreamEvent;
use axon_domain::{
    AudienceContext, AudienceKind, DaemonSessionId, DisclosurePolicy, InteractionId,
    InteractionRecord, InteractionSource, InteractionStatus, ReplyRoute, ScopeRef,
};
use axon_protocol::wire::{
    WireAssistantMessage, WireCorrelationId, WireEventEnvelope, WireEventKind, WireSchemaVersion,
    WireSessionRef, WireUserMessage,
};
use axon_session::RuntimeStore;
use axon_session_runtime::{
    RuntimeClock, model::TURN_COMPLETED_EVENT, wire_event_to_runtime_event,
};

use std::sync::atomic::{AtomicU64, Ordering};

const WIRE_EVENT_TYPE: &str = "wire_event";

impl<S, C> DaemonGatewayBridge<S, C>
where
    S: RuntimeStore + Clone + 'static,
    C: RuntimeClock + Clone + 'static,
{
    pub(super) fn open_voice_front_turn_inner(
        &self,
        session_id: &DaemonSessionId,
        workspace_id: &str,
        reply_destination: &str,
        utterance: &str,
    ) -> Result<String, GatewayKernelError> {
        let now_ms = self.dependencies.clock.now_ms();
        // 与文本入口同一道准入：会话必须已登记且归属该工作区，杜绝跨工作区写气泡与孤儿 inbox 行。
        let admission = self.admission_of(session_id, now_ms)?;
        if admission
            .workspace_id
            .as_deref()
            .is_some_and(|owner| owner != workspace_id.trim())
        {
            return Err(GatewayKernelError::Ingress(
                "会话不属于该 Workspace".to_owned(),
            ));
        }
        let interaction_id = axon_session::new_interaction_id();
        let scope = ScopeRef::workspace(workspace_id.trim().to_owned())
            .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;
        let source = InteractionSource::new(
            "desktop",
            format!("voice-front:{}", interaction_id.as_str()),
        )
        .and_then(|source| source.with_client("voice"))
        .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;
        let route = ReplyRoute::new("desktop", reply_destination.trim())
            .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;
        let record = InteractionRecord::new(
            session_id.clone(),
            interaction_id.clone(),
            source,
            scope,
            AudienceContext::new(AudienceKind::Private, DisclosurePolicy::PrivateOnly),
            route,
            utterance.to_owned(),
            now_ms,
        )
        .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;
        let _ = self
            .dependencies
            .store
            .append(&record)
            .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;

        let user_envelope = WireEventEnvelope {
            schema_version: WireSchemaVersion::default(),
            event_id: WireCorrelationId(format!("voice-user-{}", interaction_id.as_str())),
            correlation_id: WireCorrelationId(interaction_id.as_str().to_owned()),
            session: WireSessionRef {
                session_id: session_id.as_str().to_owned(),
                run_id: None,
                parent_session_id: None,
            },
            sequence: 0,
            recorded_at_ms: i64::try_from(now_ms).unwrap_or(i64::MAX),
            kind: WireEventKind::UserMessage(WireUserMessage {
                part_id: format!("user:voice:{}", interaction_id.as_str()),
                message_id: format!("user-voice:{}", interaction_id.as_str()),
                content: utterance.to_owned(),
                local_files: Vec::new(),
            }),
        };
        let user_runtime =
            wire_event_to_runtime_event(&user_envelope).map_err(GatewayKernelError::Ingress)?;
        let user_payload = annotate_interaction_id(&user_runtime.payload_json, &interaction_id)?;
        if let Some(host) = self.dependencies.host.as_ref() {
            let persisted = self
                .dependencies
                .store
                .append_attributed_events(
                    session_id,
                    host,
                    &interaction_id,
                    &[(WIRE_EVENT_TYPE.to_owned(), user_payload)],
                    now_ms,
                )
                .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;
            for event in &persisted {
                self.dependencies.stream_bridge.publish_for_interaction(
                    &interaction_id,
                    event,
                    &event.cursor(),
                );
            }
        }
        Ok(interaction_id.as_str().to_owned())
    }

    pub(super) fn emit_voice_front_delta_inner(
        &self,
        session_id: &DaemonSessionId,
        interaction_id: &str,
        delta: &str,
    ) {
        if delta.is_empty() {
            return;
        }
        let Ok(iid) = InteractionId::new(interaction_id) else {
            return;
        };
        static NEXT_VOICE_DELTA_SEQ: AtomicU64 = AtomicU64::new(1);
        let now_ms = self.dependencies.clock.now_ms();
        let seq = NEXT_VOICE_DELTA_SEQ.fetch_add(1, Ordering::Relaxed);
        let envelope = WireEventEnvelope {
            schema_version: WireSchemaVersion::default(),
            event_id: WireCorrelationId(format!("voice-delta:{interaction_id}:{now_ms}:{seq}")),
            correlation_id: WireCorrelationId(interaction_id.to_owned()),
            session: WireSessionRef {
                session_id: session_id.as_str().to_owned(),
                run_id: None,
                parent_session_id: None,
            },
            sequence: 0,
            recorded_at_ms: i64::try_from(now_ms).unwrap_or(i64::MAX),
            kind: WireEventKind::AssistantMessage(WireAssistantMessage {
                part_id: format!("assistant:voice:{interaction_id}"),
                message_id: format!("assistant-voice:{interaction_id}"),
                content: delta.to_owned(),
                delta: true,
            }),
        };
        let Ok(runtime_event) = wire_event_to_runtime_event(&envelope) else {
            return;
        };
        let Ok(payload_json) = annotate_interaction_id(&runtime_event.payload_json, &iid) else {
            return;
        };
        self.dependencies
            .stream_bridge
            .publish_live(&LiveStreamEvent {
                session_id: session_id.clone(),
                interaction_id: iid,
                event_type: WIRE_EVENT_TYPE.to_owned(),
                payload_json,
            });
    }

    pub(super) fn complete_voice_front_turn_inner(
        &self,
        session_id: &DaemonSessionId,
        interaction_id: &str,
        final_text: &str,
    ) -> Result<(), GatewayKernelError> {
        let iid = InteractionId::new(interaction_id)
            .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;
        let now_ms = self.dependencies.clock.now_ms();
        let envelope = WireEventEnvelope {
            schema_version: WireSchemaVersion::default(),
            event_id: WireCorrelationId(format!("voice-final:{interaction_id}")),
            correlation_id: WireCorrelationId(interaction_id.to_owned()),
            session: WireSessionRef {
                session_id: session_id.as_str().to_owned(),
                run_id: None,
                parent_session_id: None,
            },
            sequence: 0,
            recorded_at_ms: i64::try_from(now_ms).unwrap_or(i64::MAX),
            kind: WireEventKind::AssistantMessage(WireAssistantMessage {
                part_id: format!("assistant:voice:{interaction_id}"),
                message_id: format!("assistant-voice:{interaction_id}"),
                content: final_text.to_owned(),
                delta: false,
            }),
        };
        let runtime_event =
            wire_event_to_runtime_event(&envelope).map_err(GatewayKernelError::Ingress)?;
        let assistant_payload = annotate_interaction_id(&runtime_event.payload_json, &iid)?;
        let completed_payload = serde_json::json!({
            "actionId": interaction_id,
            "kind": "voice_front_turn",
            "interactionId": interaction_id,
            "response": final_text,
            "status": "understood",
            // 前脑轮不调用工具，但必须写成空数组：逐轮事实投影靠这个键存不存在区分
            // 「本轮零工具」与「老记录缺该字段」，缺键会让它回扫最多 4000 帧事件日志。
            "toolNames": [],
        })
        .to_string();
        // 与正常轮次一致写入 `turn_metrics`：缺它会让含前脑轮次的会话历史页退回事件日志尾扫。
        let started_ms = self
            .dependencies
            .store
            .get_interaction(&iid)
            .ok()
            .flatten()
            .map_or(now_ms, |record| record.received_at_ms);
        let active_ms = now_ms.saturating_sub(started_ms);
        let metrics_payload = serde_json::json!({
            "turnId": interaction_id,
            "toolCalls": 0,
            "activeMs": active_ms,
            "providerDurationMs": active_ms,
            "toolMs": 0,
            "inputTokens": 0,
            "outputTokens": 0,
            "reasoningTokens": 0,
            "cacheReadTokens": 0,
            "cacheWriteTokens": 0,
            "backgroundJobsStarted": 0,
            "backgroundJobsRunning": 0,
        })
        .to_string();

        if let Some(host) = self.dependencies.host.as_ref() {
            let persisted = self
                .dependencies
                .store
                .append_attributed_events(
                    session_id,
                    host,
                    &iid,
                    &[
                        (WIRE_EVENT_TYPE.to_owned(), assistant_payload),
                        (TURN_COMPLETED_EVENT.to_owned(), completed_payload),
                        ("turn_metrics".to_owned(), metrics_payload),
                    ],
                    now_ms,
                )
                .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;
            for event in &persisted {
                self.dependencies.stream_bridge.publish_for_interaction(
                    &iid,
                    event,
                    &event.cursor(),
                );
            }
        }
        let _ = self.dependencies.store.settle_dispatch(
            &iid,
            axon_session::DispatchTerminalKind::Understood,
            now_ms,
        );
        self.dependencies.stream_bridge.publish_interaction_status(
            session_id,
            &iid,
            InteractionStatus::Understood,
        );
        Ok(())
    }

    pub(super) fn workspace_root_inner(&self, workspace_id: &str) -> Option<String> {
        let wid = axon_domain::WorkspaceId::new(workspace_id.trim().to_owned()).ok()?;
        self.dependencies
            .store
            .get_workspace(&wid)
            .ok()
            .flatten()
            .map(|workspace| workspace.workspace_root)
    }
}

fn annotate_interaction_id(
    payload_json: &str,
    interaction_id: &InteractionId,
) -> Result<String, GatewayKernelError> {
    let mut value: serde_json::Value = serde_json::from_str(payload_json)
        .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "interactionId".to_owned(),
            serde_json::Value::String(interaction_id.as_str().to_owned()),
        );
    }
    serde_json::to_string(&value).map_err(|error| GatewayKernelError::Ingress(error.to_string()))
}
