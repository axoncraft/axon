//! WebSocket 侧的会话通知订阅装配。
//!
//! 与轮次头订阅同一形态：按前缀 `session-notifications:<sessionId>` 分派，
//! 校验、起转发线程、登记、回显 `subscribed` 的流程一致；差别只在请求类型与
//! 事件流来源（通知差分流的首帧自带历史）。

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tokio::sync::mpsc;

use super::gateway_kernel::{GatewayContext, GatewaySessionNotificationsRequest};
use super::gateway_websocket::{
    GatewayWsSocket, SubscriptionEntry, Subscriptions, TaggedEvent, forward_events,
    subscription_error_json,
};

/// 会话通知订阅的标识前缀。
pub(super) const NOTIFICATIONS_PREFIX: &str = "session-notifications:";

/// 命中通知前缀时返回目标会话标识；其它订阅前缀一律不命中。
pub(super) fn notifications_target(subscribe_id: &str) -> Option<&str> {
    subscribe_id
        .strip_prefix(NOTIFICATIONS_PREFIX)
        .filter(|rest| !rest.is_empty())
}

/// 装配一条会话通知订阅：建流、起转发线程、登记并回显确认。
///
/// 被拒时先回订阅级错误帧再返回，连接与其它订阅不受影响。
pub(super) async fn handle_subscribe(
    context: &GatewayContext,
    subscribe_id: &str,
    workspace_id: &str,
    session_id: &str,
    event_sender: &mpsc::Sender<TaggedEvent>,
    subscriptions: &mut Subscriptions,
    socket: &mut GatewayWsSocket,
) -> Result<bool, String> {
    let request = GatewaySessionNotificationsRequest {
        workspace_id: workspace_id.to_owned(),
        session_id: session_id.to_owned(),
    };
    let subscribe_context = context.clone();
    let stream = match tokio::task::spawn_blocking(move || {
        subscribe_context.subscribe_session_notifications(request)
    })
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            axon_logger::warning(&format!(
                "[gateway-ws] 通知订阅被拒 id={subscribe_id} 原因={error:?}"
            ));
            socket
                .send_text(subscription_error_json(
                    "subscription_rejected",
                    Some(subscribe_id),
                ))
                .await?;
            return Ok(true);
        }
        Err(_) => {
            socket
                .send_text(subscription_error_json(
                    "subscription_rejected",
                    Some(subscribe_id),
                ))
                .await?;
            return Ok(true);
        }
    };
    let baseline = stream.subscription_baseline();
    let thread_sender = event_sender.clone();
    let shutdown = Arc::new(AtomicBool::new(false));
    let thread_shutdown = Arc::clone(&shutdown);
    let tag = subscribe_id.to_owned();
    let thread = match std::thread::Builder::new()
        .name(format!(
            "axon-ws-notify-{}",
            subscribe_id.chars().take(24).collect::<String>()
        ))
        .spawn(move || forward_events(&tag, stream, thread_sender, thread_shutdown))
    {
        Ok(thread) => thread,
        Err(error) => {
            axon_logger::warning(&format!(
                "[gateway-ws] 启动通知转发线程失败 id={subscribe_id} 原因={error}"
            ));
            socket
                .send_text(subscription_error_json(
                    "subscription_rejected",
                    Some(subscribe_id),
                ))
                .await?;
            return Ok(true);
        }
    };
    subscriptions.insert(
        subscribe_id.to_owned(),
        SubscriptionEntry {
            thread: Some(thread),
            shutdown,
        },
    );
    axon_logger::info(&format!(
        "[gateway-ws] 通知订阅已建立 id={subscribe_id} baseline={}",
        baseline.is_some()
    ));
    let mut receipt = serde_json::json!({ "type": "subscribed", "subscribeId": subscribe_id });
    if let Some(baseline) = baseline {
        receipt["baseline"] = baseline;
    }
    socket.send_text(receipt.to_string()).await?;
    Ok(true)
}
