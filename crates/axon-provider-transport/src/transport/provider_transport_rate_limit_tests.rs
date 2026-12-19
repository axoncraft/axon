use super::*;
use axon_agent_runtime::{ProviderStreamingAuthHeaderPlan, ProviderStreamingHttpHeader};

fn request_plan(
    endpoint: &str,
    credential: Option<ProviderStreamingCredentialPlan>,
) -> ProviderStreamingHttpRequestPlan {
    ProviderStreamingHttpRequestPlan {
        method: "POST",
        url: endpoint.to_owned(),
        headers: Vec::<ProviderStreamingHttpHeader>::new(),
        auth_header: credential.map(|credential| ProviderStreamingAuthHeaderPlan {
            credential,
            header_name: "Authorization".to_owned(),
            value_prefix: "Bearer ".to_owned(),
        }),
        body_text: "{}".to_owned(),
        server_conversation_state_allowed: false,
        remote_request_body_allowed: false,
        reasons: Vec::new(),
    }
}

#[test]
fn rate_scope_groups_paths_by_origin() {
    assert_eq!(
        rate_scope(&request_plan("https://api.example.com/v1/responses", None)),
        rate_scope(&request_plan("https://api.example.com/v1/models", None))
    );
    assert_ne!(
        rate_scope(&request_plan("https://api.example.com/v1/responses", None)),
        rate_scope(&request_plan(
            "https://backup.example.com/v1/responses",
            None
        ))
    );
}

#[test]
fn rate_scope_separates_credentials_sharing_an_origin() {
    let endpoint = "https://api.example.com/v1/responses";
    let first = request_plan(
        endpoint,
        Some(ProviderStreamingCredentialPlan::ApiKey("first".to_owned())),
    );
    let second = request_plan(
        endpoint,
        Some(ProviderStreamingCredentialPlan::ApiKey("second".to_owned())),
    );

    assert_ne!(rate_scope(&first), rate_scope(&second));
}

#[test]
fn response_headers_adapt_bucket_capacity_and_refill() {
    let request = request_plan("https://adaptive.example/v1/responses", None);
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-ratelimit-limit-requests",
        reqwest::header::HeaderValue::from_static("10"),
    );
    headers.insert(
        "x-ratelimit-remaining-requests",
        reqwest::header::HeaderValue::from_static("7"),
    );
    headers.insert(
        "x-ratelimit-reset-requests",
        reqwest::header::HeaderValue::from_static("20s"),
    );

    observe_response(&request, StatusCode::OK, &headers);

    let scope = rate_scope(&request);
    let buckets = rate_bucket_shard(&scope)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let bucket = buckets.get(&scope).expect("自适应限流桶");
    assert_eq!(bucket.capacity, 10);
    assert_eq!(bucket.tokens, 7);
    assert_eq!(bucket.refill, Duration::from_secs(2));
    assert!(bucket.header_controlled);
}

#[test]
fn adaptive_probe_ramps_under_success_and_resets_on_429_without_touching_request() {
    let request = request_plan("https://probe.example/v1/responses", None);
    let before = request.clone();
    let scope = rate_scope(&request);
    let empty_headers = HeaderMap::new();
    for _ in 0..PROVIDER_RATE_PROBE_WINDOW {
        observe_response(&request, StatusCode::OK, &empty_headers);
    }
    {
        let buckets = rate_bucket_shard(&scope)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bucket = &buckets[&scope];
        assert_eq!(bucket.capacity, PROVIDER_RATE_BUCKET_CAPACITY * 2);
        assert_eq!(
            bucket.refill,
            Duration::from_millis(PROVIDER_RATE_REFILL_MS)
        );
    }
    observe_response(&request, StatusCode::TOO_MANY_REQUESTS, &empty_headers);
    {
        let buckets = rate_bucket_shard(&scope)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bucket = &buckets[&scope];
        assert_eq!(bucket.capacity, PROVIDER_RATE_BUCKET_CAPACITY);
        assert_eq!(
            bucket.refill,
            Duration::from_millis(PROVIDER_RATE_REFILL_MS)
        );
        assert_eq!(bucket.probe_successes, 0);
    }
    assert_eq!(request, before, "探测不得改变 Provider 可见请求形状");
}

#[test]
fn adaptive_probe_slow_start_reaches_high_throughput_then_resets_on_429() {
    let request = request_plan("https://probe-slowstart.example/v1/responses", None);
    let scope = rate_scope(&request);
    let empty_headers = HeaderMap::new();
    // 首轮保守窗口之后窗口减半，约 20 次成功即到达 256 容量 / 1ms 补充。
    for _ in 0..64 {
        observe_response(&request, StatusCode::OK, &empty_headers);
    }
    {
        let buckets = rate_bucket_shard(&scope)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bucket = &buckets[&scope];
        assert_eq!(bucket.capacity, PROVIDER_RATE_BUCKET_MAX_CAPACITY);
        assert_eq!(
            bucket.refill,
            Duration::from_millis(PROVIDER_RATE_MIN_REFILL_MS)
        );
    }
    observe_response(&request, StatusCode::TOO_MANY_REQUESTS, &empty_headers);
    {
        let buckets = rate_bucket_shard(&scope)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reset = &buckets[&scope];
        assert_eq!(reset.capacity, PROVIDER_RATE_BUCKET_CAPACITY);
        assert_eq!(reset.refill, Duration::from_millis(PROVIDER_RATE_REFILL_MS));
        assert_eq!(reset.probe_ramps, 0);
    }
}

#[test]
fn reset_header_accepts_milliseconds_seconds_and_plain_seconds() {
    assert_eq!(parse_duration("250ms"), Some(Duration::from_millis(250)));
    assert_eq!(parse_duration("2s"), Some(Duration::from_secs(2)));
    assert_eq!(parse_duration("3"), Some(Duration::from_secs(3)));
    assert_eq!(parse_duration("1m0s"), Some(Duration::from_mins(1)));
    assert_eq!(
        parse_duration("1h2m3s4ms"),
        Some(Duration::from_millis(3_723_004))
    );
}

#[test]
fn retry_after_blocks_429_even_with_positive_remaining_header() {
    let request = request_plan("https://retry-after.example/v1/responses", None);
    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        reqwest::header::HeaderValue::from_static("1"),
    );
    headers.insert(
        "x-ratelimit-remaining-requests",
        reqwest::header::HeaderValue::from_static("1"),
    );

    observe_response(&request, StatusCode::TOO_MANY_REQUESTS, &headers);

    let scope = rate_scope(&request);
    let buckets = rate_bucket_shard(&scope)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(buckets[&scope].blocked_until.is_some());
}

#[test]
fn websocket_rate_limit_event_blocks_until_primary_reset() {
    let request = request_plan("https://websocket-limit.example/v1/responses", None);
    let reset_at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .saturating_add(60);
    let payload = serde_json::json!({
        "type": "codex.rate_limits",
        "rate_limits": {
            "allowed": false,
            "primary": { "reset_at": reset_at },
        },
    })
    .to_string();

    observe_websocket_rate_limit_event(&request, &payload);

    let scope = rate_scope(&request);
    let buckets = rate_bucket_shard(&scope)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let bucket = &buckets[&scope];
    assert_eq!(bucket.tokens, 0);
    assert!(bucket.blocked_until.is_some());
}

#[test]
fn websocket_rate_limit_event_uses_secondary_reset_when_primary_is_missing() {
    let request = request_plan(
        "https://websocket-secondary-limit.example/v1/responses",
        None,
    );
    let reset_at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .saturating_add(60);
    let payload = serde_json::json!({
        "type": "codex.rate_limits",
        "rate_limits": {
            "allowed": false,
            "secondary": { "reset_at": reset_at },
        },
    })
    .to_string();

    observe_websocket_rate_limit_event(&request, &payload);

    let scope = rate_scope(&request);
    let buckets = rate_bucket_shard(&scope)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let bucket = &buckets[&scope];
    assert_eq!(bucket.tokens, 0);
    assert!(bucket.blocked_until.is_some());
}

#[test]
fn websocket_rate_limit_event_without_reset_still_exhausts_bucket() {
    let request = request_plan("https://websocket-missing-reset.example/v1/responses", None);
    let payload = serde_json::json!({
        "type": "codex.rate_limits",
        "rate_limits": { "limit_reached": true },
    })
    .to_string();

    observe_websocket_rate_limit_event(&request, &payload);

    let scope = rate_scope(&request);
    let buckets = rate_bucket_shard(&scope)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let bucket = &buckets[&scope];
    assert_eq!(bucket.tokens, 0);
    assert!(bucket.blocked_until.is_none());
}

#[test]
fn idle_rate_buckets_are_reclaimed() {
    let now = StdInstant::now();
    let mut idle = ProviderRateBucket::new();
    idle.last_used_at = now
        .checked_sub(Duration::from_millis(PROVIDER_RATE_BUCKET_IDLE_TIMEOUT_MS))
        .unwrap();
    let mut active = ProviderRateBucket::new();
    active.last_used_at = now;
    let mut buckets = HashMap::from([("idle".to_owned(), idle), ("active".to_owned(), active)]);

    retain_active_buckets(&mut buckets, now);

    assert!(!buckets.contains_key("idle"));
    assert!(buckets.contains_key("active"));
}

#[tokio::test]
async fn rate_wait_observes_cancellation() {
    let request = request_plan("https://cancel-limit.example/v1/responses", None);
    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        reqwest::header::HeaderValue::from_static("1"),
    );
    observe_response(&request, StatusCode::TOO_MANY_REQUESTS, &headers);

    let cancel_token = RunCancelToken::default();
    let cancel_trigger = cancel_token.clone();
    let trigger = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5));
        cancel_trigger.cancel();
    });

    assert!(!wait_for_rate_token(&request, &cancel_token).await);
    trigger.join().unwrap();
}

#[tokio::test(start_paused = true)]
async fn exhausted_endpoint_does_not_block_another_origin() {
    const LIMITED_ENDPOINT: &str = "https://limited.example/v1/responses";
    const HEALTHY_ENDPOINT: &str = "https://healthy.example/v1/responses";
    const PROBE_TIMEOUT_MS: u64 = 1;

    let mut headers = HeaderMap::new();
    headers.insert(
        "x-ratelimit-remaining-requests",
        reqwest::header::HeaderValue::from_static("0"),
    );
    let limited = request_plan(LIMITED_ENDPOINT, None);
    let healthy = request_plan(HEALTHY_ENDPOINT, None);
    let cancel_token = RunCancelToken::default();
    observe_response(&limited, StatusCode::OK, &headers);

    assert!(
        tokio::time::timeout(
            Duration::from_millis(PROBE_TIMEOUT_MS),
            wait_for_rate_token(&healthy, &cancel_token),
        )
        .await
        .is_ok()
    );
    assert!(
        tokio::time::timeout(
            Duration::from_millis(PROBE_TIMEOUT_MS),
            wait_for_rate_token(&limited, &cancel_token),
        )
        .await
        .is_err()
    );
}
