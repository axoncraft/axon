//! 端点解析：文件里的一个档案如何落成可连接的 HTTP 与 WebSocket 根地址。
//!
//! 三级优先级（合同 §9 阶段 0）：
//!
//! ```text
//! 运行时态（生效档案缓存） > 配置文件（Local 档案每次解析只重读一个键） > 兜底常量
//! ```
//!
//! `Local` 档案的 `http_bind` 是**故意**每次解析都重读的：
//! 改完监听地址不重启应用就要生效。为了不把这个「读一个键」变成「每次请求做一次
//! 全量配置解析加校验」，这里走 [`axon_config::raw_string_value`] 的轻路径。
//! 状态文件与凭据**不进**请求路径。

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use axon_config::{ConfigLoader, raw_string_value};

use crate::connection::profile::EndpointSpec;

#[cfg(test)]
thread_local! {
    /// 本线程解析本机端点时读配置文件的次数（仅测试用）。
    ///
    /// P1 要求「60 次请求不得重复全量解析状态文件与凭据」，而端点解析是唯一会读盘的
    /// 那一处；把次数记下来，测试才能断言它随请求线性且上限为 60。
    ///
    /// 计数按线程隔离：并行跑测试时，共用计数器会把别的测试的读盘次数算进来，
    /// 「60 次解析读 60 次配置」的断言就会随调度随机失败。
    pub(crate) static CONFIG_FILE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 网关 HTTP 与 WebSocket 共用监听地址配置键。
pub const KEY_HTTP_BIND: &str = "remote.gateway.http_bind";
/// HTTP 与 WebSocket 共用监听地址缺失时的兜底值。
pub const FALLBACK_HTTP_BIND: &str = axon_config::DEFAULT_GATEWAY_HTTP_BIND;
/// 凭据变量名固定默认值。
pub const FALLBACK_TOKEN_ENV: &str = axon_config::DEFAULT_GATEWAY_API_TOKEN_ENV;
/// 单次请求超时。
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// 探活单次预算：档案切换面板的总预算内必须能出结论。
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

/// 解析后的端点对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEndpoints {
    /// HTTP 根地址，形如 `http://127.0.0.1:3143`。
    pub http_base: String,
    /// WebSocket 根地址，形如 `ws://127.0.0.1:3143`。
    pub ws_base: String,
}

/// 把通配绑定地址映射成可连接的探测地址。
///
/// `0.0.0.0` 与 `::` 表示「所有网卡」，不能作为连接目标，统一映射到回环地址。
#[must_use]
pub fn probe_target(bind: &str) -> String {
    let trimmed = bind.trim();
    if let Some(port) = trimmed.strip_prefix("0.0.0.0:") {
        return format!("127.0.0.1:{port}");
    }
    if let Some(port) = trimmed.strip_prefix("[::]:") {
        return format!("[::1]:{port}");
    }
    if let Some(port) = trimmed.strip_prefix("::") {
        return format!("[::1]:{port}");
    }
    trimmed.to_string()
}

/// 读本机档案的单端口监听地址（HTTP 与 `/gateway/v1/ws` 同端口挂载）。
///
/// 只读一个键、只读一次盘；缺失时落到兜底常量。
#[must_use]
pub fn local_endpoints() -> ResolvedEndpoints {
    let Ok(config_path) = ConfigLoader::default_user_config_path() else {
        return fallback_endpoints();
    };
    let bind = raw_string_value(&config_path, KEY_HTTP_BIND)
        .unwrap_or_else(|| FALLBACK_HTTP_BIND.to_owned());
    #[cfg(test)]
    CONFIG_FILE_READS.with(|reads| reads.set(reads.get() + 1));
    let target = probe_target(&bind);
    ResolvedEndpoints {
        http_base: format!("http://{target}"),
        ws_base: format!("ws://{target}"),
    }
}

/// 兜底端点：配置读不出来时使用。
#[must_use]
pub fn fallback_endpoints() -> ResolvedEndpoints {
    let target = probe_target(FALLBACK_HTTP_BIND);
    ResolvedEndpoints {
        http_base: format!("http://{target}"),
        ws_base: format!("ws://{target}"),
    }
}

/// 穿透端点虚拟前缀。
pub const TUNNEL_SCHEME_PREFIX: &str = "axon-tunnel://";

/// 按档案规格解析端点。
#[must_use]
pub fn resolve(spec: &EndpointSpec) -> ResolvedEndpoints {
    match spec {
        EndpointSpec::Local => local_endpoints(),
        EndpointSpec::Cloud {
            http_base, ws_base, ..
        } => ResolvedEndpoints {
            http_base: http_base.clone(),
            ws_base: ws_base.clone(),
        },
        EndpointSpec::Tunnel {
            host_public_key, ..
        } => {
            let node_id = axon_tunnel_protocol::decode_public_key_b64(host_public_key)
                .map(|pub_bytes| axon_tunnel_protocol::node_id_of_public_key(&pub_bytes))
                .unwrap_or_else(|_| "tunnel".to_owned());
            let base = format!("{TUNNEL_SCHEME_PREFIX}{node_id}");
            ResolvedEndpoints {
                http_base: base.clone(),
                ws_base: base,
            }
        }
    }
}

/// 当前生效档案的端点；无档案时退回本机默认解析。
#[must_use]
pub fn active_endpoints() -> ResolvedEndpoints {
    let runtime = crate::connection::runtime();
    if let Some(overridden) = runtime.resolved_endpoints_override() {
        return overridden;
    }
    match runtime.active() {
        Some(entry) => resolve(&entry.profile.spec),
        None => local_endpoints(),
    }
}

/// 当前生效档案的 HTTP 根地址。
#[must_use]
pub fn http_base() -> String {
    active_endpoints().http_base
}

/// 当前生效档案的 WebSocket 根地址。
#[must_use]
pub fn websocket_base() -> String {
    active_endpoints().ws_base
}

/// 网关凭据环境变量名。
///
/// 本机档案的变量名在启动时解析一次并缓存：凭据名是配置里的稳定事实，把它放进
/// 每次请求的路径只会让「只读两个键」变成「只读三个键」。
#[must_use]
pub fn token_env_name() -> String {
    crate::connection::runtime().token_env_name()
}

/// 网关凭据；未配置时返回 None。
///
/// 分发按生效档案的凭据来源走，绝不混用：本机档案读配置相邻 `.env`（与 daemon
/// 同源），云端档案读系统凭据库或本次会话内存。把本机 token 发给云端是安全问题，
/// 反过来则会让云端档案连不上本机。
#[must_use]
pub fn api_token() -> Option<String> {
    match crate::connection::runtime().credential_source() {
        Some(crate::connection::profile::CredentialSource::LocalEnvFile) | None => {
            env_file_token(&crate::connection::runtime().token_env_name())
        }
        Some(_) => crate::connection::runtime().profile_api_token(),
    }
}

/// 从进程缓存或配置相邻 `.env` 取本机凭据。
fn env_file_token(name: &str) -> Option<String> {
    if let Some(existing) = axon_config::provider_credential(name) {
        return Some(existing);
    }
    if let Ok(config_path) = ConfigLoader::default_user_config_path()
        && let Some(env_path) = config_path.parent().map(|dir| dir.join(".env"))
    {
        let _ = axon_config::load_provider_credentials_from_env_file(&env_path);
    }
    axon_config::provider_credential(name)
}

/// 构造一个使用**平台根证书**的 HTTP 客户端。
///
/// 供应商侧走平台验证器、网关侧若只信编译进二进制的 Mozilla 根，会在企业 TLS
/// 中间盒下出现「模型能调通、网关连不上」。因此网关客户端统一取平台根：
/// 系统信任什么，这里就信任什么。
///
/// 客户端按超时档缓存：`ureq` 的连接池挂在 Agent 上，每次请求新建 Agent 等于每次
/// 重新握手，会话列表、翻页与事件回放会各自付一遍 TCP 与 TLS 成本。超时按 250ms
/// 向上取整成一档，探活预算这类逐次变化的数值不会每次造出一个新池；档位超过 8 个
/// 时整体清空重建，避免长跑进程无界增长（连接池本来也会在空闲后自然过期）。
#[must_use]
pub fn http_agent(timeout: Duration) -> ureq::Agent {
    static AGENTS: Mutex<Option<HashMap<u64, (String, ureq::Agent)>>> = Mutex::new(None);
    const AGENT_BUCKET_MS: u64 = 250;
    const MAX_AGENT_BUCKETS: usize = 8;
    let millis = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
    let key = millis.div_ceil(AGENT_BUCKET_MS).max(1);
    let bucketed = Duration::from_millis(key.saturating_mul(AGENT_BUCKET_MS));
    let snapshot = axon_proxy::ProxySnapshot::cached();
    let mut cache = AGENTS.lock().unwrap_or_else(PoisonError::into_inner);
    let agents = cache.get_or_insert_with(HashMap::new);
    if !agents.contains_key(&key) && agents.len() >= MAX_AGENT_BUCKETS {
        agents.clear();
    }
    if agents
        .get(&key)
        .is_none_or(|(cached, _)| cached != snapshot.fingerprint())
    {
        // 持锁后重新取缓存快照：代理切换期间并发调用时，避免旧快照覆盖新缓存。
        let latest = axon_proxy::ProxySnapshot::cached();
        if agents
            .get(&key)
            .is_none_or(|(cached, _)| cached != latest.fingerprint())
        {
            let proxy = axon_proxy::ureq_support::proxy_for_snapshot(&latest);
            agents.insert(
                key,
                (
                    latest.fingerprint().to_owned(),
                    build_http_agent(bucketed, proxy),
                ),
            );
        }
    }
    agents
        .get(&key)
        .expect("刚刷新代理指纹的 Agent 必在缓存中")
        .1
        .clone()
}

/// 建一个新的 Agent；只由 [`http_agent`] 的缓存填充调用。
fn build_http_agent(timeout: Duration, proxy: Option<ureq::Proxy>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(proxy)
        .timeout_global(Some(timeout))
        // 非 2xx 也交回响应对象：网关拒绝请求时会在响应体里给出原因，
        // 把状态码当异常抛出会丢掉这句话，用户只能看到一句无法行动的状态码。
        .http_status_as_error(false)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .new_agent()
}

/// 云端地址规范化结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudAddress {
    /// 规范化后的 HTTP 根地址，形如 `https://axon.example.com`。
    pub http_base: String,
    /// 由 HTTP 地址推导的 WebSocket 根地址。
    pub ws_base: String,
    /// 是否为明文地址（界面要常驻警示条）。
    ///
    /// 只看协议：`http` 就是明文，`https` 就是加密。主机是回环、私网还是公网都不影响
    /// 这个判定。程序不在网络层做限制，要不要 TLS 由部署方的运维配置决定。
    pub plaintext_private: bool,
}

/// 规范化用户填写的云端地址。
///
/// 允许只填域名：缺协议补 `https`，缺端口按协议补（`https` 补 443，`http` 补 80）。
/// 明文 `http` 与 `https` 都接受：能不能连通、要不要走 TLS 由部署方的网络与运维
/// 策略决定，客户端不做额外的网络层限制。`plaintext_private` 只用于在界面上给一句
/// 提示，不构成拒绝。
///
/// # Errors
///
/// 地址为空、协议不受支持、带路径或查询串时返回中文原因。
pub fn normalize_cloud_address(raw: &str) -> Result<CloudAddress, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请填写后端地址".to_owned());
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    // 允许用户直接粘贴 WebSocket 地址：等价于它的 HTTP 形态。
    let normalized = if let Some(rest) = with_scheme.strip_prefix("ws://") {
        format!("http://{rest}")
    } else if let Some(rest) = with_scheme.strip_prefix("wss://") {
        format!("https://{rest}")
    } else {
        with_scheme
    };
    let parsed = url::Url::parse(&normalized).map_err(|_| "地址格式不正确".to_string())?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err("地址协议只支持 http 与 https".to_owned());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "地址里缺少主机名".to_string())?
        .to_owned();
    if parsed.path() != "/" && !parsed.path().is_empty() {
        return Err("地址只填到主机与端口，不要带路径".to_owned());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("地址里不要带查询串或片段".to_owned());
    }
    let port = parsed
        .port()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    let default_port = if scheme == "https" { 443 } else { 80 };
    let authority = if port == default_port {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let ws_scheme = if scheme == "https" { "wss" } else { "ws" };
    Ok(CloudAddress {
        http_base: format!("{scheme}://{authority}"),
        ws_base: format!("{ws_scheme}://{authority}"),
        plaintext_private: scheme == "http",
    })
}

/// 把一份 WebSocket 根地址换成另一个端口，主机与协议保持不变。
///
/// 只填一个 HTTP 地址时用后端自报的 WS 端口校正；主机保持用户填写的那一个，
/// 因为后端绑定的是 `0.0.0.0` 这类通配地址，它报出的端口才是可用的部分。
#[must_use]
pub fn ws_base_with_port(ws_base: &str, port: u16) -> String {
    let Ok(mut url) = url::Url::parse(ws_base) else {
        return ws_base.to_owned();
    };
    if url.port() == Some(port) {
        return ws_base.to_owned();
    }
    if url.set_port(Some(port)).is_err() {
        return ws_base.to_owned();
    }
    url.to_string().trim_end_matches('/').to_owned()
}

/// 把 WebSocket 根地址换算成它的 HTTP 形态，供「同端口是否存在事件流路由」的探测使用。
#[must_use]
pub fn ws_base_to_http(ws_base: &str) -> String {
    if let Some(rest) = ws_base.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = ws_base.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        ws_base.to_owned()
    }
}

#[cfg(test)]
#[path = "endpoint_tests.rs"]
mod endpoint_tests;
