//! 操作系统系统代理读取与解析。

/// 从系统设置解析出的代理配置。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SystemProxy {
    pub(crate) http: Option<String>,
    pub(crate) https: Option<String>,
    pub(crate) bypass: Vec<String>,
}

#[cfg(windows)]
pub(crate) fn read_system_proxy() -> Option<SystemProxy> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let settings = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings")
        .ok()?;
    let enabled: u32 = settings.get_value("ProxyEnable").unwrap_or(0);
    if enabled == 0 {
        return None;
    }
    let server: String = settings.get_value("ProxyServer").ok()?;
    let override_list: String = settings.get_value("ProxyOverride").unwrap_or_default();
    parse_windows_settings(true, &server, &override_list)
}

#[cfg(not(windows))]
pub(crate) fn read_system_proxy() -> Option<SystemProxy> {
    None
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_windows_settings(
    enabled: bool,
    server: &str,
    override_list: &str,
) -> Option<SystemProxy> {
    if !enabled {
        return None;
    }
    let server = server.trim();
    if server.is_empty() {
        return None;
    }
    let (http, https) = parse_proxy_server(server);
    if http.is_none() && https.is_none() {
        return None;
    }
    let bypass = override_list
        .split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    Some(SystemProxy {
        http,
        https,
        bypass,
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn parse_proxy_server(server: &str) -> (Option<String>, Option<String>) {
    if !server.contains('=') {
        // 单地址同时用于 HTTP 与 HTTPS；Clash 系统代理即为此形态。
        return (Some(server.to_owned()), Some(server.to_owned()));
    }
    let mut http = None;
    let mut https = None;
    for part in server.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim().to_ascii_lowercase().as_str() {
            "http" => http = Some(value.to_owned()),
            "https" => https = Some(value.to_owned()),
            // socks= 等协议当前不支持，忽略。
            _ => {}
        }
    }
    (http, https)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_or_empty_server_yields_none() {
        assert_eq!(parse_windows_settings(false, "127.0.0.1:7897", ""), None);
        assert_eq!(parse_windows_settings(true, "   ", ""), None);
    }

    #[test]
    fn single_server_applies_to_both_schemes() {
        let parsed = parse_windows_settings(true, "127.0.0.1:7897", "localhost;127.*;<local>")
            .expect("可解析");
        assert_eq!(parsed.http.as_deref(), Some("127.0.0.1:7897"));
        assert_eq!(parsed.https.as_deref(), Some("127.0.0.1:7897"));
        assert_eq!(parsed.bypass, vec!["localhost", "127.*", "<local>"]);
    }

    #[test]
    fn per_scheme_server_entries_are_split() {
        let parsed = parse_windows_settings(
            true,
            "http=127.0.0.1:8080;https=127.0.0.1:8443;socks=127.0.0.1:1080",
            "",
        )
        .expect("可解析");
        assert_eq!(parsed.http.as_deref(), Some("127.0.0.1:8080"));
        assert_eq!(parsed.https.as_deref(), Some("127.0.0.1:8443"));
        assert!(parsed.bypass.is_empty());
    }

    #[test]
    fn socks_only_server_is_ignored() {
        assert_eq!(
            parse_windows_settings(true, "socks=127.0.0.1:1080", ""),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn reading_current_user_proxy_does_not_panic() {
        let _ = read_system_proxy();
    }
}
