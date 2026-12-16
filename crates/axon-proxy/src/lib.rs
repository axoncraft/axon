//! 运行时代理发现与环境解析。
//!
//! [`ProxySnapshot::load`] 每次重新读取进程环境变量与操作系统代理设置（Windows
//! 为当前用户的 `Internet Settings` 注册表）；热点路径使用 [`ProxySnapshot::cached`]
//! 的 500ms 进程级缓存，多会话并发共享一次读取，系统代理变化在秒级内自动生效，
//! 长生命周期进程无需重启。
//!
//! 优先级：目标协议环境变量（`HTTP_PROXY` / `HTTPS_PROXY`）→ `ALL_PROXY`
//! → 操作系统同协议代理。绕过规则：`NO_PROXY` 非空时只用它，否则使用
//! Windows `ProxyOverride`；回环地址始终直连。

mod bypass;
mod system;
#[cfg(feature = "tokio-net")]
pub mod tokio_net;
#[cfg(feature = "ureq")]
pub mod ureq_support;

use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use url::Url;

/// 进程内快照缓存有效期；多会话并发共享一次系统读取，系统代理变化在此窗口内生效。
const SNAPSHOT_CACHE_TTL: Duration = Duration::from_millis(500);
type SnapshotCache = RwLock<Option<(Instant, Arc<ProxySnapshot>)>>;

/// 一次代理配置快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxySnapshot {
    http: Option<Url>,
    https: Option<Url>,
    bypass: Vec<String>,
    fingerprint: String,
}

impl ProxySnapshot {
    /// 实时读取当前环境变量与系统代理设置。
    #[must_use]
    pub fn load() -> Self {
        let env = EnvProxy::load();
        let system = system::read_system_proxy();
        Self::assemble(env, system)
    }

    /// 进程内短缓存快照；并发请求共享一次系统读取，过期后单飞刷新。
    #[must_use]
    pub fn cached() -> Arc<Self> {
        static CACHE: OnceLock<SnapshotCache> = OnceLock::new();
        let cache = CACHE.get_or_init(|| RwLock::new(None));
        {
            let guard = cache.read().unwrap_or_else(PoisonError::into_inner);
            if let Some((loaded_at, snapshot)) = guard.as_ref()
                && loaded_at.elapsed() < SNAPSHOT_CACHE_TTL
            {
                return Arc::clone(snapshot);
            }
        }
        let mut guard = cache.write().unwrap_or_else(PoisonError::into_inner);
        if let Some((loaded_at, snapshot)) = guard.as_ref()
            && loaded_at.elapsed() < SNAPSHOT_CACHE_TTL
        {
            return Arc::clone(snapshot);
        }
        let snapshot = Arc::new(Self::load());
        *guard = Some((Instant::now(), Arc::clone(&snapshot)));
        snapshot
    }

    /// 返回目标 URL 应使用的代理地址；`None` 表示直连。
    #[must_use]
    pub fn resolve(&self, target: &Url) -> Option<Url> {
        let proxy = match target.scheme() {
            "http" | "ws" => self.http.as_ref(),
            "https" | "wss" => self.https.as_ref(),
            _ => return None,
        }?;
        let host = target.host_str()?;
        if bypass::is_bypassed(host, target.port_or_known_default(), &self.bypass) {
            return None;
        }
        Some(proxy.clone())
    }

    /// 快照指纹；代理地址或绕过规则变化时随之变化。
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// 供不支持逐请求回调的客户端一次性取用的代理地址。
    #[must_use]
    pub fn proxy_url_for_scheme(&self, scheme: &str) -> Option<&Url> {
        match scheme {
            "https" | "wss" => self.https.as_ref().or(self.http.as_ref()),
            "http" | "ws" => self.http.as_ref().or(self.https.as_ref()),
            _ => None,
        }
    }

    fn assemble(env: EnvProxy, system: Option<system::SystemProxy>) -> Self {
        let system_http = system.as_ref().and_then(|value| value.http.as_deref());
        let system_https = system.as_ref().and_then(|value| value.https.as_deref());
        let http = first_proxy_url([env.http.as_deref(), env.all.as_deref(), system_http]);
        let https = first_proxy_url([env.https.as_deref(), env.all.as_deref(), system_https]);
        let bypass = if env.no_proxy.is_empty() {
            system
                .as_ref()
                .map(|value| value.bypass.clone())
                .unwrap_or_default()
        } else {
            env.no_proxy
        };
        let fingerprint = format!(
            "http={}\nhttps={}\nbypass={}",
            http.as_ref().map_or("", Url::as_str),
            https.as_ref().map_or("", Url::as_str),
            bypass.join(","),
        );
        Self {
            http,
            https,
            bypass,
            fingerprint,
        }
    }
}

/// 按缓存中的当前代理设置解析目标 URL。
#[must_use]
pub fn resolve(target: &Url) -> Option<Url> {
    ProxySnapshot::cached().resolve(target)
}

#[derive(Debug, Clone, Default)]
struct EnvProxy {
    http: Option<String>,
    https: Option<String>,
    all: Option<String>,
    no_proxy: Vec<String>,
}

impl EnvProxy {
    fn load() -> Self {
        Self {
            http: env_first(&["HTTP_PROXY", "http_proxy"]),
            https: env_first(&["HTTPS_PROXY", "https_proxy"]),
            all: env_first(&["ALL_PROXY", "all_proxy"]),
            no_proxy: env_first(&["NO_PROXY", "no_proxy"])
                .map(|raw| split_bypass_entries(&raw))
                .unwrap_or_default(),
        }
    }
}

fn env_first(names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

fn first_proxy_url<const N: usize>(candidates: [Option<&str>; N]) -> Option<Url> {
    candidates
        .into_iter()
        .flatten()
        .find_map(normalize_proxy_url)
}

fn split_bypass_entries(raw: &str) -> Vec<String> {
    raw.split(|character: char| character == ',' || character.is_whitespace())
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn normalize_proxy_url(raw: &str) -> Option<Url> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let candidate = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("http://{raw}")
    };
    let mut url = Url::parse(&candidate).ok()?;
    match url.scheme() {
        "http" | "https" => {}
        // 仅支持 HTTP 代理协议；SOCKS 等暂按未配置处理。
        _ => return None,
    }
    if url.host_str().is_none_or(str::is_empty) {
        return None;
    }
    url.set_path("");
    url.set_query(None);
    url.set_fragment(None);
    Some(url)
}

#[cfg(any(feature = "tokio-net", feature = "ureq"))]
pub(crate) fn percent_decode(value: &str) -> String {
    percent_encoding::percent_decode_str(value)
        .decode_utf8_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(
        http: Option<&str>,
        https: Option<&str>,
        all: Option<&str>,
        no_proxy: &[&str],
    ) -> EnvProxy {
        EnvProxy {
            http: http.map(ToOwned::to_owned),
            https: https.map(ToOwned::to_owned),
            all: all.map(ToOwned::to_owned),
            no_proxy: no_proxy.iter().map(|entry| (*entry).to_owned()).collect(),
        }
    }

    fn system(http: Option<&str>, https: Option<&str>, bypass: &[&str]) -> system::SystemProxy {
        system::SystemProxy {
            http: http.map(ToOwned::to_owned),
            https: https.map(ToOwned::to_owned),
            bypass: bypass.iter().map(|entry| (*entry).to_owned()).collect(),
        }
    }

    fn snapshot(env: EnvProxy, system: Option<system::SystemProxy>) -> ProxySnapshot {
        ProxySnapshot::assemble(env, system)
    }

    fn url(raw: &str) -> Url {
        Url::parse(raw).expect("测试 URL 必须合法")
    }

    #[test]
    fn scheme_env_takes_precedence_over_all_and_system() {
        let snapshot = snapshot(
            env(
                Some("http://127.0.0.1:18080"),
                Some("https://127.0.0.1:18443"),
                Some("http://127.0.0.1:19090"),
                &[],
            ),
            Some(system(
                Some("127.0.0.1:17897"),
                Some("127.0.0.1:17897"),
                &[],
            )),
        );
        assert_eq!(
            snapshot
                .resolve(&url("http://api.example.com"))
                .expect("HTTP 应命中环境变量代理")
                .as_str(),
            "http://127.0.0.1:18080/"
        );
        assert_eq!(
            snapshot
                .resolve(&url("https://api.example.com"))
                .expect("HTTPS 应命中环境变量代理")
                .as_str(),
            "https://127.0.0.1:18443/"
        );
    }

    #[test]
    fn all_proxy_fills_missing_scheme_before_system() {
        let snapshot = snapshot(
            env(None, None, Some("http://127.0.0.1:19090"), &[]),
            Some(system(Some("127.0.0.1:7897"), Some("127.0.0.1:7897"), &[])),
        );
        assert_eq!(
            snapshot
                .resolve(&url("https://api.example.com"))
                .expect("ALL_PROXY 应优先于系统代理")
                .as_str(),
            "http://127.0.0.1:19090/"
        );
    }

    #[test]
    fn system_proxy_applies_when_env_absent() {
        let snapshot = snapshot(
            env(None, None, None, &[]),
            Some(system(Some("127.0.0.1:7897"), Some("127.0.0.1:7897"), &[])),
        );
        assert_eq!(
            snapshot
                .resolve(&url("https://api.example.com"))
                .expect("系统代理应生效")
                .as_str(),
            "http://127.0.0.1:7897/"
        );
        assert_eq!(
            snapshot
                .resolve(&url("http://api.example.com"))
                .expect("系统代理应同时覆盖 HTTP")
                .as_str(),
            "http://127.0.0.1:7897/"
        );
    }

    #[test]
    fn loopback_targets_always_bypass_proxy() {
        let snapshot = snapshot(env(None, None, Some("http://127.0.0.1:7897"), &[]), None);
        for target in [
            "http://127.0.0.1:8080/api",
            "http://localhost:3000/",
            "http://[::1]:9000/",
            "http://printer.localhost/",
        ] {
            assert!(
                snapshot.resolve(&url(target)).is_none(),
                "回环地址不应走代理：{target}"
            );
        }
        assert!(snapshot.resolve(&url("https://api.example.com")).is_some());
    }

    #[test]
    fn no_proxy_env_overrides_system_override() {
        let snapshot = snapshot(
            env(
                None,
                None,
                Some("http://127.0.0.1:7897"),
                &["internal.example.com"],
            ),
            Some(system(
                Some("127.0.0.1:7897"),
                Some("127.0.0.1:7897"),
                &["api.example.com"],
            )),
        );
        assert!(
            snapshot
                .resolve(&url("https://internal.example.com"))
                .is_none()
        );
        assert!(snapshot.resolve(&url("https://api.example.com")).is_some());
    }

    #[test]
    fn system_override_used_when_no_proxy_env_missing() {
        let snapshot = snapshot(
            env(None, None, None, &[]),
            Some(system(
                Some("127.0.0.1:7897"),
                Some("127.0.0.1:7897"),
                &["localhost", "127.*", "192.168.*", "<local>", "*.local"],
            )),
        );
        for target in [
            "https://127.0.0.1/",
            "https://192.168.1.8/",
            "https://intranet/",
            "https://nas.local/",
        ] {
            assert!(
                snapshot.resolve(&url(target)).is_none(),
                "系统绕过规则应命中：{target}"
            );
        }
        assert!(snapshot.resolve(&url("https://api.example.com")).is_some());
    }

    #[test]
    fn fingerprint_tracks_proxy_and_bypass_changes() {
        let first = snapshot(env(None, None, Some("http://127.0.0.1:7897"), &[]), None);
        let bypass_changed = snapshot(
            env(None, None, Some("http://127.0.0.1:7897"), &["localhost"]),
            None,
        );
        let port_changed = snapshot(env(None, None, Some("http://127.0.0.1:7898"), &[]), None);
        let same_without_scheme = snapshot(env(None, None, Some("127.0.0.1:7897"), &[]), None);
        assert_ne!(first.fingerprint(), bypass_changed.fingerprint());
        assert_ne!(first.fingerprint(), port_changed.fingerprint());
        assert_eq!(first.fingerprint(), same_without_scheme.fingerprint());
    }

    #[test]
    fn invalid_env_values_fall_back_and_socks_is_ignored() {
        assert_eq!(normalize_proxy_url("socks5://127.0.0.1:7897"), None);
        assert_eq!(normalize_proxy_url("   "), None);
        let snapshot = snapshot(
            env(
                Some("not a url"),
                None,
                Some("socks5://127.0.0.1:7897"),
                &[],
            ),
            Some(system(Some("127.0.0.1:7897"), None, &[])),
        );
        assert_eq!(
            snapshot
                .resolve(&url("http://api.example.com"))
                .expect("非法 HTTP 环境变量应回退到系统代理")
                .as_str(),
            "http://127.0.0.1:7897/"
        );
        assert!(snapshot.resolve(&url("https://api.example.com")).is_none());
    }

    #[test]
    fn ws_and_wss_use_http_and_https_proxy_slots() {
        let snapshot = snapshot(
            env(
                Some("http://127.0.0.1:18080"),
                Some("https://127.0.0.1:18443"),
                None,
                &["internal.example.com"],
            ),
            None,
        );
        assert_eq!(
            snapshot
                .resolve(&url("ws://api.example.com/socket"))
                .expect("ws 应走 HTTP 代理")
                .as_str(),
            "http://127.0.0.1:18080/"
        );
        assert_eq!(
            snapshot
                .resolve(&url("wss://api.example.com/socket"))
                .expect("wss 应走 HTTPS 代理")
                .as_str(),
            "https://127.0.0.1:18443/"
        );
        assert!(
            snapshot
                .resolve(&url("ws://internal.example.com/socket"))
                .is_none()
        );
        assert!(
            snapshot
                .resolve(&url("ws://127.0.0.1:9000/socket"))
                .is_none()
        );
    }

    #[test]
    fn cached_snapshot_is_safe_under_concurrent_access() {
        let snapshots = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8).map(|_| scope.spawn(ProxySnapshot::cached)).collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("缓存读取线程不应 panic"))
                .collect::<Vec<_>>()
        });
        let expected = snapshots[0].fingerprint();
        for snapshot in &snapshots[1..] {
            assert_eq!(snapshot.fingerprint(), expected);
        }
    }
}
