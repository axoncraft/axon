//! MCP HTTP 共享 blocking client。
//!
//! MCP 的 metadata 与 token 请求都指向同一批授权服务器/资源服务器，复用同一 client
//! 可保留连接池与 TLS 会话，避免每次发现或交换 token 都重新握手。调用方按请求覆盖
//! timeout 即可，无需各自构造 client。

use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use axon_domain::{AxonError, AxonResult};
use axon_rustls_provider::ensure_rustls_crypto_provider;

struct CachedMcpClient {
    fingerprint: String,
    result: Result<Arc<reqwest::blocking::Client>, String>,
}

static MCP_HTTP_CLIENT: OnceLock<RwLock<Option<CachedMcpClient>>> = OnceLock::new();

/// metadata 发现类请求的默认超时。
///
/// 这些端点返回静态 JSON，超时过长会让多候选回退路径线性放大延迟；5 秒足以覆盖
/// 跨地域 HTTPS 往返，同时保证候选失败时能快速切换。
pub(crate) const MCP_METADATA_TIMEOUT_SECS: u64 = 5;

/// 返回进程级共享 blocking client。
///
/// # Errors
/// TLS provider 或 client 构造失败时返回错误。
pub(crate) fn shared_http_client() -> AxonResult<Arc<reqwest::blocking::Client>> {
    let snapshot = axon_proxy::ProxySnapshot::cached();
    let cache = MCP_HTTP_CLIENT.get_or_init(|| RwLock::new(None));
    {
        let guard = cache.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.as_ref()
            && entry.fingerprint == snapshot.fingerprint()
        {
            return clone_cached_client(&entry.result);
        }
    }
    let mut guard = cache.write().unwrap_or_else(PoisonError::into_inner);
    let snapshot = axon_proxy::ProxySnapshot::cached();
    let fingerprint = snapshot.fingerprint().to_owned();
    if let Some(entry) = guard.as_ref()
        && entry.fingerprint == fingerprint
    {
        return clone_cached_client(&entry.result);
    }
    let result = build_http_client(&snapshot).map(Arc::new);
    let client = clone_cached_client(&result);
    *guard = Some(CachedMcpClient {
        fingerprint,
        result,
    });
    client
}

fn clone_cached_client(
    result: &Result<Arc<reqwest::blocking::Client>, String>,
) -> AxonResult<Arc<reqwest::blocking::Client>> {
    result
        .as_ref()
        .cloned()
        .map_err(|_| AxonError::InvalidMcpDefinition("MCP HTTP client 创建失败"))
}

fn build_http_client(
    snapshot: &Arc<axon_proxy::ProxySnapshot>,
) -> Result<reqwest::blocking::Client, String> {
    ensure_rustls_crypto_provider();
    let snapshot = Arc::clone(snapshot);
    reqwest::blocking::Client::builder()
        .proxy(reqwest::Proxy::custom(move |url| snapshot.resolve(url)))
        .build()
        .map_err(|_| "MCP HTTP client 创建失败".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_client_is_reused_across_calls() {
        let first = shared_http_client().expect("共享 client 应可创建");
        let second = shared_http_client().expect("共享 client 应可复用");
        assert!(std::sync::Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn shared_client_is_safe_under_concurrent_access() {
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8).map(|_| scope.spawn(shared_http_client)).collect();
            for handle in handles {
                handle
                    .join()
                    .expect("并发获取 MCP client 线程不应 panic")
                    .expect("MCP client 应创建成功");
            }
        });
    }
}
