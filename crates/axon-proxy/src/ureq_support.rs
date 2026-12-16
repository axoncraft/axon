//! ureq 代理桥接：把代理快照转换为 `ureq::Proxy`，并为长驻 Agent 缓存提供刷新支持。

use std::sync::{Mutex, OnceLock, PoisonError};

use super::{ProxySnapshot, percent_decode};

/// 按当前环境与系统设置构造 ureq 代理；`None` 表示直连。
#[must_use]
pub fn proxy() -> Option<ureq::Proxy> {
    proxy_for_snapshot(&ProxySnapshot::load())
}

/// 按代理指纹复用长驻 Agent：代理配置变化时自动重建，否则返回缓存副本。
pub fn cached_agent(
    slot: &OnceLock<Mutex<Option<(String, ureq::Agent)>>>,
    build: impl FnOnce(Option<ureq::Proxy>) -> ureq::Agent,
) -> ureq::Agent {
    let snapshot = ProxySnapshot::cached();
    let mut guard = slot
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some((cached_fingerprint, agent)) = guard.as_ref()
        && cached_fingerprint == snapshot.fingerprint()
    {
        return agent.clone();
    }
    // 持锁后重新取缓存快照：代理切换期间并发调用时，避免旧快照覆盖新缓存。
    let snapshot = ProxySnapshot::cached();
    let fingerprint = snapshot.fingerprint().to_owned();
    if let Some((cached_fingerprint, agent)) = guard.as_ref()
        && cached_fingerprint == &fingerprint
    {
        return agent.clone();
    }
    let agent = build(proxy_for_snapshot(&snapshot));
    *guard = Some((fingerprint, agent.clone()));
    agent
}

/// 用已取得的快照构造 ureq 代理，避免同一次构建期间重复读取系统设置。
#[must_use]
pub fn proxy_for_snapshot(snapshot: &ProxySnapshot) -> Option<ureq::Proxy> {
    // ureq 单个 Agent 只能配置一个代理：优先 HTTPS（覆盖绝大多数外部 API），再退回 HTTP。
    let url = snapshot.https.as_ref().or(snapshot.http.as_ref())?;
    let host = url.host_str()?;
    let port = url.port_or_known_default()?;
    let protocol = if url.scheme() == "https" {
        ureq::ProxyProtocol::Https
    } else {
        ureq::ProxyProtocol::Http
    };
    let mut builder = ureq::Proxy::builder(protocol).host(host).port(port);
    if !url.username().is_empty() {
        builder = builder.username(&percent_decode(url.username()));
    }
    if let Some(password) = url.password() {
        builder = builder.password(&percent_decode(password));
    }
    for entry in &snapshot.bypass {
        let entry = entry.trim().to_ascii_lowercase();
        if entry.is_empty() || entry == "<local>" {
            continue;
        }
        let plain_domain = !entry.contains('*')
            && !entry.contains('/')
            && !entry.contains(':')
            && !entry.starts_with('.');
        if plain_domain {
            builder = builder.no_proxy(&entry);
            builder = builder.no_proxy(&format!(".{entry}"));
        } else {
            builder = builder.no_proxy(&entry);
        }
    }
    // 与 reqwest 侧的解析保持一致：回环地址始终直连。
    builder = builder
        .no_proxy("localhost")
        .no_proxy("127.*")
        .no_proxy("::1")
        .no_proxy("[::1]");
    builder.build().ok()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use url::Url;

    use super::*;

    fn snapshot(http: Option<&str>, https: Option<&str>, bypass: &[&str]) -> ProxySnapshot {
        ProxySnapshot {
            http: http.map(|raw| Url::parse(raw).expect("测试代理 URL 必须合法")),
            https: https.map(|raw| Url::parse(raw).expect("测试代理 URL 必须合法")),
            bypass: bypass.iter().map(|entry| (*entry).to_owned()).collect(),
            fingerprint: String::new(),
        }
    }

    #[test]
    fn builds_ureq_proxy_from_snapshot() {
        let snapshot = snapshot(
            Some("http://127.0.0.1:7897/"),
            Some("http://127.0.0.1:8443/"),
            &["internal.example.com"],
        );
        let proxy = proxy_for_snapshot(&snapshot).expect("应生成 ureq 代理");
        assert_eq!(proxy.host(), "127.0.0.1");
        assert_eq!(proxy.port(), 8443);
    }

    #[test]
    fn no_proxy_yields_none() {
        assert!(proxy_for_snapshot(&snapshot(None, None, &[])).is_none());
    }

    #[test]
    fn cached_agent_reuses_agent_when_proxy_unchanged() {
        let slot: OnceLock<Mutex<Option<(String, ureq::Agent)>>> = OnceLock::new();
        let builds = AtomicUsize::new(0);
        for _ in 0..2 {
            let _agent = cached_agent(&slot, |proxy| {
                builds.fetch_add(1, Ordering::SeqCst);
                ureq::Agent::config_builder()
                    .proxy(proxy)
                    .build()
                    .new_agent()
            });
        }
        assert_eq!(builds.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cached_agent_builds_once_under_concurrent_calls() {
        let slot: OnceLock<Mutex<Option<(String, ureq::Agent)>>> = OnceLock::new();
        let builds = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        let _agent = cached_agent(&slot, |proxy| {
                            builds.fetch_add(1, Ordering::SeqCst);
                            ureq::Agent::config_builder()
                                .proxy(proxy)
                                .build()
                                .new_agent()
                        });
                    })
                })
                .collect();
            for handle in handles {
                handle.join().expect("并发缓存线程不应 panic");
            }
        });
        assert_eq!(builds.load(Ordering::SeqCst), 1);
    }
}
