//! `/api/v1/mobile/push/ws` 移动端全局实时通知流 WebSocket 入口。
//!
//! 仅接收 `Authorization: Bearer <token>` 握手头（不支持查询串 token），
//! 建连后按 `afterSeq` 顺序补发信箱中的未过期通知，并持续推送新到达条目与响应应用层 `ping`。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Uri};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast;

use super::gateway_http_response::{from_extension, json_error};
use super::gateway_http_routes::identify_header_async;
use super::{GatewayHttpState, WsSessionGuard};
use crate::infrastructure::gateway_auth::{GatewayIdentity, GatewayKeyStore, now_ms};
use crate::infrastructure::gateway_http_handler::GatewayHttpResponse;
use crate::infrastructure::gateway_websocket::{MAX_WS_FRAME_BYTES, MAX_WS_MESSAGE_BYTES};
use crate::infrastructure::mobile_push_dispatcher::MobilePushDispatcher;
use crate::infrastructure::mobile_push_inbox::{
    MAX_INBOX_ITEMS, MobilePushInbox, MobilePushInboxItem,
};

const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum PushWsClientFrame {
    Ping {
        #[serde(default, rename = "atMs")]
        at_ms: Option<u64>,
    },
}

/// `/api/v1/mobile/push/ws` HTTP 升级入口。
pub(super) async fn mobile_push_ws(
    State(state): State<Arc<GatewayHttpState>>,
    headers: HeaderMap,
    uri: Uri,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let identity = match identify_header_async(&state, &headers).await {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let after_seq = match parse_after_seq(uri.query()) {
        Ok(seq) => seq,
        Err(message) => {
            return from_extension(GatewayHttpResponse::error(
                400,
                "invalid_query",
                &message,
                None,
            ));
        }
    };
    let Some(dispatcher) = state.mobile_push_dispatcher.as_ref().map(Arc::clone) else {
        return json_error(503, "push_inbox_unavailable");
    };
    if !dispatcher.enabled() {
        return from_extension(GatewayHttpResponse::json(
            409,
            &json!({
                "error": "push_disabled",
                "message": "服务端移动端离线推送未开启",
            }),
        ));
    }
    let Some(inbox) = dispatcher.inbox().map(Arc::clone) else {
        return json_error(503, "push_inbox_unavailable");
    };
    let key_store = state.context.key_store();

    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(rejection) => return rejection.into_response(),
    };
    let stop = Arc::clone(&state.stop);
    let session_guard = WsSessionGuard::enter(&state);
    upgrade
        .max_frame_size(MAX_WS_FRAME_BYTES)
        .max_message_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            let _session_guard = session_guard;
            serve_mobile_push_ws(
                socket, dispatcher, inbox, key_store, identity, after_seq, stop,
            )
            .await;
        })
}

fn parse_after_seq(query: Option<&str>) -> Result<u64, String> {
    let Some(raw_query) = query.filter(|q| !q.is_empty()) else {
        return Ok(0);
    };
    for (key, value) in url::form_urlencoded::parse(raw_query.as_bytes()) {
        if key == "afterSeq" {
            return value
                .trim()
                .parse::<u64>()
                .map_err(|_| "afterSeq 必须为非负整数".to_owned());
        }
    }
    Ok(0)
}

async fn serve_mobile_push_ws(
    mut socket: WebSocket,
    dispatcher: Arc<MobilePushDispatcher>,
    inbox: Arc<MobilePushInbox>,
    key_store: Option<Arc<GatewayKeyStore>>,
    identity: GatewayIdentity,
    after_seq: u64,
    stop: Arc<AtomicBool>,
) {
    let actor_key_id = match &identity {
        GatewayIdentity::SuperAdmin => None,
        GatewayIdentity::Key { id, .. } => Some(id.as_str()),
    };

    if !is_identity_active(key_store.as_deref(), actor_key_id) {
        send_unauthorized_and_close(&mut socket).await;
        return;
    }

    // 必须先订阅广播再读取历史快照，确保交接窗口内不漏任何通知帧。
    let mut rx = inbox.subscribe();
    let (_, initial_items) = inbox.list_after(after_seq, MAX_INBOX_ITEMS, actor_key_id);
    let mut last_sent_seq = after_seq;
    for item in initial_items {
        if !send_notice(&mut socket, &item).await {
            return;
        }
        last_sent_seq = last_sent_seq.max(item.seq);
    }

    let mut status_tick = tokio::time::interval(STATUS_POLL_INTERVAL);
    status_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // 跳过立即触发的首拍，避免刚建连即多做一次检查。
    let _ = status_tick.tick().await;

    loop {
        tokio::select! {
            _ = status_tick.tick() => {
                if stop.load(Ordering::Acquire) {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
                if !is_identity_active(key_store.as_deref(), actor_key_id) {
                    send_unauthorized_and_close(&mut socket).await;
                    break;
                }
                if !dispatcher.enabled() {
                    let err_payload = json!({
                        "type": "error",
                        "code": "push_disabled",
                        "error": "服务端移动端离线推送已关闭",
                    })
                    .to_string();
                    let _ = socket.send(Message::Text(err_payload.into())).await;
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
            }
            broadcast_msg = rx.recv() => {
                match broadcast_msg {
                    Ok(record) => {
                        if !is_identity_active(key_store.as_deref(), actor_key_id) {
                            send_unauthorized_and_close(&mut socket).await;
                            break;
                        }
                        if MobilePushInbox::is_visible_to(&record, actor_key_id)
                            && record.item.seq > last_sent_seq
                        {
                            if !send_notice(&mut socket, &record.item).await {
                                break;
                            }
                            last_sent_seq = last_sent_seq.max(record.item.seq);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let (_, missed) = inbox.list_after(last_sent_seq, MAX_INBOX_ITEMS, actor_key_id);
                        for item in missed {
                            if item.seq > last_sent_seq {
                                if !send_notice(&mut socket, &item).await {
                                    return;
                                }
                                last_sent_seq = last_sent_seq.max(item.seq);
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                }
            }
            inbound = socket.recv() => {
                match inbound {
                    Some(Ok(Message::Text(text))) => {
                        if !handle_client_text(&mut socket, &inbox, text.as_str()).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Binary(_))) => {
                        let err = json!({
                            "type": "error",
                            "code": "text_message_required",
                            "error": "仅支持文本控制帧",
                        })
                        .to_string();
                        if socket.send(Message::Text(err.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        if socket.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                }
            }
        }
    }
}

fn is_identity_active(key_store: Option<&GatewayKeyStore>, actor_key_id: Option<&str>) -> bool {
    match (key_store, actor_key_id) {
        (Some(store), Some(key_id)) => store.is_key_active(key_id),
        _ => true,
    }
}

async fn send_unauthorized_and_close(socket: &mut WebSocket) {
    let err_payload = json!({
        "type": "error",
        "code": "unauthorized",
        "error": "当前网关密钥已失效或被吊销",
    })
    .to_string();
    let _ = socket.send(Message::Text(err_payload.into())).await;
    let _ = socket.send(Message::Close(None)).await;
}

async fn send_notice(socket: &mut WebSocket, item: &MobilePushInboxItem) -> bool {
    let payload = json!({
        "type": "notice",
        "notice": item,
    })
    .to_string();
    socket.send(Message::Text(payload.into())).await.is_ok()
}

async fn handle_client_text(socket: &mut WebSocket, inbox: &MobilePushInbox, raw: &str) -> bool {
    match serde_json::from_str::<PushWsClientFrame>(raw) {
        Ok(PushWsClientFrame::Ping { at_ms }) => {
            let reply = json!({
                "type": "pong",
                "latestSeq": inbox.latest_seq(),
                "serverAtMs": now_ms(),
                "echoAtMs": at_ms,
            })
            .to_string();
            socket.send(Message::Text(reply.into())).await.is_ok()
        }
        Err(_) => {
            let err = json!({
                "type": "error",
                "code": "invalid_frame",
                "error": "无效的控制帧",
            })
            .to_string();
            socket.send(Message::Text(err.into())).await.is_ok()
        }
    }
}
