//! 移动端全局实时通知流消费者与增量补偿同步器。
//!
//! 负责直连 HTTPS/WS 与 `axon-tunnel://` 穿透隧道双模连接 `/api/v1/mobile/push/ws`，
//! 维护 50 秒应用层 `ping`/`pong` 保活与 90 秒死连接判定、指数退避重连，以及
//! WorkManager 触发的 `/api/v1/mobile/push/inbox` 增量对齐逻辑。

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::Message;

use crate::mobile_push::{MobilePushInboxItem, PushInboxError, fetch_push_inbox};
use crate::mobile_push_state::MobilePushCursorStore;

/// 服务端移动端全局通知流相对路径。
pub const PUSH_WS_PATH: &str = "/api/v1/mobile/push/ws";

/// 单次 WebSocket 握手建连超时。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);

/// 应用层心跳写入超时（避免半开连接写缓冲区卡死）。
const PING_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// 主动关闭推送长连接的最大等待时长（超时后直接丢弃套接字）。
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// 默认应用层 Ping 心跳周期（50 秒）。
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(50);

/// 默认无服务端响应断流判定上限（90 秒）。
pub const DEFAULT_PONG_DEADLINE: Duration = Duration::from_secs(90);

/// 断线重连指数退避秒数序列（上限 120 秒）。
pub const BACKOFF_SCHEDULE_SECS: [u64; 6] = [2, 5, 15, 30, 60, 120];

/// 实时推送流运行参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushStreamConfig {
    /// 握手超时时间。
    pub connect_timeout: Duration,
    /// 应用层 `ping` 心跳发送周期。
    pub ping_interval: Duration,
    /// 连续未收到服务端帧或 `pong` 的断流判定时长。
    pub pong_deadline: Duration,
}

impl PushStreamConfig {
    /// 生产默认配置（建连 12s、心跳 50s、90s 判死）。
    #[must_use]
    pub const fn production() -> Self {
        Self {
            connect_timeout: CONNECT_TIMEOUT,
            ping_interval: DEFAULT_PING_INTERVAL,
            pong_deadline: DEFAULT_PONG_DEADLINE,
        }
    }
}

impl Default for PushStreamConfig {
    fn default() -> Self {
        Self::production()
    }
}

/// 根据连续失败次数计算下次退避等待时长（`2s -> 5s -> 15s -> 30s -> 60s -> 120s`）。
#[must_use]
pub fn backoff_duration(consecutive_failures: u32) -> Duration {
    let idx = usize::try_from(consecutive_failures.saturating_sub(1))
        .unwrap_or(BACKOFF_SCHEDULE_SECS.len() - 1)
        .min(BACKOFF_SCHEDULE_SECS.len() - 1);
    Duration::from_secs(BACKOFF_SCHEDULE_SECS[idx])
}

/// 单次长连接会话结束原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushWsSessionOutcome {
    /// 服务端 `remote.push.enabled` 关闭（HTTP 409 或运行中 `push_disabled` 错误帧）。
    PushDisabled,
    /// 网关凭据失效或被拒绝（HTTP 401 / 403 或 `unauthorized` 错误帧）。
    Unauthorized,
    /// 被本地生命周期或策略切换主动取消。
    Cancelled,
    /// 连接断开或心跳超时，可按策略决定退避重连。
    Disconnected(String),
}

/// `/api/v1/mobile/push/inbox` 增量补偿拉取结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushInboxSyncOutcome {
    /// 本次拉取成功完成。
    Synced {
        /// 服务端本次返回的条目数。
        received: usize,
        /// 经本地去重窗口过滤后新消费的条目数。
        newly_seen: usize,
        /// 服务端返回的最新序号。
        latest_seq: u64,
    },
    /// 服务端关闭了离线推送（HTTP 409 `push_disabled`）。
    PushDisabled,
    /// 网关鉴权失败（HTTP 401 / 403）。
    Unauthorized,
    /// 网络或响应体错误，适合稍后重试。
    Transport(String),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum PushWsServerFrame {
    Notice {
        notice: MobilePushInboxItem,
    },
    Pong {
        #[serde(default, rename = "latestSeq")]
        _latest_seq: u64,
    },
    Error {
        code: String,
        #[serde(default)]
        error: String,
    },
    #[serde(other)]
    Other,
}

enum TransportStream {
    Direct(
        Box<
            tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
        >,
    ),
    Tunnel(crate::transport::TunnelWebSocketStream),
}

enum TransportRecv {
    Text(String),
    Heartbeat,
    Closed,
    Err(String),
}

impl TransportStream {
    async fn send_text(&mut self, text: String) -> Result<(), String> {
        match self {
            Self::Direct(ws) => ws
                .send(Message::Text(text.into()))
                .await
                .map_err(|error| format!("发送推送保活帧失败：{error}")),
            Self::Tunnel(ws) => ws.send_text(text).await,
        }
    }

    async fn close(&mut self) {
        match self {
            Self::Direct(ws) => {
                let _ = ws.send(Message::Close(None)).await;
            }
            Self::Tunnel(ws) => ws.close().await,
        }
    }

    async fn close_with_timeout(&mut self) {
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, self.close()).await;
    }

    async fn recv_next(&mut self) -> TransportRecv {
        match self {
            Self::Direct(ws) => match ws.next().await {
                Some(Ok(Message::Text(text))) => TransportRecv::Text(text.to_string()),
                Some(Ok(Message::Pong(_) | Message::Ping(_) | Message::Frame(_))) => {
                    TransportRecv::Heartbeat
                }
                Some(Ok(Message::Binary(_) | Message::Close(_))) | None => TransportRecv::Closed,
                Some(Err(error)) => TransportRecv::Err(format!("推送流读取失败：{error}")),
            },
            Self::Tunnel(ws) => match ws.recv().await {
                Some(crate::transport::TunnelWsFrame::Text(text)) => TransportRecv::Text(text),
                Some(crate::transport::TunnelWsFrame::Binary(_)) => TransportRecv::Heartbeat,
                Some(crate::transport::TunnelWsFrame::Closed) | None => TransportRecv::Closed,
            },
        }
    }
}

/// 建立并消费一次 `/api/v1/mobile/push/ws?afterSeq=<n>` 实时通知长连接。
///
/// 建连后先接收服务端按 `after_seq` 补发的历史通知，随后持续接收实时通知并按
/// `config.ping_interval` 发送应用层 `ping`；若超过 `config.pong_deadline` 未收到
/// 任何服务端响应，则主动断流并返回 [`PushWsSessionOutcome::Disconnected`]。
pub async fn run_push_ws_session<F>(
    ws_base: &str,
    token: Option<&str>,
    after_seq: u64,
    config: PushStreamConfig,
    mut cancel_rx: watch::Receiver<bool>,
    mut on_notice: F,
) -> PushWsSessionOutcome
where
    F: FnMut(MobilePushInboxItem),
{
    if *cancel_rx.borrow() {
        return PushWsSessionOutcome::Cancelled;
    }

    let path = format!("{PUSH_WS_PATH}?afterSeq={after_seq}");
    let mut stream = match connect_stream(ws_base, &path, token, config, &mut cancel_rx).await {
        Ok(stream) => stream,
        Err(outcome) => return outcome,
    };

    let watchdog_step = (config.pong_deadline / 3)
        .max(Duration::from_millis(20))
        .min(Duration::from_secs(5));

    let mut ping_ticker = tokio::time::interval(config.ping_interval);
    ping_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let _ = ping_ticker.tick().await;

    let mut watchdog_ticker = tokio::time::interval(watchdog_step);
    watchdog_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let _ = watchdog_ticker.tick().await;

    let mut last_server_activity = Instant::now();

    loop {
        tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    stream.close_with_timeout().await;
                    return PushWsSessionOutcome::Cancelled;
                }
            }
            _ = ping_ticker.tick() => {
                let payload = json!({
                    "type": "ping",
                    "atMs": now_unix_ms(),
                })
                .to_string();
                match tokio::time::timeout(PING_WRITE_TIMEOUT, stream.send_text(payload)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => return PushWsSessionOutcome::Disconnected(err),
                    Err(_) => {
                        stream.close_with_timeout().await;
                        return PushWsSessionOutcome::Disconnected("发送推送保活帧超时".to_owned());
                    }
                }
            }
            _ = watchdog_ticker.tick() => {
                if last_server_activity.elapsed() >= config.pong_deadline {
                    stream.close_with_timeout().await;
                    return PushWsSessionOutcome::Disconnected(format!(
                        "心跳超时（{} 秒未收到 pong）",
                        config.pong_deadline.as_secs()
                    ));
                }
            }
            inbound = stream.recv_next() => {
                match inbound {
                    TransportRecv::Text(text) => {
                        last_server_activity = Instant::now();
                        if let Some(outcome) = handle_server_frame(&text, &mut on_notice) {
                            stream.close_with_timeout().await;
                            return outcome;
                        }
                    }
                    TransportRecv::Heartbeat => {
                        last_server_activity = Instant::now();
                    }
                    TransportRecv::Closed => {
                        return PushWsSessionOutcome::Disconnected("推送流连接已关闭".to_owned());
                    }
                    TransportRecv::Err(err) => {
                        return PushWsSessionOutcome::Disconnected(err);
                    }
                }
            }
        }
    }
}

async fn connect_stream(
    ws_base: &str,
    path: &str,
    token: Option<&str>,
    config: PushStreamConfig,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<TransportStream, PushWsSessionOutcome> {
    if ws_base.starts_with(crate::connection::endpoint::TUNNEL_SCHEME_PREFIX) {
        let connect_fut =
            crate::transport::open_active_tunnel_websocket(path, token, config.connect_timeout);
        tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    return Err(PushWsSessionOutcome::Cancelled);
                }
                Err(PushWsSessionOutcome::Cancelled)
            }
            res = connect_fut => {
                match res {
                    Ok(ws) => Ok(TransportStream::Tunnel(ws)),
                    Err(error) => Err(classify_tunnel_error(&error)),
                }
            }
        }
    } else {
        let request = build_direct_request(ws_base, path, token)
            .map_err(PushWsSessionOutcome::Disconnected)?;
        let connector = match crate::connection::tls::platform_client_config() {
            Ok(cfg) => tokio_tungstenite::Connector::Rustls(cfg),
            Err(err) => return Err(PushWsSessionOutcome::Disconnected(err)),
        };
        let connect_fut = tokio::time::timeout(
            config.connect_timeout,
            tokio_tungstenite::connect_async_tls_with_config(request, None, false, Some(connector)),
        );
        tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    return Err(PushWsSessionOutcome::Cancelled);
                }
                Err(PushWsSessionOutcome::Cancelled)
            }
            res = connect_fut => {
                match res {
                    Ok(Ok((ws, _))) => Ok(TransportStream::Direct(Box::new(ws))),
                    Ok(Err(error)) => Err(classify_direct_ws_error(&error)),
                    Err(_) => Err(PushWsSessionOutcome::Disconnected("连接全局推送流超时".to_owned())),
                }
            }
        }
    }
}

fn build_direct_request(
    ws_base: &str,
    path: &str,
    token: Option<&str>,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, String> {
    let url = format!("{}{path}", ws_base.trim().trim_end_matches('/'));
    let mut request = url
        .into_client_request()
        .map_err(|error| format!("构造推送流地址失败：{error}"))?;
    if let Some(token) = token.map(str::trim).filter(|val| !val.is_empty()) {
        let value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "网关凭据含非法字符".to_owned())?;
        request.headers_mut().insert("authorization", value);
    }
    Ok(request)
}

fn classify_direct_ws_error(error: &tokio_tungstenite::tungstenite::Error) -> PushWsSessionOutcome {
    if let tokio_tungstenite::tungstenite::Error::Http(resp) = error {
        return match resp.status().as_u16() {
            409 => PushWsSessionOutcome::PushDisabled,
            401 | 403 => PushWsSessionOutcome::Unauthorized,
            status => PushWsSessionOutcome::Disconnected(format!("推送流握手失败：HTTP {status}")),
        };
    }
    PushWsSessionOutcome::Disconnected(format!("推送流不可达：{error}"))
}

fn classify_tunnel_error(error: &crate::transport::TransportError) -> PushWsSessionOutcome {
    let message = match error {
        crate::transport::TransportError::Timeout { message, .. }
        | crate::transport::TransportError::Unreachable { message, .. }
        | crate::transport::TransportError::BodyRead { message } => message.as_str(),
    };
    if message.contains("HTTP 409") || message.contains("push_disabled") {
        return PushWsSessionOutcome::PushDisabled;
    }
    if message.contains("拒绝访问") || message.contains("HTTP 401") || message.contains("HTTP 403")
    {
        return PushWsSessionOutcome::Unauthorized;
    }
    PushWsSessionOutcome::Disconnected(message.to_owned())
}

fn handle_server_frame<F>(raw: &str, on_notice: &mut F) -> Option<PushWsSessionOutcome>
where
    F: FnMut(MobilePushInboxItem),
{
    match serde_json::from_str::<PushWsServerFrame>(raw) {
        Ok(PushWsServerFrame::Notice { notice }) => {
            on_notice(notice);
            None
        }
        Ok(PushWsServerFrame::Pong { .. } | PushWsServerFrame::Other) => None,
        Ok(PushWsServerFrame::Error { code, error }) => match code.as_str() {
            "push_disabled" => Some(PushWsSessionOutcome::PushDisabled),
            "unauthorized" => Some(PushWsSessionOutcome::Unauthorized),
            _ => {
                if error.is_empty() {
                    None
                } else {
                    Some(PushWsSessionOutcome::Disconnected(format!(
                        "推送流服务端错误：{code}（{error}）"
                    )))
                }
            }
        },
        Err(error) => {
            eprintln!("WARNING: 解析推送流消息失败：{error}");
            None
        }
    }
}

/// 按当前档案游标向 `/api/v1/mobile/push/inbox` 拉取一次增量通知并完成持久化去重。
pub fn sync_push_inbox_once<F>(
    base_url: &str,
    token: Option<&str>,
    profile_id: &str,
    cursor_store: &MobilePushCursorStore,
    mut on_new_notice: F,
) -> PushInboxSyncOutcome
where
    F: FnMut(&MobilePushInboxItem),
{
    let after_seq = cursor_store.last_acked_seq(profile_id);
    match fetch_push_inbox(base_url, token, after_seq, 50) {
        Ok(response) => {
            if !response.push_enabled {
                return PushInboxSyncOutcome::PushDisabled;
            }
            let received = response.items.len();
            let mut newly_seen = 0_usize;
            for item in &response.items {
                if cursor_store.record_consumed(profile_id, Some(item.seq), &item.notice_id) {
                    newly_seen += 1;
                    on_new_notice(item);
                }
            }
            cursor_store.advance_seq(profile_id, response.latest_seq);
            PushInboxSyncOutcome::Synced {
                received,
                newly_seen,
                latest_seq: response.latest_seq,
            }
        }
        Err(PushInboxError::PushDisabled) => PushInboxSyncOutcome::PushDisabled,
        Err(PushInboxError::Unauthorized) => PushInboxSyncOutcome::Unauthorized,
        Err(PushInboxError::Transport(msg)) => PushInboxSyncOutcome::Transport(msg),
        Err(PushInboxError::Http { status, body }) => {
            PushInboxSyncOutcome::Transport(format!("HTTP {status}：{body}"))
        }
    }
}

fn now_unix_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "mobile_push_stream_tests.rs"]
mod tests;
