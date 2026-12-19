use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant as StdInstant, SystemTime},
};

use axon_agent_runtime::{
    ProviderStreamingCredentialPlan, ProviderStreamingHttpRequestPlan, RunCancelToken,
};
use reqwest::{StatusCode, header::HeaderMap};
use url::Url;

use crate::runtime_limits::PROVIDER_RATE_BUCKET_IDLE_TIMEOUT_MS;

const PROVIDER_RATE_BUCKET_CAPACITY: u32 = 4;
const PROVIDER_RATE_REFILL_MS: u64 = 250;
const PROVIDER_RATE_BUCKET_MAX_CAPACITY: u32 = 256;
/// 无上游限流头时，第一轮保守探测需要连续成功多少次；之后按 TCP 慢启动逐轮减半窗口。
const PROVIDER_RATE_PROBE_WINDOW: u32 = 8;
/// 向上探测的补 token 间隔下限；配合 256 突发容量，在无 429 时上限约 1000 req/s。
const PROVIDER_RATE_MIN_REFILL_MS: u64 = 1;
/// 限流桶分片数，消除全局单锁竞争。
const PROVIDER_RATE_BUCKET_SHARDS: usize = 64;
const REMAINING_REQUEST_HEADERS: &[&str] =
    &["x-ratelimit-remaining-requests", "ratelimit-remaining"];
const REQUEST_LIMIT_HEADERS: &[&str] = &["x-ratelimit-limit-requests", "ratelimit-limit"];
const REQUEST_RESET_HEADERS: &[&str] = &["x-ratelimit-reset-requests", "ratelimit-reset"];

pub(super) async fn wait_for_rate_token(
    request_plan: &ProviderStreamingHttpRequestPlan,
    cancel_token: &RunCancelToken,
) -> bool {
    let scope = rate_scope(request_plan);
    loop {
        if cancel_token.is_cancelled() {
            return false;
        }
        let wait = rate_bucket_shard(&scope).lock().map_or(
            Duration::from_millis(PROVIDER_RATE_REFILL_MS),
            |mut buckets| {
                if buckets.len() > 32 {
                    retain_active_buckets(&mut buckets, StdInstant::now());
                }
                buckets
                    .entry(scope.clone())
                    .or_insert_with(ProviderRateBucket::new)
                    .take_or_wait()
            },
        );
        if wait.is_zero() {
            return true;
        }
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = cancel_token.cancelled() => return false,
        }
    }
}

pub(super) fn observe_response(
    request_plan: &ProviderStreamingHttpRequestPlan,
    status: StatusCode,
    headers: &HeaderMap,
) -> Option<Duration> {
    let retry_after = parse_retry_after(headers);
    let remaining_requests = header_u32(headers, REMAINING_REQUEST_HEADERS);
    let request_limit = header_u32(headers, REQUEST_LIMIT_HEADERS);
    let request_reset = header_duration(headers, REQUEST_RESET_HEADERS);
    observe_rate_limit(
        request_plan,
        status == StatusCode::TOO_MANY_REQUESTS,
        remaining_requests.or_else(|| (status == StatusCode::TOO_MANY_REQUESTS).then_some(0)),
        retry_after,
        request_limit,
        request_reset,
        status.is_success(),
    );
    retry_after
}

pub(super) fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let retry_at = httpdate::parse_http_date(value).ok()?;
    retry_at.duration_since(SystemTime::now()).ok()
}

pub(super) fn observe_websocket_rate_limit_event(
    request_plan: &ProviderStreamingHttpRequestPlan,
    payload: &str,
) {
    let Ok(event) = serde_json::from_str::<serde_json::Value>(payload) else {
        return;
    };
    let Some(rate_limits) = event.get("rate_limits") else {
        return;
    };
    let rate_limited = rate_limits
        .get("allowed")
        .and_then(serde_json::Value::as_bool)
        == Some(false)
        || rate_limits
            .get("limit_reached")
            .and_then(serde_json::Value::as_bool)
            == Some(true);
    if event.get("type").and_then(serde_json::Value::as_str) != Some("codex.rate_limits")
        || !rate_limited
    {
        return;
    }
    let retry_after = ["primary", "secondary"]
        .into_iter()
        .filter_map(|window| rate_limits.pointer(&format!("/{window}/reset_at")))
        .filter_map(serde_json::Value::as_i64)
        .find_map(duration_until_unix_timestamp);
    observe_rate_limit(request_plan, true, Some(0), retry_after, None, None, false);
}

fn duration_until_unix_timestamp(timestamp: i64) -> Option<Duration> {
    let timestamp = u64::try_from(timestamp).ok()?;
    SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(timestamp))?
        .duration_since(SystemTime::now())
        .ok()
}

fn observe_rate_limit(
    request_plan: &ProviderStreamingHttpRequestPlan,
    rate_limited: bool,
    remaining_requests: Option<u32>,
    retry_after: Option<Duration>,
    request_limit: Option<u32>,
    request_reset: Option<Duration>,
    success: bool,
) {
    let scope = rate_scope(request_plan);
    let mut buckets = rate_bucket_shard(&scope)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if buckets.len() > 32 {
        retain_active_buckets(&mut buckets, StdInstant::now());
    }
    let bucket = buckets.entry(scope).or_insert_with(ProviderRateBucket::new);
    bucket.adapt(request_limit, request_reset);
    if request_limit.is_some() {
        bucket.header_controlled = true;
    }
    if let Some(remaining_requests) = remaining_requests {
        bucket.tokens = remaining_requests.min(bucket.capacity);
    }
    if let Some(retry_after) = retry_after.filter(|_| rate_limited || remaining_requests == Some(0))
    {
        bucket.blocked_until = StdInstant::now().checked_add(retry_after);
    }
    // 无上游限流头时，按成功/429 做保守 AIMD 探测；不改任何请求形状与缓存前缀。
    if adaptive_rate_probe_enabled() && !bucket.header_controlled {
        if rate_limited {
            bucket.reset_probe();
        } else if success && request_limit.is_none() && remaining_requests.is_none() {
            bucket.observe_probe_success();
        }
    }
}

/// 自适应探测开关：设为 `0` 退回保守的固定 4 req/s 起点，用于灰度或压测对照。
fn adaptive_rate_probe_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("AXON_PROVIDER_RATE_PROBE").as_deref() != Ok("0"))
}

struct ProviderRateBucket {
    tokens: u32,
    capacity: u32,
    refill: Duration,
    last_refill: StdInstant,
    last_used_at: StdInstant,
    blocked_until: Option<StdInstant>,
    header_controlled: bool,
    probe_successes: u32,
    probe_ramps: u32,
}

impl ProviderRateBucket {
    fn new() -> Self {
        let now = StdInstant::now();
        Self {
            tokens: PROVIDER_RATE_BUCKET_CAPACITY,
            capacity: PROVIDER_RATE_BUCKET_CAPACITY,
            refill: Duration::from_millis(PROVIDER_RATE_REFILL_MS),
            last_refill: now,
            last_used_at: now,
            blocked_until: None,
            header_controlled: false,
            probe_successes: 0,
            probe_ramps: 0,
        }
    }

    fn idle_at(&self, now: StdInstant) -> bool {
        now.saturating_duration_since(self.last_used_at)
            >= Duration::from_millis(PROVIDER_RATE_BUCKET_IDLE_TIMEOUT_MS)
    }

    fn adapt(&mut self, request_limit: Option<u32>, request_reset: Option<Duration>) {
        let Some(request_limit) = request_limit else {
            return;
        };
        self.header_controlled = true;
        self.probe_successes = 0;
        self.probe_ramps = 0;
        self.capacity = request_limit.clamp(1, PROVIDER_RATE_BUCKET_MAX_CAPACITY);
        self.tokens = self.tokens.min(self.capacity);
        if let Some(request_reset) = request_reset.filter(|reset| !reset.is_zero()) {
            let reset_ms = u64::try_from(request_reset.as_millis()).unwrap_or(u64::MAX);
            let refill_ms = (reset_ms / u64::from(self.capacity)).max(1);
            self.refill = Duration::from_millis(refill_ms);
        }
    }

    /// 连续成功触发一次向上探测：首轮保持 8 次成功的保守起点，之后窗口逐轮减半
    /// （8→4→2→1），容量与补充速率按 TCP 慢启动指数逼近上游真实承载；
    /// 一旦出现 429 立刻由 `reset_probe` 退回保守起点。不触碰任何请求形状与缓存前缀。
    fn observe_probe_success(&mut self) {
        self.probe_successes += 1;
        let window = (PROVIDER_RATE_PROBE_WINDOW >> self.probe_ramps.min(3)).max(1);
        if self.probe_successes < window {
            return;
        }
        self.probe_successes = 0;
        self.probe_ramps = self.probe_ramps.saturating_add(1);
        if self.capacity < PROVIDER_RATE_BUCKET_MAX_CAPACITY {
            self.capacity =
                (self.capacity.saturating_mul(2)).min(PROVIDER_RATE_BUCKET_MAX_CAPACITY);
        } else if self.refill > Duration::from_millis(PROVIDER_RATE_MIN_REFILL_MS) {
            self.refill = (self.refill / 2).max(Duration::from_millis(PROVIDER_RATE_MIN_REFILL_MS));
        }
    }

    /// 命中 429 立刻退回保守起点，避免继续冲击已限流的上游。
    fn reset_probe(&mut self) {
        self.capacity = PROVIDER_RATE_BUCKET_CAPACITY;
        self.refill = Duration::from_millis(PROVIDER_RATE_REFILL_MS);
        self.probe_successes = 0;
        self.probe_ramps = 0;
    }

    fn take_or_wait(&mut self) -> Duration {
        let now = StdInstant::now();
        self.last_used_at = now;
        if let Some(blocked_until) = self.blocked_until {
            if now < blocked_until {
                return blocked_until.saturating_duration_since(now);
            }
            self.blocked_until = None;
        }

        let refill = self.refill;
        let elapsed = self.last_refill.elapsed();
        let refill_units = elapsed.as_millis() / refill.as_millis();
        if refill_units > 0 {
            let refill_count = u32::try_from(refill_units).unwrap_or(u32::MAX);
            self.tokens = self.tokens.saturating_add(refill_count).min(self.capacity);
            self.last_refill = now;
        }
        if self.tokens > 0 {
            self.tokens = self.tokens.saturating_sub(1);
            Duration::ZERO
        } else {
            refill.saturating_sub(elapsed.min(refill))
        }
    }
}

fn rate_bucket_shard(scope: &str) -> &'static Mutex<HashMap<String, ProviderRateBucket>> {
    static RATE_BUCKETS: OnceLock<
        [Mutex<HashMap<String, ProviderRateBucket>>; PROVIDER_RATE_BUCKET_SHARDS],
    > = OnceLock::new();
    let shards = RATE_BUCKETS.get_or_init(|| std::array::from_fn(|_| Mutex::new(HashMap::new())));
    let mut hasher = DefaultHasher::new();
    scope.hash(&mut hasher);
    &shards[(hasher.finish() as usize) % PROVIDER_RATE_BUCKET_SHARDS]
}

fn rate_scope(request_plan: &ProviderStreamingHttpRequestPlan) -> String {
    let endpoint = &request_plan.url;
    let origin = origin_scope(endpoint);
    let Some(auth_header) = request_plan.auth_header.as_ref() else {
        return origin;
    };
    format!(
        "{origin}|credential={}",
        credential_fingerprint(&auth_header.credential)
    )
}

fn origin_scope(endpoint: &str) -> String {
    let Ok(url) = Url::parse(endpoint) else {
        return endpoint.to_owned();
    };
    let Some(host) = url.host_str() else {
        return endpoint.to_owned();
    };
    match url.port_or_known_default() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    }
}

fn credential_fingerprint(credential: &ProviderStreamingCredentialPlan) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match credential {
        ProviderStreamingCredentialPlan::ApiKey(value) => value.hash(&mut hasher),
        ProviderStreamingCredentialPlan::Env { name } => name.hash(&mut hasher),
    }
    hasher.finish()
}

fn header_u32(headers: &HeaderMap, names: &[&str]) -> Option<u32> {
    names.iter().find_map(|name| {
        headers
            .get(*name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u32>().ok())
    })
}

fn header_duration(headers: &HeaderMap, names: &[&str]) -> Option<Duration> {
    names
        .iter()
        .find_map(|name| headers.get(*name).and_then(|value| value.to_str().ok()))
        .and_then(parse_duration)
}

fn parse_duration(value: &str) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }

    let mut value = value;
    let mut duration = Duration::ZERO;
    while !value.is_empty() {
        let digits = value.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let amount = value[..digits].parse::<u64>().ok()?;
        value = &value[digits..];
        let (unit, rest) = if let Some(rest) = value.strip_prefix("ms") {
            (Duration::from_millis(amount), rest)
        } else if let Some(rest) = value.strip_prefix('s') {
            (Duration::from_secs(amount), rest)
        } else if let Some(rest) = value.strip_prefix('m') {
            (Duration::from_secs(amount.checked_mul(60)?), rest)
        } else {
            let rest = value.strip_prefix('h')?;
            (Duration::from_secs(amount.checked_mul(3_600)?), rest)
        };
        duration = duration.checked_add(unit)?;
        value = rest;
    }
    Some(duration)
}

fn retain_active_buckets(buckets: &mut HashMap<String, ProviderRateBucket>, now: StdInstant) {
    buckets.retain(|_, bucket| !bucket.idle_at(now));
}

#[cfg(test)]
#[path = "provider_transport_rate_limit_tests.rs"]
mod tests;
