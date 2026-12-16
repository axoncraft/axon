//! `axon gateway tunnel`：查看零配置内网穿透配置与运行态快照。

use super::*;
use std::time::Duration;

use axon_tunnel_host::{
    TunnelConnectionState, TunnelHostStatusSnapshot, load_tunnel_identity_if_present,
    parse_relay_urls,
};

/// `axon gateway tunnel` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct GatewayTunnelCommand {
    /// 子命令。
    #[command(subcommand)]
    pub command: GatewayTunnelSubcommand,
}

/// `axon gateway tunnel` 子命令集合。
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum GatewayTunnelSubcommand {
    /// 查看当前内网穿透配置、宿主指纹与实时连接会话统计。
    Status(GatewayTunnelStatusCommand),
}

/// `axon gateway tunnel status` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct GatewayTunnelStatusCommand {
    /// 输出格式；缺省时沿用全局 `--format`。
    #[arg(long, value_enum)]
    pub format: Option<OutputFormat>,
}

pub(super) fn run_tunnel(
    format: OutputFormat,
    config_path: Option<&Path>,
    command: &GatewayTunnelCommand,
) -> CliRunResult {
    match &command.command {
        GatewayTunnelSubcommand::Status(status_cmd) => {
            run_status(status_cmd.format.unwrap_or(format), config_path)
        }
    }
}

fn run_status(format: OutputFormat, config_path: Option<&Path>) -> CliRunResult {
    let resolved_path = match resolved_config_path(config_path) {
        Ok(path) => path,
        Err(error) => return cli_error(error),
    };
    let loaded = match ConfigLoader::load_from_path(&resolved_path) {
        Ok(loaded) => loaded,
        Err(error) => return cli_error(format!("加载配置失败：{error:?}")),
    };
    let root = match crate::runtime_paths::runtime_axon_root_path(&resolved_path) {
        Ok(root) => root,
        Err(error) => return cli_error(error),
    };

    let _ = crate::run_commands::load_run_env_file(&crate::setup_commands::env_path_for_config(
        &resolved_path,
    ));
    let token = std::env::var(axon_config::DEFAULT_GATEWAY_API_TOKEN_ENV)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let live = query_live_tunnel_status(&loaded.config.remote.gateway.http_bind, token.as_deref());
    let (daemon_online, snapshot) = match live {
        Some(snap) => (true, snap),
        None => (false, offline_snapshot(&root, &loaded.config.remote.tunnel)),
    };

    match format {
        OutputFormat::Json => {
            let mut value = serde_json::to_value(&snapshot).unwrap_or_default();
            value["daemonOnline"] = serde_json::Value::Bool(daemon_online);
            json_result(&value)
        }
        OutputFormat::Text => CliRunResult {
            exit_code: 0,
            stdout: render_text_status(daemon_online, &snapshot),
            stderr: String::new(),
        },
    }
}

fn offline_snapshot(
    root: &Path,
    tunnel_cfg: &axon_config::RemoteTunnelConfig,
) -> TunnelHostStatusSnapshot {
    let relay_urls = parse_relay_urls(&tunnel_cfg.relay_urls);
    let mut snap = TunnelHostStatusSnapshot {
        enabled: tunnel_cfg.enabled,
        state: if tunnel_cfg.enabled && !relay_urls.is_empty() {
            TunnelConnectionState::Connecting
        } else {
            TunnelConnectionState::Disabled
        },
        relay_urls,
        p2p_enabled: true,
        ..TunnelHostStatusSnapshot::default()
    };
    if let Ok(Some(kp)) = load_tunnel_identity_if_present(root) {
        snap.node_id = Some(kp.node_id());
        snap.public_key = Some(kp.public_key_b64());
        snap.fingerprint = Some(kp.fingerprint());
        snap.short_fingerprint = Some(kp.short_fingerprint());
    }
    snap
}

fn query_live_tunnel_status(
    http_bind: &str,
    token: Option<&str>,
) -> Option<TunnelHostStatusSnapshot> {
    let target = bind_to_connect_addr(http_bind);
    let url = format!("http://{target}/api/v1/tunnel/status");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(axon_proxy::ureq_support::proxy())
        .timeout_global(Some(Duration::from_secs(2)))
        .http_status_as_error(false)
        .build()
        .new_agent();
    let mut req = agent.get(&url).header("accept", "application/json");
    if let Some(secret) = token {
        req = req.header("authorization", &format!("Bearer {secret}"));
    }
    let response = req.call().ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    let body = response.into_body().read_to_string().ok()?;
    serde_json::from_str::<TunnelHostStatusSnapshot>(&body).ok()
}

fn bind_to_connect_addr(http_bind: &str) -> String {
    let trimmed = http_bind.trim();
    if let Some(rest) = trimmed.strip_prefix("0.0.0.0:") {
        return format!("127.0.0.1:{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("[::]:") {
        return format!("[::1]:{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix(":::") {
        return format!("[::1]:{rest}");
    }
    trimmed.to_owned()
}

fn render_text_status(daemon_online: bool, snap: &TunnelHostStatusSnapshot) -> String {
    let runtime_tag = if daemon_online {
        "Daemon 在线"
    } else {
        "Daemon 未运行（离线配置快照）"
    };
    let state_label = match snap.state {
        TunnelConnectionState::Disabled => "未启用",
        TunnelConnectionState::Connecting => {
            if daemon_online {
                "正在连接中继"
            } else {
                "等待 Daemon 启动后建连"
            }
        }
        TunnelConnectionState::Connected => "已就绪",
        TunnelConnectionState::Degraded => "连接降级重试中",
    };
    let relays = if snap.relay_urls.is_empty() {
        "未配置".to_owned()
    } else {
        snap.relay_urls.join(", ")
    };
    let mut out = format!(
        "零配置内网穿透状态（{runtime_tag}）\n启用状态：{}\n连接阶段：{}\n节点标识：{}\n短指纹：{}\n中继列表：{}\n活跃中继：{}\nP2P 打洞：{}\n活跃会话：{}（其中 P2P 直连：{}）\n",
        if snap.enabled {
            "已开启"
        } else {
            "已关闭"
        },
        state_label,
        snap.node_id.as_deref().unwrap_or("尚未生成"),
        snap.short_fingerprint.as_deref().unwrap_or("尚未生成"),
        relays,
        snap.active_relay_url.as_deref().unwrap_or("无"),
        if snap.p2p_enabled { "开启" } else { "关闭" },
        snap.active_sessions,
        snap.p2p_sessions,
    );
    if let Some(err) = snap.last_error.as_deref() {
        out.push_str(&format!("最近错误：{err}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_tunnel_status_renders_json_and_text_cleanly() {
        let dir = axon_test_support::test_temp_path("cli-gateway-tunnel-status");
        std::fs::create_dir_all(&dir).expect("创建临时根");
        let config_path = dir.join("config.toml");
        std::fs::write(
            &config_path,
            "[remote.gateway]\nhttp_bind = \"127.0.0.1:19998\"\n[remote.tunnel]\nenabled = true\nrelay_urls = \"wss://relay.example.com/relay/v1/ws\"\n",
        )
        .expect("写入配置");

        let json_res = run_status(OutputFormat::Json, Some(&config_path));
        assert_eq!(json_res.exit_code, 0, "stderr={}", json_res.stderr);
        let parsed: serde_json::Value = serde_json::from_str(&json_res.stdout).expect("JSON");
        assert_eq!(parsed["enabled"], serde_json::Value::Bool(true));
        assert_eq!(parsed["daemonOnline"], serde_json::Value::Bool(false));
        assert_eq!(
            parsed["relayUrls"],
            serde_json::json!(["wss://relay.example.com/relay/v1/ws"])
        );

        let text_res = run_status(OutputFormat::Text, Some(&config_path));
        assert_eq!(text_res.exit_code, 0);
        assert!(
            text_res.stdout.contains("Daemon 未运行"),
            "{}",
            text_res.stdout
        );
        assert!(
            text_res
                .stdout
                .contains("wss://relay.example.com/relay/v1/ws"),
            "{}",
            text_res.stdout
        );
    }
}
