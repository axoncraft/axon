//! 代理绕过规则匹配（`NO_PROXY` 与 Windows `ProxyOverride`）。

use std::net::IpAddr;

/// 判断目标主机是否应绕过代理。
pub(crate) fn is_bypassed(host: &str, port: Option<u16>, entries: &[String]) -> bool {
    let host = normalize_host(host);
    if host.is_empty() || is_loopback(&host) {
        return true;
    }
    entries
        .iter()
        .any(|entry| entry_matches(entry, &host, port))
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_matches(|character| character == '[' || character == ']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn is_loopback(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => address.is_loopback(),
        Ok(IpAddr::V6(address)) => {
            address.is_loopback()
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| mapped.is_loopback())
        }
        Err(_) => false,
    }
}

fn entry_matches(raw: &str, host: &str, port: Option<u16>) -> bool {
    let entry = raw.trim().to_ascii_lowercase();
    if entry.is_empty() {
        return false;
    }
    if entry == "*" {
        return true;
    }
    if entry == "<local>" {
        return !host.contains('.');
    }
    let (entry_host, entry_port) = split_host_port(&entry);
    if let Some(expected_port) = entry_port
        && port != Some(expected_port)
    {
        return false;
    }
    let pattern = entry_host;
    if pattern.is_empty() {
        return false;
    }
    if let Some(domain) = pattern.strip_prefix("*.") {
        let domain = domain.trim_start_matches('.').trim_end_matches('.');
        return !domain.is_empty()
            && host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'));
    }
    if let Some(domain) = pattern.strip_prefix('.') {
        return host_matches_domain(host, domain);
    }
    if let Some((network, prefix)) = pattern.split_once('/') {
        return ip_matches_cidr(host, network, prefix);
    }
    if pattern.contains('*') {
        return wildcard_matches(pattern, host);
    }
    host_matches_domain(host, pattern)
}

fn split_host_port(entry: &str) -> (&str, Option<u16>) {
    if let Some(rest) = entry.strip_prefix('[')
        && let Some((host, tail)) = rest.split_once(']')
    {
        let port = tail.strip_prefix(':').and_then(|value| value.parse().ok());
        return (host, port);
    }
    if entry.matches(':').count() == 1
        && let Some((host, port)) = entry.split_once(':')
        && let Ok(port) = port.parse::<u16>()
    {
        return (host, Some(port));
    }
    (entry, None)
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    let domain = domain.trim_start_matches('.').trim_end_matches('.');
    if domain.is_empty() {
        return false;
    }
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn ip_matches_cidr(host: &str, network: &str, prefix: &str) -> bool {
    let Ok(host_ip) = host.parse::<IpAddr>() else {
        return false;
    };
    let Ok(network_ip) = network.parse::<IpAddr>() else {
        return false;
    };
    let Ok(prefix) = prefix.parse::<u8>() else {
        return false;
    };
    match (host_ip, network_ip) {
        (IpAddr::V4(host_ip), IpAddr::V4(network_ip)) if prefix <= 32 => {
            let mask = u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0);
            u32::from(host_ip) & mask == u32::from(network_ip) & mask
        }
        (IpAddr::V6(host_ip), IpAddr::V6(network_ip)) if prefix <= 128 => {
            let mask = u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0);
            u128::from(host_ip) & mask == u128::from(network_ip) & mask
        }
        _ => false,
    }
}

fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let Some((first, rest)) = parts.split_first() else {
        return false;
    };
    if !text.starts_with(first) {
        return false;
    }
    let mut remaining = &text[first.len()..];
    let Some((last, middle)) = rest.split_last() else {
        return remaining.is_empty();
    };
    for part in middle {
        let Some(index) = remaining.find(part) else {
            return false;
        };
        remaining = &remaining[index + part.len()..];
    }
    if last.is_empty() {
        return true;
    }
    remaining
        .rfind(last)
        .is_some_and(|index| index + last.len() == remaining.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|entry| (*entry).to_owned()).collect()
    }

    #[test]
    fn loopback_always_bypasses_even_without_rules() {
        for host in [
            "localhost",
            "app.localhost",
            "127.0.0.1",
            "127.8.9.10",
            "::1",
            "[::1]",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_bypassed(host, None, &[]), "回环主机应直连：{host}");
        }
        assert!(!is_bypassed("api.example.com", None, &[]));
    }

    #[test]
    fn matcher_supports_windows_override_forms() {
        let rules = entries(&["localhost", "127.*", "192.168.*", "*.local", "<local>"]);
        assert!(is_bypassed("127.0.0.1", None, &rules));
        assert!(is_bypassed("192.168.31.7", None, &rules));
        assert!(is_bypassed("nas.local", None, &rules));
        assert!(is_bypassed("intranet", None, &rules));
        assert!(!is_bypassed("example.com", None, &rules));
        assert!(!is_bypassed("notlocal.example", None, &rules));
    }

    #[test]
    fn matcher_supports_domains_cidr_wildcard_and_ports() {
        let rules = entries(&[
            "example.com",
            "*.internal.test",
            ".corp.example",
            "10.0.0.0/8",
            "fd00::/8",
            "*",
            "api.port.test:8443",
        ]);
        assert!(is_bypassed("example.com", None, &rules));
        assert!(is_bypassed("docs.example.com", None, &rules));
        assert!(is_bypassed("x.internal.test", None, &rules));
        assert!(is_bypassed("svc.corp.example", None, &rules));
        assert!(is_bypassed("10.20.30.40", None, &rules));
        assert!(is_bypassed("fd12::1", None, &rules));
        assert!(is_bypassed("api.port.test", Some(8443), &rules));
        assert!(is_bypassed("anything.test", None, &rules));

        let port_rules = entries(&["api.port.test:8443"]);
        assert!(!is_bypassed("api.port.test", Some(443), &port_rules));
        assert!(is_bypassed("api.port.test", Some(8443), &port_rules));
    }

    #[test]
    fn matcher_rules_are_negative_for_non_matching_hosts() {
        let rules = entries(&["example.com", "10.0.0.0/8", "*.internal.test"]);
        assert!(!is_bypassed("notexample.com", None, &rules));
        assert!(!is_bypassed("example.com.evil.test", None, &rules));
        assert!(!is_bypassed("11.0.0.1", None, &rules));
        assert!(!is_bypassed("internal.test", None, &rules));
        assert!(!is_bypassed("internal.test.evil", None, &rules));
    }
}
