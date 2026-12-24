//! 网关传输端口抽象：屏蔽直连 HTTP/WS 与加密穿透隧道的底层差异。
//!
//! 默认传输实现 [`RoutingGatewayTransport`] 根据目标端点自动分流：
//! - `http://` / `https://`：走 [`DirectHttpWsTransport`]（`ureq` + 操作系统根证书校验）；
//! - `axon-tunnel://`：复用当前激活穿透档案的 [`TunnelTransport`]（Noise_IK + Relay/P2P）。

/// 加密穿透传输客户端实现。
pub mod tunnel_client;
mod tunnel_handshake;
mod tunnel_mux;
mod tunnel_p2p;
mod tunnel_websocket;

use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use crate::connection::endpoint;
use crate::connection::profile::EndpointSpec;

pub use tunnel_client::{TunnelClientConfig, TunnelLinkMode, TunnelLinkStatus, TunnelTransport};
pub use tunnel_websocket::{
    TunnelWebSocketReceiver, TunnelWebSocketSender, TunnelWebSocketStream, TunnelWsFrame,
};

/// 传输层错误分类，供探活与网关动词层按不同修复动作翻译文案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// 请求在预算内没有完成（慢或排队）。
    Timeout {
        /// 是否发生在连接建立握手阶段。
        connect_phase: bool,
        /// 中文诊断详情。
        message: String,
    },
    /// 连接不可达、TLS 握手 / TOFU 指纹校验失败或协议错误。
    Unreachable {
        /// 是否属于 TLS 证书或宿主机公钥指纹校验失败。
        certificate: bool,
        /// 中文诊断详情。
        message: String,
    },
    /// 网关已应答但响应体读取失败。
    BodyRead {
        /// 中文诊断详情。
        message: String,
    },
}

/// 客户端到 Axon Daemon 网关的统一传输端口。
pub trait GatewayTransport: Send + Sync {
    /// 传输类型标签，用于诊断输出（例如 `"direct"`、`"tunnel"`、`"routing"`）。
    fn kind(&self) -> &'static str;

    /// 发起一次带 Bearer 鉴权的 GET 请求，返回状态码与响应正文。
    ///
    /// # Errors
    ///
    /// 传输不可达、超时或读体失败时返回 [`TransportError`]。
    fn get(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError>;

    /// 发起一次带 Bearer 鉴权的 JSON POST 请求。
    ///
    /// # Errors
    ///
    /// 传输不可达、超时或读体失败时返回 [`TransportError`]。
    fn post_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError>;

    /// 发起一次带 Bearer 鉴权的 JSON PUT 请求。
    ///
    /// # Errors
    ///
    /// 传输不可达、超时或读体失败时返回 [`TransportError`]。
    fn put_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError>;

    /// 发起一次带 Bearer 鉴权的 JSON PATCH 请求。
    ///
    /// # Errors
    ///
    /// 传输不可达、超时或读体失败时返回 [`TransportError`]。
    fn patch_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError>;

    /// 发起一次带 Bearer 鉴权的 DELETE 请求。
    ///
    /// # Errors
    ///
    /// 传输不可达、超时或读体失败时返回 [`TransportError`]。
    fn delete(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError>;

    /// 发起一次带 Bearer 鉴权的二进制请求体 POST（multipart 附件上传等非 JSON 载荷）。
    ///
    /// 默认实现直接拒绝：只有真正支持字节体的传输才覆盖它，避免调用方把必然失败的
    /// 请求发出去。
    ///
    /// # Errors
    ///
    /// 传输不可达、超时、读体失败，或该传输不支持二进制请求体。
    fn post_bytes(
        &self,
        _url: &str,
        _token: Option<&str>,
        _content_type: &str,
        _body: &[u8],
        _timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        Err(TransportError::Unreachable {
            certificate: false,
            message: "当前传输不支持二进制请求体".to_owned(),
        })
    }
}

/// 默认直连 HTTP/WS 传输实现：使用 `ureq` 与操作系统根证书库。
#[derive(Debug, Default)]
pub struct DirectHttpWsTransport;

/// 网关响应体的客户端读体上限。
///
/// `ureq` 的 `read_to_string()` 默认只读 10 MiB，历史帧页或工作区大响应一旦
/// 超过就直接报「读取网关响应失败」。这里显式放宽到 64 MiB：服务端单页已按
/// 4 MiB 预算封页，该余量同时覆盖渐进升级期旧网关尚未字节封页时的单页响应。
const MAX_GATEWAY_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;

impl DirectHttpWsTransport {
    fn map_ureq_error(error: &ureq::Error, rejected_hint: bool) -> TransportError {
        match error {
            ureq::Error::Timeout(ureq::Timeout::Connect) => TransportError::Timeout {
                connect_phase: true,
                message: format!("网关不可达：{error}"),
            },
            ureq::Error::Timeout(_) | ureq::Error::BodyStalled => TransportError::Timeout {
                connect_phase: false,
                message: format!("网关响应超时：{error}"),
            },
            ureq::Error::Tls(reason) => TransportError::Unreachable {
                certificate: true,
                message: format!("证书有问题：{reason}"),
            },
            ureq::Error::TlsRequired => TransportError::Unreachable {
                certificate: true,
                message: "证书有问题：该地址要求 TLS，但地址写的是明文 http".to_owned(),
            },
            ureq::Error::Io(io_error)
                if matches!(
                    io_error.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                TransportError::Timeout {
                    connect_phase: false,
                    message: format!("网关响应超时：{io_error}"),
                }
            }
            other => {
                let text = other.to_string();
                let lowered = text.to_ascii_lowercase();
                let certificate = lowered.contains("certificate") || lowered.contains("tls");
                let message = if rejected_hint {
                    format!("网关不可达或拒绝请求：{other}")
                } else {
                    format!("网关不可达：{other}")
                };
                TransportError::Unreachable {
                    certificate,
                    message,
                }
            }
        }
    }

    fn read_response(
        result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
        rejected_hint: bool,
    ) -> Result<(u16, String), TransportError> {
        match result {
            Ok(response) => {
                let status = response.status().as_u16();
                let mut response_body = response.into_body();
                let body = response_body
                    .with_config()
                    .limit(MAX_GATEWAY_RESPONSE_BYTES)
                    .lossy_utf8(true)
                    .read_to_string()
                    .map_err(|error| TransportError::BodyRead {
                        message: format!("读取网关响应失败：{error}"),
                    })?;
                Ok((status, body))
            }
            Err(ureq::Error::StatusCode(status)) => Ok((status, String::new())),
            Err(error) => Err(Self::map_ureq_error(&error, rejected_hint)),
        }
    }
}

impl GatewayTransport for DirectHttpWsTransport {
    fn kind(&self) -> &'static str {
        "direct"
    }

    fn get(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let mut request = endpoint::http_agent(timeout)
            .get(url)
            .header("accept", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        Self::read_response(request.call(), false)
    }

    fn post_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let mut request = endpoint::http_agent(timeout)
            .post(url)
            .header("accept", "application/json")
            .header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        Self::read_response(request.send(body), true)
    }

    fn put_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let mut request = endpoint::http_agent(timeout)
            .put(url)
            .header("accept", "application/json")
            .header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        Self::read_response(request.send(body), true)
    }

    fn patch_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let mut request = endpoint::http_agent(timeout)
            .patch(url)
            .header("accept", "application/json")
            .header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        Self::read_response(request.send(body), true)
    }

    fn delete(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let mut request = endpoint::http_agent(timeout)
            .delete(url)
            .header("accept", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        Self::read_response(request.call(), true)
    }

    fn post_bytes(
        &self,
        url: &str,
        token: Option<&str>,
        content_type: &str,
        body: &[u8],
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let mut request = endpoint::http_agent(timeout)
            .post(url)
            .header("accept", "application/json")
            .header("content-type", content_type);
        if let Some(token) = token {
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        Self::read_response(request.send(body), true)
    }
}

/// 按 URL 协议自动路由到直连 HTTP/WS 或缓存穿透隧道的默认传输实现。
#[derive(Debug, Default)]
pub struct RoutingGatewayTransport;

impl GatewayTransport for RoutingGatewayTransport {
    fn kind(&self) -> &'static str {
        "routing"
    }

    fn get(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        if url.starts_with(endpoint::TUNNEL_SCHEME_PREFIX) {
            let client = active_or_create_tunnel_client()?;
            return client.get(url, token, timeout);
        }
        DirectHttpWsTransport.get(url, token, timeout)
    }

    fn post_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        if url.starts_with(endpoint::TUNNEL_SCHEME_PREFIX) {
            let client = active_or_create_tunnel_client()?;
            return client.post_json(url, token, body, timeout);
        }
        DirectHttpWsTransport.post_json(url, token, body, timeout)
    }

    fn put_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        if url.starts_with(endpoint::TUNNEL_SCHEME_PREFIX) {
            let client = active_or_create_tunnel_client()?;
            return client.put_json(url, token, body, timeout);
        }
        DirectHttpWsTransport.put_json(url, token, body, timeout)
    }

    fn patch_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        if url.starts_with(endpoint::TUNNEL_SCHEME_PREFIX) {
            let client = active_or_create_tunnel_client()?;
            return client.patch_json(url, token, body, timeout);
        }
        DirectHttpWsTransport.patch_json(url, token, body, timeout)
    }

    fn delete(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        if url.starts_with(endpoint::TUNNEL_SCHEME_PREFIX) {
            let client = active_or_create_tunnel_client()?;
            return client.delete(url, token, timeout);
        }
        DirectHttpWsTransport.delete(url, token, timeout)
    }

    fn post_bytes(
        &self,
        url: &str,
        token: Option<&str>,
        content_type: &str,
        body: &[u8],
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        if url.starts_with(endpoint::TUNNEL_SCHEME_PREFIX) {
            let client = active_or_create_tunnel_client()?;
            return client.post_bytes(url, token, content_type, body, timeout);
        }
        DirectHttpWsTransport.post_bytes(url, token, content_type, body, timeout)
    }
}

struct CachedTunnelClient {
    config: TunnelClientConfig,
    client: Arc<TunnelTransport>,
}

fn tunnel_cache() -> &'static Mutex<Option<CachedTunnelClient>> {
    static CACHE: OnceLock<Mutex<Option<CachedTunnelClient>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn active_tunnel_config() -> Result<TunnelClientConfig, TransportError> {
    let active =
        crate::connection::runtime()
            .active()
            .ok_or_else(|| TransportError::Unreachable {
                certificate: false,
                message: "当前没有活跃连接档案".to_owned(),
            })?;
    match active.profile.spec {
        EndpointSpec::Tunnel {
            host_public_key,
            host_fingerprint,
            relay_urls,
            p2p_enabled,
            udp_reflect_addr,
            ..
        } => Ok(TunnelClientConfig {
            host_public_key,
            host_fingerprint,
            relay_urls,
            p2p_enabled,
            udp_reflect_addr,
        }),
        _ => Err(TransportError::Unreachable {
            certificate: false,
            message: "当前连接档案不是穿透模式".to_owned(),
        }),
    }
}

fn active_or_create_tunnel_client() -> Result<Arc<TunnelTransport>, TransportError> {
    let config = active_tunnel_config()?;
    let mut guard = tunnel_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = guard.as_ref()
        && existing.config == config
    {
        return Ok(Arc::clone(&existing.client));
    }
    let client = Arc::new(TunnelTransport::new(config.clone()));
    *guard = Some(CachedTunnelClient {
        config,
        client: Arc::clone(&client),
    });
    Ok(client)
}

/// 清理已缓存的全局穿透客户端（切档或测试重置时调用）。
pub fn clear_cached_tunnel_client() {
    let mut guard = tunnel_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = None;
}

/// 读取当前全局缓存穿透客户端的链路观测状态（仅在穿透档案已建连或建连过时有值）。
#[must_use]
pub fn active_tunnel_link_status() -> Option<TunnelLinkStatus> {
    let guard = tunnel_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.as_ref().map(|entry| entry.client.link_status())
}

/// 经当前激活的穿透档案建立多路复用 WebSocket 逻辑流。
///
/// # Errors
///
/// 当前档案非穿透模式、隧道不可达或网关握手拒绝时返回 [`TransportError`]。
pub async fn open_active_tunnel_websocket(
    path: &str,
    token: Option<&str>,
    timeout: Duration,
) -> Result<TunnelWebSocketStream, TransportError> {
    let client = active_or_create_tunnel_client()?;
    client.open_websocket(path, token, timeout).await
}

/// 经当前激活的穿透档案建立实时语音 WebSocket 逻辑流。
///
/// # Errors
///
/// 当前档案非穿透模式、隧道不可达或网关握手拒绝时返回 [`TransportError`]。
pub async fn open_active_tunnel_voice(
    path: &str,
    token: Option<&str>,
    timeout: Duration,
) -> Result<TunnelWebSocketStream, TransportError> {
    let client = active_or_create_tunnel_client()?;
    client.open_voice_websocket(path, token, timeout).await
}

/// 在同步上下文中经当前激活的穿透档案探测一次 WebSocket 逻辑流连通性。
///
/// # Errors
///
/// 握手或穿透建连失败时返回 [`TransportError`]。
pub fn probe_active_tunnel_websocket(
    path: &str,
    token: Option<&str>,
    timeout: Duration,
) -> Result<(), TransportError> {
    let client = active_or_create_tunnel_client()?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let path_owned = path.to_owned();
    let token_owned = token.map(str::to_owned);
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            let _ = tx.send(Err(TransportError::Unreachable {
                certificate: false,
                message: "创建临时探测运行时失败".to_owned(),
            }));
            return;
        };
        let res = rt.block_on(async move {
            let stream = client
                .open_websocket(&path_owned, token_owned.as_deref(), timeout)
                .await?;
            stream.close().await;
            Ok(())
        });
        let _ = tx.send(res);
    });
    match rx.recv_timeout(timeout + Duration::from_millis(200)) {
        Ok(res) => res,
        Err(_) => Err(TransportError::Timeout {
            connect_phase: true,
            message: "探测隧道 WebSocket 超时".to_owned(),
        }),
    }
}

fn transport_slot() -> &'static RwLock<Arc<dyn GatewayTransport>> {
    static SLOT: OnceLock<RwLock<Arc<dyn GatewayTransport>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(Arc::new(RoutingGatewayTransport)))
}

/// 注册当前生效的网关传输实现。
pub fn install_transport(transport: Arc<dyn GatewayTransport>) {
    let mut guard = transport_slot()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = transport;
}

/// 获取当前生效的网关传输实现。
#[must_use]
pub fn active_transport() -> Arc<dyn GatewayTransport> {
    transport_slot()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

#[cfg(test)]
#[path = "transport_read_tests.rs"]
mod read_tests;
