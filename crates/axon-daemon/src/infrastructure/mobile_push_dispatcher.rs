//! 移动端后台离线系统推送分发器与全局通知信箱观测器。
//!
//! 实现 [`SessionEventObserver`] 挂载到 `EventStreamBridge`：只要 `remote.push.enabled`
//! 开启，无论是否存在活跃的桌面/TUI/移动端订阅者，均先按全局单调序号写入持久化通知信箱
//! 并通过有界异步队列向已登记设备投递脱敏通知（APNs/FCM 经 `axon-push-relay`，
//! UnifiedPush 与 HMAC-SHA256 Webhook 由本机直投）。

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axon_session::SessionEventRecord;
use hmac::{Hmac, KeyInit as _, Mac as _};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;

use crate::application::SessionEventObserver;

#[path = "mobile_push_events.rs"]
mod events;

use events::{PushNoticeCandidate, extract_push_candidate, format_notice_body};

use super::gateway_auth::GatewayKeyStore;
use super::mobile_push_inbox::{MobilePushInbox, MobilePushInboxDraft};
use super::mobile_push_store::{
    MobilePushDeviceRecord, MobilePushStore, PushPrivacyMode, PushProvider,
};

const DEDUP_CAPACITY: usize = 1024;
const WORKER_QUEUE_CAPACITY: usize = 256;
const HTTP_DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);
const TEST_PUSH_TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
static TEST_PUSH_SEQ: AtomicU64 = AtomicU64::new(1);

/// `MobilePushDispatcher` 运行配置。
#[derive(Debug, Clone)]
pub struct MobilePushDispatcherConfig {
    /// 是否启用事件流触发的离线推送。
    pub enabled: bool,
    /// 可选 `axon-push-relay` HTTP 地址（APNs/FCM 设备必选）。
    pub relay_url: String,
    /// 可选 `axon-push-relay` Bearer 鉴权令牌。
    pub relay_token: Option<String>,
    /// 全局默认通知隐私模式。
    pub default_privacy_mode: PushPrivacyMode,
    /// 仅供本地集成测试开启，允许投递到本机回环测试探针端口；生产默认 `false`。
    pub allow_insecure_loopback: bool,
}

impl Default for MobilePushDispatcherConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            relay_url: String::new(),
            relay_token: None,
            default_privacy_mode: PushPrivacyMode::Redacted,
            allow_insecure_loopback: false,
        }
    }
}

/// 单台设备的测试或即时推送结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePushDeliveryOutcome {
    /// 目标设备 ID。
    pub device_id: String,
    /// 推送通道名。
    pub provider: String,
    /// 是否投递成功。
    pub ok: bool,
    /// 下游 HTTP 状态码（网络未达时为 `None`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// 失败说明（成功时为 `None`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Default)]
struct NoticeDedupRing {
    seen: HashSet<String>,
    order: VecDeque<String>,
}

impl NoticeDedupRing {
    fn accept_if_new(&mut self, notice_id: &str) -> bool {
        if notice_id.is_empty() || self.seen.contains(notice_id) {
            return false;
        }
        if self.order.len() >= DEDUP_CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.seen.insert(notice_id.to_owned());
        self.order.push_back(notice_id.to_owned());
        true
    }

    fn remove(&mut self, notice_id: &str) {
        if self.seen.remove(notice_id) {
            self.order.retain(|existing| existing != notice_id);
        }
    }
}

/// Daemon 移动端系统推送分发器。
pub struct MobilePushDispatcher {
    store: Arc<MobilePushStore>,
    key_store: Option<Arc<GatewayKeyStore>>,
    inbox: Option<Arc<MobilePushInbox>>,
    config: Arc<RwLock<MobilePushDispatcherConfig>>,
    dedup: Mutex<NoticeDedupRing>,
    worker_tx: Mutex<mpsc::SyncSender<PushNoticeCandidate>>,
}

impl MobilePushDispatcher {
    /// 构造分发器并拉起后台异步投递线程（支持运行时热更新配置）。
    #[must_use]
    pub fn new(store: Arc<MobilePushStore>, config: MobilePushDispatcherConfig) -> Arc<Self> {
        Self::new_with_store_and_inbox(store, config, None, None)
    }

    /// 构造分发器并注入可选的多 Key 存储，以便跳过已吊销 Key 登记的设备。
    #[must_use]
    pub fn new_with_key_store(
        store: Arc<MobilePushStore>,
        config: MobilePushDispatcherConfig,
        key_store: Option<Arc<GatewayKeyStore>>,
    ) -> Arc<Self> {
        Self::new_with_store_and_inbox(store, config, key_store, None)
    }

    /// 构造分发器并同时注入可选的多 Key 存储与持久化全局通知信箱。
    #[must_use]
    pub fn new_with_store_and_inbox(
        store: Arc<MobilePushStore>,
        config: MobilePushDispatcherConfig,
        key_store: Option<Arc<GatewayKeyStore>>,
        inbox: Option<Arc<MobilePushInbox>>,
    ) -> Arc<Self> {
        let shared_config = Arc::new(RwLock::new(config));
        let (tx, rx) = mpsc::sync_channel::<PushNoticeCandidate>(WORKER_QUEUE_CAPACITY);
        let worker_store = Arc::clone(&store);
        let worker_key_store = key_store.clone();
        let worker_config = Arc::clone(&shared_config);
        let _ = thread::Builder::new()
            .name("axon-mobile-push-worker".to_owned())
            .spawn(move || {
                while let Ok(candidate) = rx.recv() {
                    let current_config = worker_config
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    if !current_config.enabled {
                        continue;
                    }
                    let agent = delivery_agent();
                    let devices = worker_store.list_devices_for_dispatch();
                    for device in devices {
                        if !is_device_owner_active(worker_key_store.as_deref(), &device) {
                            continue;
                        }
                        let outcome =
                            deliver_to_device(&agent, &current_config, &device, &candidate);
                        if !outcome.ok {
                            axon_logger::warning(&format!(
                                "[mobile-push] 投递失败 device={} provider={} err={}",
                                outcome.device_id,
                                outcome.provider,
                                outcome.error.as_deref().unwrap_or("unknown")
                            ));
                        }
                    }
                }
            });

        Arc::new(Self {
            store,
            key_store,
            inbox,
            config: shared_config,
            dedup: Mutex::new(NoticeDedupRing::default()),
            worker_tx: Mutex::new(tx),
        })
    }

    /// 返回关联的持久化全局通知信箱。
    #[must_use]
    pub fn inbox(&self) -> Option<&Arc<MobilePushInbox>> {
        self.inbox.as_ref()
    }

    fn config_snapshot(&self) -> MobilePushDispatcherConfig {
        self.config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// 热更新推送分发器运行配置（无需重启 Daemon 即刻生效）。
    pub fn reconfigure(&self, next: MobilePushDispatcherConfig) {
        let mut guard = self
            .config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = next;
    }

    /// 返回当前推送总开关状态。
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .enabled
    }

    /// 返回全局默认隐私模式。
    #[must_use]
    pub fn default_privacy_mode(&self) -> PushPrivacyMode {
        self.config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .default_privacy_mode
    }

    /// 同步向指定设备集合发送一次测试通知（供 `POST /api/v1/mobile/push/test` 调用）。
    #[must_use]
    pub fn send_test_push(
        &self,
        devices: &[MobilePushDeviceRecord],
        title: Option<&str>,
        body: Option<&str>,
    ) -> (String, Vec<MobilePushDeliveryOutcome>) {
        let (notice_id, _inbox_seq, outcomes) =
            self.send_test_push_for_actor(None, devices, title, body);
        (notice_id, outcomes)
    }

    /// 按发起身份发送测试通知：同时写入归属该身份的全局信箱条目并返回可选 `inbox_seq`。
    #[must_use]
    pub fn send_test_push_for_actor(
        &self,
        actor_key_id: Option<&str>,
        devices: &[MobilePushDeviceRecord],
        title: Option<&str>,
        body: Option<&str>,
    ) -> (String, Option<u64>, Vec<MobilePushDeliveryOutcome>) {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let seq_suffix = TEST_PUSH_SEQ.fetch_add(1, Ordering::Relaxed);
        let notice_id = format!("test:{now_ms}-{seq_suffix}");
        let summary_text = body
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("这是一条来自 Axon Daemon 的测试推送通知。")
            .to_owned();
        let resolved_title = title
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("Axon 测试推送")
            .to_owned();
        let candidate = PushNoticeCandidate {
            notice_id: notice_id.clone(),
            kind: "test",
            session_id: "test".to_owned(),
            turn_id: String::new(),
            interaction_id: String::new(),
            deep_link: "axon://session/test".to_owned(),
            title: resolved_title,
            redacted_body: "推送通道连通性测试正常，点击可打开 Axon。",
            summary_raw: summary_text,
        };
        let config_snapshot = self.config_snapshot();
        let inbox_seq = if config_snapshot.enabled {
            self.inbox.as_ref().and_then(|inbox| {
                let privacy = config_snapshot.default_privacy_mode;
                let draft = draft_from_candidate(&candidate, privacy);
                match inbox.push(draft, actor_key_id.map(str::to_owned)) {
                    Ok(item) => Some(item.seq),
                    Err(error) => {
                        axon_logger::warning(&format!(
                            "[mobile-push] 测试通知写入信箱失败：{error}"
                        ));
                        None
                    }
                }
            })
        } else {
            None
        };
        let deadline = Instant::now() + TEST_PUSH_TOTAL_TIMEOUT;
        let outcomes = devices
            .iter()
            .map(|device| {
                if !is_device_owner_active(self.key_store.as_deref(), device) {
                    return MobilePushDeliveryOutcome {
                        device_id: device.device_id.clone(),
                        provider: device.provider.as_str().to_owned(),
                        ok: false,
                        status: None,
                        error: Some("设备归属的 Gateway Key 已被吊销".to_owned()),
                    };
                }
                if Instant::now() >= deadline {
                    return MobilePushDeliveryOutcome {
                        device_id: device.device_id.clone(),
                        provider: device.provider.as_str().to_owned(),
                        ok: false,
                        status: None,
                        error: Some("批量测试推送已达总超时上限，已跳过后续设备".to_owned()),
                    };
                }
                deliver_to_device(&delivery_agent(), &config_snapshot, device, &candidate)
            })
            .collect();
        (notice_id, inbox_seq, outcomes)
    }

    /// 返回关联的设备存储句柄。
    #[must_use]
    pub fn store(&self) -> &Arc<MobilePushStore> {
        &self.store
    }
}

fn is_device_owner_active(
    key_store: Option<&GatewayKeyStore>,
    device: &MobilePushDeviceRecord,
) -> bool {
    match (key_store, device.owner_key_id.as_deref()) {
        (Some(store), Some(owner_key_id)) => store.is_key_active(owner_key_id),
        _ => true,
    }
}

fn draft_from_candidate(
    candidate: &PushNoticeCandidate,
    privacy: PushPrivacyMode,
) -> MobilePushInboxDraft {
    MobilePushInboxDraft {
        notice_id: candidate.notice_id.clone(),
        kind: candidate.kind.to_owned(),
        title: candidate.title.clone(),
        body: format_notice_body(privacy, candidate),
        deep_link: candidate.deep_link.clone(),
        privacy_mode: privacy.as_str().to_owned(),
        session_id: candidate.session_id.clone(),
    }
}

impl SessionEventObserver for MobilePushDispatcher {
    fn on_session_event(&self, event: &SessionEventRecord, _active_subscribers: usize) {
        if !self.enabled() {
            return;
        }
        let Some(candidate) = extract_push_candidate(event) else {
            return;
        };
        let notice_id = candidate.notice_id.clone();
        if notice_id.is_empty() {
            return;
        }
        {
            let mut dedup = self
                .dedup
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !dedup.accept_if_new(&notice_id) {
                return;
            }
        }
        let wrote_inbox = self.inbox.as_ref().is_some_and(|inbox| {
            let privacy = self.default_privacy_mode();
            let draft = draft_from_candidate(&candidate, privacy);
            match inbox.push(draft, None) {
                Ok(_) => true,
                Err(error) => {
                    axon_logger::warning(&format!("[mobile-push] 写入通知信箱失败：{error}"));
                    false
                }
            }
        });
        let sent = self
            .worker_tx
            .lock()
            .ok()
            .is_some_and(|tx| tx.try_send(candidate).is_ok());
        if !wrote_inbox && !sent {
            let mut dedup = self
                .dedup
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            dedup.remove(&notice_id);
        }
    }
}

fn delivery_agent() -> ureq::Agent {
    static AGENT: OnceLock<Mutex<Option<(String, ureq::Agent)>>> = OnceLock::new();
    axon_proxy::ureq_support::cached_agent(&AGENT, |proxy| {
        axon_rustls_provider::ensure_rustls_crypto_provider();
        ureq::Agent::config_builder()
            .proxy(proxy)
            .timeout_global(Some(HTTP_DELIVERY_TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .new_agent()
    })
}

fn deliver_to_device(
    agent: &ureq::Agent,
    config: &MobilePushDispatcherConfig,
    device: &MobilePushDeviceRecord,
    candidate: &PushNoticeCandidate,
) -> MobilePushDeliveryOutcome {
    let privacy = device.privacy_mode.unwrap_or(config.default_privacy_mode);
    let title = candidate.title.as_str();
    let body = format_notice_body(privacy, candidate);

    match device.provider {
        PushProvider::Apns | PushProvider::Fcm => {
            deliver_via_relay(agent, config, device, candidate, title, &body, privacy)
        }
        PushProvider::UnifiedPush => deliver_direct_http(
            agent, config, device, candidate, title, &body, privacy, false,
        ),
        PushProvider::Webhook => deliver_direct_http(
            agent, config, device, candidate, title, &body, privacy, true,
        ),
    }
}

fn deliver_via_relay(
    agent: &ureq::Agent,
    config: &MobilePushDispatcherConfig,
    device: &MobilePushDeviceRecord,
    candidate: &PushNoticeCandidate,
    title: &str,
    body: &str,
    privacy: PushPrivacyMode,
) -> MobilePushDeliveryOutcome {
    let relay_base = config.relay_url.trim().trim_end_matches('/');
    if relay_base.is_empty() {
        return MobilePushDeliveryOutcome {
            device_id: device.device_id.clone(),
            provider: device.provider.as_str().to_owned(),
            ok: false,
            status: None,
            error: Some("未配置 remote.push.relay_url，无法经中继投递".to_owned()),
        };
    }
    let endpoint = format!("{relay_base}/push/v1/send");
    let payload = json!({
        "notice_id": candidate.notice_id,
        "provider": device.provider.as_str(),
        "token": device.token,
        "title": title,
        "body": body,
        "deep_link": candidate.deep_link,
        "privacy_mode": privacy.as_str(),
        "event": {
            "kind": candidate.kind,
            "session_id": candidate.session_id,
            "turn_id": candidate.turn_id,
            "interaction_id": candidate.interaction_id,
        }
    });
    let payload_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let mut request = agent
        .post(&endpoint)
        .header("content-type", "application/json");
    if let Some(token) = config
        .relay_token
        .as_deref()
        .map(str::trim)
        .filter(|val| !val.is_empty())
    {
        request = request.header("authorization", &format!("Bearer {token}"));
    }
    execute_post(device, request, &payload_bytes)
}

fn deliver_direct_http(
    agent: &ureq::Agent,
    config: &MobilePushDispatcherConfig,
    device: &MobilePushDeviceRecord,
    candidate: &PushNoticeCandidate,
    title: &str,
    body: &str,
    privacy: PushPrivacyMode,
    sign_webhook: bool,
) -> MobilePushDeliveryOutcome {
    let validated_url = match super::mobile_push_ssrf::validate_push_endpoint_resolved(
        device.token.trim(),
        config.allow_insecure_loopback,
    ) {
        Ok(url) => url,
        Err(message) => {
            return MobilePushDeliveryOutcome {
                device_id: device.device_id.clone(),
                provider: device.provider.as_str().to_owned(),
                ok: false,
                status: None,
                error: Some(message),
            };
        }
    };
    let payload = json!({
        "noticeId": candidate.notice_id,
        "kind": candidate.kind,
        "title": title,
        "body": body,
        "deepLink": candidate.deep_link,
        "privacyMode": privacy.as_str(),
        "sessionId": candidate.session_id,
        "turnId": candidate.turn_id,
        "interactionId": candidate.interaction_id,
    });
    let payload_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let mut request = agent
        .post(validated_url.as_str())
        .header("content-type", "application/json")
        .header("x-axon-notice-id", &candidate.notice_id);
    if sign_webhook
        && let Some(secret) = device
            .webhook_secret
            .as_deref()
            .map(str::trim)
            .filter(|val| !val.is_empty())
    {
        let sig = compute_hmac_sha256_header(secret, &payload_bytes);
        request = request.header("x-axon-signature-256", &sig);
    }
    execute_post(device, request, &payload_bytes)
}

fn execute_post(
    device: &MobilePushDeviceRecord,
    request: ureq::RequestBuilder<ureq::typestate::WithBody>,
    payload_bytes: &[u8],
) -> MobilePushDeliveryOutcome {
    match request.send(payload_bytes) {
        Ok(response) => {
            let status = response.status().as_u16();
            let ok = (200..300).contains(&status);
            let error = (!ok).then(|| format!("上游返回 HTTP {status}"));
            MobilePushDeliveryOutcome {
                device_id: device.device_id.clone(),
                provider: device.provider.as_str().to_owned(),
                ok,
                status: Some(status),
                error,
            }
        }
        Err(error) => MobilePushDeliveryOutcome {
            device_id: device.device_id.clone(),
            provider: device.provider.as_str().to_owned(),
            ok: false,
            status: None,
            error: Some(redact_delivery_error(&error)),
        },
    }
}

fn redact_delivery_error(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(_) | ureq::Error::BodyStalled => "推送下游请求超时".to_owned(),
        ureq::Error::Tls(_) | ureq::Error::TlsRequired => "推送下游 TLS 证书校验失败".to_owned(),
        ureq::Error::HostNotFound => "推送下游域名解析失败".to_owned(),
        ureq::Error::ConnectionFailed => "推送下游连接被拒绝".to_owned(),
        ureq::Error::Io(_) => "推送下游网络 IO 异常".to_owned(),
        _ => "推送下游 HTTP 投递失败".to_owned(),
    }
}

/// 生成 Webhook HMAC-SHA256 签名请求头（`sha256=<lowercase_hex>`）。
#[must_use]
pub fn compute_hmac_sha256_header(secret: &str, body: &[u8]) -> String {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(body);
    let digest = mac.finalize().into_bytes();
    format!("sha256={}", hex::encode(digest))
}

#[cfg(test)]
#[path = "mobile_push_dispatcher_tests.rs"]
mod tests;
