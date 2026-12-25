//! 远端 HTTP embedding：请求计划、响应解析与带 LRU 缓存的查询/文档向量生成。

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axon_config::{AxonConfig, ModelConfig, ProviderConfig, provider_credential};
use axon_domain::AxonResult;
use axon_rustls_provider::ensure_rustls_crypto_provider;

#[path = "provider.rs"]
mod provider_plan;

pub use provider_plan::{
    MEMORY_EMBEDDING_ARK_MULTIMODAL_PATH, MEMORY_EMBEDDING_DASHSCOPE_PATH,
    MEMORY_EMBEDDING_OPENAI_PATH, MEMORY_EMBEDDING_PROVIDER_DASHSCOPE,
    MEMORY_EMBEDDING_PROVIDER_OPENAI, MEMORY_EMBEDDING_PROVIDER_OPENAI_CHAT,
    MEMORY_EMBEDDING_PROVIDER_VOLCENGINE_ARK_MULTIMODAL,
    MEMORY_EMBEDDING_REASON_RAW_RESPONSE_CLOSED, MEMORY_EMBEDDING_REASON_REMOTE_BODY_CLOSED,
    MEMORY_EMBEDDING_REASON_REQUEST_PLANNED, MemoryEmbeddingAuthHeaderPlan,
    MemoryEmbeddingCredentialPlan, MemoryEmbeddingHttpHeader, MemoryEmbeddingMultimodalContent,
    MemoryEmbeddingMultimodalRequestInput, MemoryEmbeddingProviderRuntime,
    MemoryEmbeddingRequestInput, MemoryEmbeddingRequestPlan, MemoryEmbeddingResponseVectors,
    multimodal_embedding_provider_supported,
};

/// 查询向量已生成。
pub const MEMORY_QUERY_EMBEDDING_GENERATED: &str = "generated";
/// 查询向量已禁用。
pub const MEMORY_QUERY_EMBEDDING_DISABLED: &str = "disabled";
/// 查询向量降级（返回关键词检索并附原因）。
pub const MEMORY_QUERY_EMBEDDING_FALLBACK: &str = "fallback";
const PREWARM_INPUT: &str = "axon connection prewarm";
const LRU_CAPACITY: usize = 2_048;

/// 查询向量生成报告。
#[derive(Debug, Clone, PartialEq)]
pub struct QueryEmbeddingReport {
    /// 文本向量。
    pub embedding: Option<Vec<f32>>,
    /// 多模态图像路向量（若有）。
    pub image_embedding: Option<Vec<f32>>,
    /// 状态代码。
    pub status: &'static str,
    /// 降级原因。
    pub reason: Option<String>,
}

/// 生成 provider-specific 请求计划。
pub fn plan_memory_embedding(
    input: &MemoryEmbeddingRequestInput,
) -> AxonResult<MemoryEmbeddingRequestPlan> {
    MemoryEmbeddingProviderRuntime.plan_provider(input)
}

/// 生成多模态请求计划。
pub fn plan_memory_embedding_multimodal(
    input: &MemoryEmbeddingMultimodalRequestInput,
) -> AxonResult<MemoryEmbeddingRequestPlan> {
    MemoryEmbeddingProviderRuntime.plan_multimodal_provider(input)
}

/// 解析 OpenAI 兼容响应首向量。
pub fn parse_memory_embedding_response(
    body_text: &str,
    expected_dimension: usize,
) -> AxonResult<Vec<f32>> {
    MemoryEmbeddingProviderRuntime.parse_openai_response(body_text, expected_dimension)
}

/// 解析多模态响应向量。
pub fn parse_memory_embedding_vectors(
    body_text: &str,
    expected_dimension: usize,
) -> AxonResult<MemoryEmbeddingResponseVectors> {
    MemoryEmbeddingProviderRuntime.parse_openai_vectors(body_text, expected_dimension)
}

/// 预热 DNS/TCP/TLS 连接。
pub fn prewarm_memory_embedding(config: &AxonConfig, timeout: Duration) -> Result<(), String> {
    if !config.memory.embedding.enabled {
        return Ok(());
    }
    let (model, provider) = resolve_embedding_model(config)
        .ok_or_else(|| "memory embedding model missing".to_owned())?;
    let plan = plan_memory_embedding(&MemoryEmbeddingRequestInput {
        provider_protocol: provider.protocol.clone(),
        base_url: provider.base_url.clone(),
        model_id: model.id.clone(),
        input_text: PREWARM_INPUT.to_owned(),
        api_key_env: provider.api_key_env.clone(),
        api_key: resolve_api_key(provider),
        expected_dimension: config.memory.embedding.dimension,
    })
    .map_err(|error| format!("embedding plan failed: {error:?}"))?;
    let mut outbound = agent()
        .head(&plan.url)
        .config()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build();
    outbound = apply_headers(outbound, &plan)?;
    outbound
        .call()
        .map(|_| ())
        .map_err(|error| format!("Memory embedding prewarm failed: {error}"))
}

/// 生成查询向量（带进程内 2048 条 LRU 缓存与 singleflight）。
#[must_use]
pub fn memory_query_embedding_with_images(
    config: &AxonConfig,
    prompt: &str,
    image_urls: &[String],
    timeout: Duration,
) -> QueryEmbeddingReport {
    if !config.memory.embedding.enabled {
        return QueryEmbeddingReport {
            embedding: None,
            image_embedding: None,
            status: MEMORY_QUERY_EMBEDDING_DISABLED,
            reason: None,
        };
    }
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return fallback_report("query text is empty", None);
    }
    let cache_key = query_embedding_cache_key(
        &config.memory.embedding.model,
        config.memory.embedding.dimension,
        trimmed,
        image_urls,
    );
    if image_urls.is_empty()
        && let Some(cached) = lru_get(&cache_key)
    {
        return QueryEmbeddingReport {
            embedding: Some(cached),
            image_embedding: None,
            status: MEMORY_QUERY_EMBEDDING_GENERATED,
            reason: None,
        };
    }

    // 进程内 singleflight：相同 query 并发请求合并为 1 次远端 HTTP；leader 使用 RAII 保证任何早退都不死锁。
    let leader = if image_urls.is_empty() {
        match acquire_flight(&cache_key) {
            FlightGuard::Waiter(result) => return result,
            FlightGuard::Leader(guard) => Some(guard),
        }
    } else {
        None
    };

    let finish = |report: QueryEmbeddingReport| -> QueryEmbeddingReport {
        if let Some(guard) = leader {
            guard.finish(report.clone());
        }
        report
    };

    let Some((model, provider)) = resolve_embedding_model(config) else {
        return finish(fallback_report("memory embedding model missing", None));
    };
    let images: &[String] = if image_urls.iter().any(|url| !url.trim().is_empty()) {
        if multimodal_embedding_provider_supported(&provider.protocol) {
            image_urls
        } else {
            &[]
        }
    } else {
        &[]
    };
    let plan = if images.is_empty() {
        plan_memory_embedding(&MemoryEmbeddingRequestInput {
            provider_protocol: provider.protocol.clone(),
            base_url: provider.base_url.clone(),
            model_id: model.id.clone(),
            input_text: trimmed.to_owned(),
            api_key_env: provider.api_key_env.clone(),
            api_key: resolve_api_key(provider),
            expected_dimension: config.memory.embedding.dimension,
        })
    } else {
        plan_memory_embedding_multimodal(&MemoryEmbeddingMultimodalRequestInput {
            provider_protocol: provider.protocol.clone(),
            base_url: provider.base_url.clone(),
            model_id: model.id.clone(),
            contents: vec![MemoryEmbeddingMultimodalContent {
                text: Some(trimmed.to_owned()),
                image_url: images.first().cloned(),
                video_url: None,
            }],
            api_key_env: provider.api_key_env.clone(),
            api_key: resolve_api_key(provider),
            expected_dimension: config.memory.embedding.dimension,
            dashscope_enable_fusion: true,
        })
    };
    let Ok(plan) = plan else {
        return finish(fallback_report("embedding request plan invalid", None));
    };
    let body = match send_post(&plan, timeout) {
        Ok(body) => body,
        Err(error) => {
            return finish(fallback_report(
                "embedding provider unavailable",
                Some(error),
            ));
        }
    };
    let report = match parse_memory_embedding_vectors(&body, config.memory.embedding.dimension) {
        Ok(vectors) => {
            if images.is_empty() {
                lru_put(cache_key.clone(), vectors.primary.clone());
            }
            QueryEmbeddingReport {
                embedding: Some(vectors.primary),
                image_embedding: vectors.secondary,
                status: MEMORY_QUERY_EMBEDDING_GENERATED,
                reason: None,
            }
        }
        Err(error) => fallback_report("embedding response invalid", Some(format!("{error:?}"))),
    };
    finish(report)
}

/// 非阻塞查询进程 LRU 缓存中的向量（不触发远端 HTTP）。
#[must_use]
pub fn peek_cached_embedding(config: &AxonConfig, text: &str) -> Option<Vec<f32>> {
    if !config.memory.embedding.enabled {
        return None;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let key = query_embedding_cache_key(
        &config.memory.embedding.model,
        config.memory.embedding.dimension,
        trimmed,
        &[],
    );
    lru_get(&key)
}

/// 生成单段文档向量（写入后台异步任务调用；不污染查询 LRU 缓存）。
pub fn embed_document_text(
    config: &AxonConfig,
    text: &str,
    timeout: Duration,
) -> Result<Vec<f32>, String> {
    if !config.memory.embedding.enabled {
        return Err("embedding disabled".to_owned());
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("document text is empty".to_owned());
    }
    let (model, provider) = resolve_embedding_model(config)
        .ok_or_else(|| "memory embedding model missing".to_owned())?;
    let plan = plan_memory_embedding(&MemoryEmbeddingRequestInput {
        provider_protocol: provider.protocol.clone(),
        base_url: provider.base_url.clone(),
        model_id: model.id.clone(),
        input_text: trimmed.to_owned(),
        api_key_env: provider.api_key_env.clone(),
        api_key: resolve_api_key(provider),
        expected_dimension: config.memory.embedding.dimension,
    })
    .map_err(|e| format!("embedding request plan invalid: {e:?}"))?;
    let body = send_post(&plan, timeout)?;
    let vectors = parse_memory_embedding_vectors(&body, config.memory.embedding.dimension)
        .map_err(|e| format!("embedding response invalid: {e:?}"))?;
    Ok(vectors.primary)
}

/// 预热用的模型解析（检查 enabled、supports_embedding 与配置名匹配）。
pub fn resolve_embedding_model(config: &AxonConfig) -> Option<(&ModelConfig, &ProviderConfig)> {
    let model = config.models.iter().find(|model| {
        config.model_is_enabled(model)
            && model.supports_embedding
            && (model.name == config.memory.embedding.model
                || model.id == config.memory.embedding.model)
    })?;
    let provider = config.enabled_provider(&model.provider)?;
    Some((model, provider))
}

fn send_post(plan: &MemoryEmbeddingRequestPlan, timeout: Duration) -> Result<String, String> {
    let mut outbound = agent()
        .post(&plan.url)
        .config()
        .timeout_global(Some(timeout))
        .build();
    outbound = apply_headers(outbound, plan)?;
    outbound
        .send(&plan.body_text)
        .map_err(|error| error.to_string())?
        .body_mut()
        .read_to_string()
        .map_err(|error| format!("read body failed: {error}"))
}

fn apply_headers<B>(
    mut builder: ureq::RequestBuilder<B>,
    plan: &MemoryEmbeddingRequestPlan,
) -> Result<ureq::RequestBuilder<B>, String> {
    for header in &plan.headers {
        builder = builder.header(&header.name, &header.value);
    }
    if let Some(auth) = plan.auth_header.as_ref() {
        let key = match &auth.credential {
            MemoryEmbeddingCredentialPlan::ApiKey(value) => value.clone(),
            MemoryEmbeddingCredentialPlan::Env { name } => {
                provider_credential(name).ok_or_else(|| format!("API key env not set: {name}"))?
            }
        };
        builder = builder.header(&auth.header_name, format!("{}{}", auth.value_prefix, key));
    }
    Ok(builder)
}

fn agent() -> ureq::Agent {
    static AGENT: OnceLock<Mutex<Option<(String, ureq::Agent)>>> = OnceLock::new();
    axon_proxy::ureq_support::cached_agent(&AGENT, |proxy| {
        ensure_rustls_crypto_provider();
        ureq::Agent::config_builder().proxy(proxy).build().into()
    })
}

fn resolve_api_key(provider: &ProviderConfig) -> Option<String> {
    provider
        .api_key
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            provider
                .api_key_env
                .as_deref()
                .and_then(provider_credential)
        })
}

fn fallback_report(reason: &str, detail: Option<String>) -> QueryEmbeddingReport {
    let message = match detail {
        Some(detail) => format!("{reason}: {detail}"),
        None => reason.to_owned(),
    };
    QueryEmbeddingReport {
        embedding: None,
        image_embedding: None,
        status: MEMORY_QUERY_EMBEDDING_FALLBACK,
        reason: Some(message),
    }
}

fn prompt_hash(text: &str) -> String {
    format!("{:016x}", xxhash_rust::xxh3::xxh3_64(text.as_bytes()))
}

fn query_embedding_cache_key(
    model: &str,
    dimension: usize,
    prompt: &str,
    image_urls: &[String],
) -> String {
    let normalized = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let img_hash = if image_urls.is_empty() {
        0_u64
    } else {
        let mut h = xxhash_rust::xxh3::Xxh3::new();
        for url in image_urls {
            h.update(url.as_bytes());
            h.update(b"\x1f");
        }
        h.digest()
    };
    format!(
        "{model}:{dimension}:{}:{img_hash:016x}",
        prompt_hash(&normalized)
    )
}

#[derive(Default)]
struct LruCache {
    map: std::collections::HashMap<String, (Vec<f32>, u64)>,
    tick: u64,
}

fn lru_map() -> &'static Mutex<LruCache> {
    static MAP: OnceLock<Mutex<LruCache>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(LruCache::default()))
}

fn lru_get(key: &str) -> Option<Vec<f32>> {
    let mut guard = lru_map().lock().ok()?;
    let next_tick = guard.tick.wrapping_add(1);
    guard.tick = next_tick;
    let entry = guard.map.get_mut(key)?;
    entry.1 = next_tick;
    Some(entry.0.clone())
}

fn lru_put(key: String, value: Vec<f32>) {
    if let Ok(mut guard) = lru_map().lock() {
        let next_tick = guard.tick.wrapping_add(1);
        guard.tick = next_tick;
        guard.map.insert(key, (value, next_tick));
        if guard.map.len() > LRU_CAPACITY {
            let evict_n = (LRU_CAPACITY / 10).max(1);
            let mut order: Vec<(String, u64)> = guard
                .map
                .iter()
                .map(|(k, (_, t))| (k.clone(), *t))
                .collect();
            order.sort_by_key(|(_, t)| *t);
            for (k, _) in order.into_iter().take(evict_n) {
                guard.map.remove(&k);
            }
        }
    }
}

struct InFlightSlot {
    done: std::sync::Condvar,
    result: Mutex<Option<QueryEmbeddingReport>>,
}

type FlightMap = std::collections::HashMap<String, std::sync::Arc<InFlightSlot>>;

fn flight_map() -> &'static Mutex<FlightMap> {
    static MAP: OnceLock<Mutex<FlightMap>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

struct FlightLeaderGuard {
    key: String,
    finished: bool,
}

impl FlightLeaderGuard {
    fn finish(mut self, report: QueryEmbeddingReport) {
        self.finished = true;
        finish_flight(&self.key, report);
    }
}

impl Drop for FlightLeaderGuard {
    fn drop(&mut self) {
        if !self.finished {
            finish_flight(&self.key, fallback_report("singleflight aborted", None));
        }
    }
}

enum FlightGuard {
    Leader(FlightLeaderGuard),
    Waiter(QueryEmbeddingReport),
}

fn acquire_flight(key: &str) -> FlightGuard {
    let slot = {
        let mut map = flight_map()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = map.get(key) {
            Some(std::sync::Arc::clone(existing))
        } else {
            map.insert(
                key.to_owned(),
                std::sync::Arc::new(InFlightSlot {
                    done: std::sync::Condvar::new(),
                    result: Mutex::new(None),
                }),
            );
            None
        }
    };
    let Some(existing) = slot else {
        return FlightGuard::Leader(FlightLeaderGuard {
            key: key.to_owned(),
            finished: false,
        });
    };
    let mut guard = existing
        .result
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while guard.is_none() {
        guard = existing
            .done
            .wait(guard)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    FlightGuard::Waiter(
        guard
            .clone()
            .unwrap_or_else(|| fallback_report("singleflight canceled", None)),
    )
}

fn finish_flight(key: &str, report: QueryEmbeddingReport) {
    let slot = {
        let mut map = flight_map()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.remove(key)
    };
    if let Some(slot) = slot {
        if let Ok(mut res) = slot.result.lock() {
            *res = Some(report);
        }
        slot.done.notify_all();
    }
}

/// 把余弦距离归一化为可读的 `vector_distance`（余弦相似度 -> 1 - cos）。
#[must_use]
pub fn cosine_distance(a: &[f32], b: &[f32]) -> f32 {
    (1.0 - axon_memory_simd::cosine_similarity(a, b)).clamp(0.0, 2.0)
}

/// 内存向量存储（URI -> f32 向量），供 overlay 与内存检索共用。
#[derive(Debug, Default)]
pub struct MemoryVectorStore {
    inner: RwLock<std::collections::HashMap<String, std::sync::Arc<Vec<f32>>>>,
}

use std::sync::RwLock;

impl MemoryVectorStore {
    /// 写入或更新某 URI 的向量。
    pub fn put(&self, uri: &str, vector: Vec<f32>) {
        if let Ok(mut map) = self.inner.write() {
            map.insert(uri.to_owned(), std::sync::Arc::new(vector));
        }
    }

    /// 移除 URI 向量。
    pub fn remove(&self, uri: &str) {
        if let Ok(mut map) = self.inner.write() {
            map.remove(uri);
        }
    }

    /// 读取向量。
    #[must_use]
    pub fn get(&self, uri: &str) -> Option<std::sync::Arc<Vec<f32>>> {
        self.inner.read().ok()?.get(uri).cloned()
    }

    /// 对指定候选 URI 集合按查询向量打分，返回 `(uri, distance)` 前 `limit` 个。
    #[must_use]
    pub fn search_candidates(
        &self,
        query: &[f32],
        candidate_uris: &[String],
        limit: usize,
    ) -> Vec<(String, f32)> {
        let mut scored = Vec::with_capacity(candidate_uris.len());
        for uri in candidate_uris {
            if let Some(vec) = self.get(uri)
                && vec.len() == query.len()
            {
                scored.push((uri.clone(), cosine_distance(query, &vec)));
            }
        }
        scored.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(limit);
        scored
    }

    /// 向量条目数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.read().map_or(0, |m| m.len())
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_cache_key_normalizes_whitespace_and_includes_dimension() {
        let a = query_embedding_cache_key("m1", 1024, "hello   world", &[]);
        let b = query_embedding_cache_key("m1", 1024, "hello world", &[]);
        let c = query_embedding_cache_key("m1", 512, "hello world", &[]);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn singleflight_leader_drop_unblocks_waiters_without_deadlock() {
        let key = format!("sf-drop-test-{}", crate::now_unix_ms());
        let leader = match acquire_flight(&key) {
            FlightGuard::Leader(g) => g,
            FlightGuard::Waiter(_) => panic!("expected leader"),
        };
        let key_w = key.clone();
        let waiter = std::thread::spawn(move || acquire_flight(&key_w));
        std::thread::sleep(Duration::from_millis(30));
        drop(leader);
        let res = waiter.join().expect("waiter must unblock on leader drop");
        match res {
            FlightGuard::Waiter(report) => {
                assert_eq!(report.status, MEMORY_QUERY_EMBEDDING_FALLBACK);
            }
            FlightGuard::Leader(_) => panic!("expected waiter to receive abort fallback"),
        }
    }
}
