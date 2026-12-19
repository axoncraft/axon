//! 模拟供应商压测探针：只测 transport 链路，不改 Provider 可见缓存前缀。
//!
//! 运行方式（在 win99 上跑 release 测试二进制）：
//!   AXON_PROVIDER_BENCH=1 AXON_PROVIDER_BENCH_OUT=<path> <test-bin> provider_chain_bench --ignored --nocapture
//!
//! 本探针刻意让模拟上游零业务延迟，从而把客户端预热、连接池、断线重连与并发调度开销暴露出来。
//! 所有请求使用完全相同的 URL、请求头与 body 前缀，任何优化都必须保持这一特征不变。

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use axon_agent_runtime::{ProviderStreamProtocol, RunCancelToken};
use serde_json::json;

use crate::{
    AgentRunProviderPrewarmInput, ProviderHttpTransportInput, ProviderHttpTransportRuntime,
    ProviderStreamingHttpRequestPlan, ProviderStreamingTransportOutcome,
    ProviderStreamingWireTransport, agent_run_prewarm_provider_transport,
};

#[derive(Debug, Clone)]
struct MockConfig {
    ttft_ms: u64,
    frames: usize,
    close_after_requests: u64,
    fail_every: u64,
}

impl Default for MockConfig {
    fn default() -> Self {
        Self {
            ttft_ms: 0,
            frames: 2,
            close_after_requests: 0,
            fail_every: 0,
        }
    }
}

#[derive(Debug, Default)]
struct MockStats {
    connections: AtomicU64,
    requests: AtomicU64,
    head_requests: AtomicU64,
    sse_requests: AtomicU64,
    failures_503: AtomicU64,
    prefix_hits: AtomicU64,
    prefix_total: AtomicU64,
    first_body_prefix: std::sync::Mutex<Option<String>>,
}

struct MockProvider {
    url: String,
    stats: Arc<MockStats>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl MockProvider {
    fn start(config: MockConfig) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定模拟供应商端口");
        let url = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let stats = Arc::new(MockStats::default());
        let stop = Arc::new(AtomicBool::new(false));
        let stats_clone = Arc::clone(&stats);
        let stop_clone = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            listener
                .set_nonblocking(true)
                .expect("模拟供应商监听非阻塞");
            while !stop_clone.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stats_clone.connections.fetch_add(1, Ordering::Relaxed);
                        let stats = Arc::clone(&stats_clone);
                        let config = config.clone();
                        thread::spawn(move || serve_connection(stream, config, stats));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url,
            stats,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for MockProvider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Option<(String, String, String)> {
    // 借用 socket 而非 try_clone：Windows 上关闭复制句柄会中止共享连接，破坏 keep-alive。
    let mut reader = BufReader::new(&mut *stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    if request_line.is_empty() {
        return None;
    }
    let mut headers = String::new();
    let mut content_length = 0_usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or(0);
        }
        headers.push_str(&line);
    }
    if content_length > 0 {
        let mut body = vec![0_u8; content_length];
        reader.read_exact(&mut body).ok()?;
        let prefix_len = body.len().min(512);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hasher::write(&mut hasher, &body[..prefix_len]);
        return Some((
            request_line,
            headers,
            format!("{:016x}", std::hash::Hasher::finish(&hasher)),
        ));
    }
    let _ = headers;
    Some((request_line, headers, String::new()))
}

fn serve_connection(mut stream: TcpStream, config: MockConfig, stats: Arc<MockStats>) {
    // 从非阻塞 listener accept 出的 Windows socket 会继承非阻塞模式；
    // 恢复阻塞才能等待同一连接的下一个请求，否则 WouldBlock 被当成 EOF 提前关连接。
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let mut served = 0_u64;
    loop {
        let Some((request_line, headers, body_prefix_hash)) = read_request(&mut stream) else {
            return;
        };
        let seq = stats.requests.fetch_add(1, Ordering::Relaxed) + 1;
        served += 1;
        let is_head = request_line.starts_with("HEAD ");
        if !is_head && !body_prefix_hash.is_empty() {
            stats.prefix_total.fetch_add(1, Ordering::Relaxed);
            let mut first = stats
                .first_body_prefix
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let expected = first.get_or_insert_with(|| body_prefix_hash.clone());
            if expected == &body_prefix_hash {
                stats.prefix_hits.fetch_add(1, Ordering::Relaxed);
            }
        }
        let keep_alive = !headers.to_ascii_lowercase().contains("connection: close");
        if is_head {
            stats.head_requests.fetch_add(1, Ordering::Relaxed);
            let response = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n";
            if stream.write_all(response.as_bytes()).is_err() {
                return;
            }
            let _ = stream.flush();
        } else {
            stats.sse_requests.fetch_add(1, Ordering::Relaxed);
            if config.fail_every > 0 && seq % config.fail_every == 0 {
                stats.failures_503.fetch_add(1, Ordering::Relaxed);
                let response = "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n";
                if stream.write_all(response.as_bytes()).is_err() {
                    return;
                }
                let _ = stream.flush();
            } else {
                if config.ttft_ms > 0 {
                    thread::sleep(Duration::from_millis(config.ttft_ms));
                }
                let mut payload = String::new();
                for _ in 0..config.frames {
                    payload.push_str("data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n");
                }
                payload.push_str("data: [DONE]\n\n");
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                    payload.len()
                );
                if stream.write_all(header.as_bytes()).is_err() {
                    return;
                }
                if stream.write_all(payload.as_bytes()).is_err() {
                    return;
                }
                let _ = stream.flush();
            }
        }
        if !keep_alive || (config.close_after_requests > 0 && served >= config.close_after_requests)
        {
            return;
        }
    }
}

fn plan(url: &str) -> ProviderStreamingHttpRequestPlan {
    ProviderStreamingHttpRequestPlan {
        method: "POST",
        url: url.to_owned(),
        headers: Vec::new(),
        auth_header: None,
        body_text:
            r#"{"model":"bench","messages":[{"role":"user","content":"ping"}],"stream":true}"#
                .to_owned(),
        server_conversation_state_allowed: false,
        remote_request_body_allowed: false,
        reasons: Vec::new(),
    }
}

#[test]
#[ignore = "性能验收：连接复用归因诊断"]
fn provider_chain_reuse_probe() {
    let provider = MockProvider::start(MockConfig::default());
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(32)
        .build()
        .expect("构造诊断 HTTP client");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("构造诊断 tokio runtime");
    runtime.block_on(async {
        for _ in 0..8 {
            let response = client
                .post(&provider.url)
                .body(r#"{"model":"bench"}"#)
                .send()
                .await
                .expect("原生 reqwest 请求成功");
            assert_eq!(response.status(), 200);
            let _ = response.text().await.expect("读取响应体");
        }
    });
    println!(
        "[reuse-probe] raw reqwest conns={} reqs={}",
        provider.stats.connections.load(Ordering::Relaxed),
        provider.stats.requests.load(Ordering::Relaxed)
    );
    let before = provider.stats.connections.load(Ordering::Relaxed);
    for _ in 0..8 {
        let (_, ok) = send_once(&provider.url);
        assert!(ok, "transport 请求成功");
    }
    println!(
        "[reuse-probe] provider transport conns={} reqs={}",
        provider.stats.connections.load(Ordering::Relaxed) - before,
        provider.stats.requests.load(Ordering::Relaxed) - 8
    );
}

fn input(url: &str) -> ProviderHttpTransportInput {
    ProviderHttpTransportInput {
        request_plan: plan(url),
        timeout_ms: 5_000,
        enable_request_compression: false,
    }
}

fn send_once(url: &str) -> (Duration, bool) {
    let started = Instant::now();
    let outcome = ProviderHttpTransportRuntime.send(input(url), &RunCancelToken::default());
    let ok = matches!(
        outcome,
        Ok(ProviderStreamingTransportOutcome::StreamCompleted { .. })
    );
    (started.elapsed(), ok)
}

fn percentile(values: &mut [f64], p: f64) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    let index = ((values.len() - 1) as f64 * p).round() as usize;
    values[index]
}

#[derive(Debug)]
struct Sample {
    label: String,
    concurrency: usize,
    requests: usize,
    ok: usize,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    throughput_rps: f64,
    server_connections: u64,
    server_requests: u64,
}

fn run_batch(
    url: &str,
    label: &str,
    concurrency: usize,
    requests: usize,
    stats: &MockStats,
) -> Sample {
    let connections_before = stats.connections.load(Ordering::Relaxed);
    let requests_before = stats.requests.load(Ordering::Relaxed);
    let started = Instant::now();
    let per_thread = requests / concurrency;
    let mut durations = Vec::with_capacity(per_thread * concurrency);
    let mut ok_count = 0_usize;
    thread::scope(|scope| {
        let handles: Vec<_> = (0..concurrency)
            .map(|_| {
                scope.spawn(|| {
                    let mut local = Vec::with_capacity(per_thread);
                    let mut ok = 0;
                    for _ in 0..per_thread {
                        let (elapsed, success) = send_once(url);
                        local.push(elapsed.as_secs_f64() * 1_000.0);
                        if success {
                            ok += 1;
                        }
                    }
                    (local, ok)
                })
            })
            .collect();
        for handle in handles {
            let (local, ok) = handle.join().expect("压测线程不应 panic");
            durations.extend(local);
            ok_count += ok;
        }
    });
    let wall = started.elapsed();
    let mut values: Vec<f64> = durations;
    let mut sized = |p: f64| percentile(&mut values, p);
    let p50 = sized(0.50);
    let p95 = sized(0.95);
    let p99 = sized(0.99);
    let total_requests = requests as f64;
    Sample {
        label: label.to_owned(),
        concurrency,
        requests,
        ok: ok_count,
        p50_ms: p50,
        p95_ms: p95,
        p99_ms: p99,
        throughput_rps: total_requests / wall.as_secs_f64().max(0.000_001),
        server_connections: stats.connections.load(Ordering::Relaxed) - connections_before,
        server_requests: stats.requests.load(Ordering::Relaxed) - requests_before,
    }
}

#[test]
#[ignore = "性能验收：需显式设置 AXON_PROVIDER_BENCH=1 并在 win99 release 二进制上运行"]
fn provider_chain_bench() {
    if std::env::var("AXON_PROVIDER_BENCH").as_deref() != Ok("1") {
        return;
    }
    let out_path = std::env::var("AXON_PROVIDER_BENCH_OUT")
        .unwrap_or_else(|_| "provider_chain_bench.jsonl".to_owned());
    let batch_requests = std::env::var("AXON_PROVIDER_BENCH_REQUESTS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(128);
    let mut output = std::fs::File::create(&out_path).expect("创建压测输出文件");
    let mut emit = |sample: &Sample| {
        let line = json!({
            "label": sample.label,
            "concurrency": sample.concurrency,
            "requests": sample.requests,
            "ok": sample.ok,
            "p50_ms": sample.p50_ms,
            "p95_ms": sample.p95_ms,
            "p99_ms": sample.p99_ms,
            "throughput_rps": sample.throughput_rps,
            "server_connections": sample.server_connections,
            "server_requests": sample.server_requests,
        });
        writeln!(output, "{line}").expect("写入压测读数");
        println!(
            "[bench] {} c={} ok={}/{} p50={:.3}ms p95={:.3}ms p99={:.3}ms rps={:.2} conns={}",
            sample.label,
            sample.concurrency,
            sample.ok,
            sample.requests,
            sample.p50_ms,
            sample.p95_ms,
            sample.p99_ms,
            sample.throughput_rps,
            sample.server_connections
        );
    };

    // 1. 冷启动与预热：同一进程内首次请求与 HEAD 预热后首次请求的对照。
    let cold = MockProvider::start(MockConfig::default());
    let (cold_first, cold_ok) = send_once(&cold.url);
    assert!(cold_ok, "冷启动首个请求必须成功");
    emit(&Sample {
        label: "cold_first".to_owned(),
        concurrency: 1,
        requests: 1,
        ok: 1,
        p50_ms: cold_first.as_secs_f64() * 1_000.0,
        p95_ms: cold_first.as_secs_f64() * 1_000.0,
        p99_ms: cold_first.as_secs_f64() * 1_000.0,
        throughput_rps: 1.0 / cold_first.as_secs_f64().max(0.000_001),
        server_connections: cold.stats.connections.load(Ordering::Relaxed),
        server_requests: cold.stats.requests.load(Ordering::Relaxed),
    });

    let prewarm = MockProvider::start(MockConfig::default());
    let prewarm_started = Instant::now();
    let warmup = agent_run_prewarm_provider_transport(AgentRunProviderPrewarmInput {
        protocol: ProviderStreamProtocol::OpenAiCompatible,
        wire_transport: ProviderStreamingWireTransport::Http,
        request_plan: plan(&prewarm.url),
        websocket_url: None,
        enable_request_compression: false,
        timeout: Duration::from_secs(5),
    });
    assert_eq!(
        warmup.expect("预热必须成功"),
        ProviderStreamingWireTransport::Http
    );
    let prewarm_ms = prewarm_started.elapsed().as_secs_f64() * 1_000.0;
    let (prewarm_first, prewarm_ok) = send_once(&prewarm.url);
    assert!(prewarm_ok, "预热后首个请求必须成功");
    emit(&Sample {
        label: "prewarm_head_plus_first".to_owned(),
        concurrency: 1,
        requests: 1,
        ok: 1,
        p50_ms: prewarm_ms + prewarm_first.as_secs_f64() * 1_000.0,
        p95_ms: prewarm_ms + prewarm_first.as_secs_f64() * 1_000.0,
        p99_ms: prewarm_ms + prewarm_first.as_secs_f64() * 1_000.0,
        throughput_rps: 1.0 / (prewarm_ms / 1_000.0 + prewarm_first.as_secs_f64()).max(0.000_001),
        server_connections: prewarm.stats.connections.load(Ordering::Relaxed),
        server_requests: prewarm.stats.requests.load(Ordering::Relaxed),
    });

    // 2. 稳定态并发扫描：观察连接池复用、超时与吞吐拐点。
    for concurrency in [1_usize, 8, 32, 128] {
        let requests = batch_requests.max(concurrency * 2);
        let sample = run_batch(
            &prewarm.url,
            "steady",
            concurrency,
            requests,
            &prewarm.stats,
        );
        emit(&sample);
        if std::env::var("AXON_PROVIDER_BENCH_ALLOW_FAILURES").as_deref() != Ok("1") {
            assert_eq!(sample.ok, sample.requests, "稳定态不得有失败请求");
        }
    }
    let prefix_hits = prewarm.stats.prefix_hits.load(Ordering::Relaxed);
    let prefix_total = prewarm.stats.prefix_total.load(Ordering::Relaxed);
    let hit_rate = if prefix_total == 0 {
        1.0
    } else {
        prefix_hits as f64 / prefix_total as f64
    };
    println!(
        "[bench] cache_prefix_hits={prefix_hits}/{prefix_total} hit_rate={:.4}",
        hit_rate * 100.0
    );
    assert!(
        hit_rate >= 0.99,
        "Provider 可见缓存前缀命中率必须 ≥99%，实测 {prefix_hits}/{prefix_total}"
    );

    // 3. 断线重连：上游每应答一次即关闭连接，观察 transport 层是否能自愈。
    let reconnect = MockProvider::start(MockConfig {
        close_after_requests: 1,
        ..MockConfig::default()
    });
    emit(&run_batch(
        &reconnect.url,
        "close_every_1",
        16,
        batch_requests.max(32),
        &reconnect.stats,
    ));

    // 4. 上游 503 注入：观察失败传播与重试前基线。
    let failing = MockProvider::start(MockConfig {
        fail_every: 8,
        ..MockConfig::default()
    });
    emit(&run_batch(
        &failing.url,
        "fail_every_8",
        16,
        batch_requests.max(32),
        &failing.stats,
    ));
}
