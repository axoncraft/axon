//! Provider 进程级异步 runtime 与 HTTP client 连接池。

use std::{
    sync::{Arc, OnceLock, PoisonError, RwLock},
    time::Duration,
};

use axon_domain::{AxonError, AxonResult};
use axon_rustls_provider::ensure_rustls_crypto_provider;
use reqwest::Client;
use tokio::runtime::Runtime;

use crate::runtime_limits::{
    PROVIDER_HTTP_CONNECT_TIMEOUT_MS, PROVIDER_HTTP_POOL_IDLE_TIMEOUT_MS,
    PROVIDER_HTTP_POOL_MAX_IDLE_PER_HOST, PROVIDER_HTTP_TCP_KEEPALIVE_MS,
};

struct CachedProviderClient {
    fingerprint: String,
    result: Result<Client, String>,
}

pub(super) fn shared_http_client() -> AxonResult<Client> {
    static CACHE: OnceLock<RwLock<Option<CachedProviderClient>>> = OnceLock::new();
    let snapshot = axon_proxy::ProxySnapshot::cached();
    let cache = CACHE.get_or_init(|| RwLock::new(None));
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
    let result = build_http_client(&snapshot);
    let client = clone_cached_client(&result);
    *guard = Some(CachedProviderClient {
        fingerprint,
        result,
    });
    client
}

fn clone_cached_client(result: &Result<Client, String>) -> AxonResult<Client> {
    result
        .as_ref()
        .cloned()
        .map_err(|_| AxonError::provider_failure("provider HTTP client 初始化失败"))
}

fn build_http_client(snapshot: &Arc<axon_proxy::ProxySnapshot>) -> Result<Client, String> {
    ensure_rustls_crypto_provider();
    let snapshot = Arc::clone(snapshot);
    reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(PROVIDER_HTTP_CONNECT_TIMEOUT_MS))
        .pool_idle_timeout(Duration::from_millis(PROVIDER_HTTP_POOL_IDLE_TIMEOUT_MS))
        .pool_max_idle_per_host(pool_max_idle_per_host())
        .tcp_keepalive(Duration::from_millis(PROVIDER_HTTP_TCP_KEEPALIVE_MS))
        .http2_adaptive_window(true)
        .proxy(reqwest::Proxy::custom(move |url| snapshot.resolve(url)))
        .build()
        .map_err(|error| error.to_string())
}

fn pool_max_idle_per_host() -> usize {
    std::env::var("AXON_PROVIDER_POOL_MAX_IDLE_PER_HOST")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(PROVIDER_HTTP_POOL_MAX_IDLE_PER_HOST)
}

pub(super) fn shared_runtime() -> AxonResult<&'static Runtime> {
    static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|_| "provider async runtime 初始化失败".to_owned())
        })
        .as_ref()
        .map_err(|_| AxonError::provider_failure("provider async runtime 初始化失败"))
}

#[cfg(test)]
pub(super) fn shared_http_client_initialized() -> bool {
    shared_http_client().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_http_client_is_safe_under_concurrent_access() {
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8).map(|_| scope.spawn(shared_http_client)).collect();
            for handle in handles {
                handle
                    .join()
                    .expect("并发获取 HTTP client 线程不应 panic")
                    .expect("provider HTTP client 应创建成功");
            }
        });
    }
}
