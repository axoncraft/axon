//! Provider transport 内部运行限制。

/// Provider 流式响应的单次等待上限：两个流事件之间允许的最长静默。
///
/// 对齐 DSH 的 `DEFAULT_STREAM_IDLE_TIMEOUT_MS = 300_000`：同一个 deadline 覆盖
/// 每一次等待，建连、上传、等首字节与流内空闲共用同一预算，不拆分阶段档位。
pub const PROVIDER_STREAM_IDLE_TIMEOUT_MS: u64 = 300_000;
/// Provider 调用进度回调的节拍。
pub const PROVIDER_CALL_PROGRESS_TICK_MS: u64 = 250;
/// Provider HTTP 建连超时时间。
pub const PROVIDER_HTTP_CONNECT_TIMEOUT_MS: u64 = 10_000;
/// Provider HTTP 空闲连接在池中的保留时间。
pub const PROVIDER_HTTP_POOL_IDLE_TIMEOUT_MS: u64 = 1_800_000;
/// Provider HTTP 每个 host 保留的最大空闲连接数，覆盖高并发下的复用需求。
pub const PROVIDER_HTTP_POOL_MAX_IDLE_PER_HOST: usize = 128;
/// Provider HTTP TCP keepalive 探测间隔。
pub const PROVIDER_HTTP_TCP_KEEPALIVE_MS: u64 = 60_000;
/// Provider WebSocket 建连超时时间，对齐 Codex。
pub const PROVIDER_WEBSOCKET_CONNECT_TIMEOUT_MS: u64 = 15_000;
/// Provider WebSocket 逻辑会话空闲保留时间。
pub const PROVIDER_WEBSOCKET_SESSION_IDLE_TIMEOUT_MS: u64 = 1_800_000;
/// Provider 限流桶的空闲回收周期。
pub const PROVIDER_RATE_BUCKET_IDLE_TIMEOUT_MS: u64 = 1_800_000;
/// Provider WebSocket 单条物理连接的最大复用寿命。
pub const PROVIDER_WEBSOCKET_CONNECTION_MAX_AGE_MS: u64 = 3_300_000;
/// Provider transport 取消轮询间隔。
/// Provider HTTP non-stream fallback 最大超时时间。
pub const PROVIDER_HTTP_NON_STREAM_FALLBACK_TIMEOUT_MS: u64 = 30_000;
