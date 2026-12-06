use std::time::Duration;

use axon_provider_transport::PROVIDER_STREAM_IDLE_TIMEOUT_MS;

/// doctor 配置检查名称。
pub const DOCTOR_CHECK_CONFIG: &str = "config";
/// doctor CLI 检查名称。
pub const DOCTOR_CHECK_CLI: &str = "cli";
/// doctor 外部真实 provider 恢复验收回执检查名称。
pub const DOCTOR_CHECK_PROVIDER_RECOVERY: &str = "provider-recovery";
/// doctor vibe coding 预检检查名称。
pub const DOCTOR_CHECK_PREFLIGHT: &str = "preflight";
/// doctor provider 连通性检查名称。
pub const DOCTOR_CHECK_PROVIDER: &str = "provider";
/// doctor 工具注册表检查名称。
pub const DOCTOR_CHECK_TOOL: &str = "tool";
/// doctor MCP server 状态检查名称。
pub const DOCTOR_CHECK_MCP: &str = "mcp";
/// doctor memory store 状态检查名称。
pub const DOCTOR_CHECK_MEMORY: &str = "memory";

/// 人格内核与人格库检查项。
pub const DOCTOR_CHECK_PERSONA: &str = "persona";
/// doctor LSP / diagnostics 基线检查名称。
pub const DOCTOR_CHECK_LSP: &str = "lsp";
/// doctor 本地运行目录与数据可写性检查名称。
pub const DOCTOR_CHECK_RUNTIME: &str = "runtime";
/// doctor Daemon 后台租约检查名称。
pub const DOCTOR_CHECK_DAEMON: &str = "daemon";
/// doctor 跨平台最小 smoke 检查名称。
pub const DOCTOR_CHECK_SMOKE: &str = "smoke";
/// doctor 写路径与 WAL 运行态读数名称（仅 `--verbose` 参与全量检查）。
pub const DOCTOR_CHECK_STORE_IO: &str = "store-io";
/// doctor 存储不变式检查组名：一次跑 INV-2、INV-7a、INV-7b。
pub const DOCTOR_CHECK_INVARIANTS: &str = "invariants";
/// INV-2：结论状态的工作项必须带 `terminal_kind`。
pub const DOCTOR_CHECK_INV2: &str = "inv-2";
/// INV-7a：`recovering` 会话必须有在途工作项，否则应收敛回 `idle`。
pub const DOCTOR_CHECK_INV7A: &str = "inv-7a";
/// INV-7b：`recovering` 会话不得超过过期缓冲仍未收口。
pub const DOCTOR_CHECK_INV7B: &str = "inv-7b";
/// provider 连通性测试超时。
pub const PROVIDER_TEST_TIMEOUT_MS: u64 = 5_000;

/// Daemon Primary Turn 前台等待的整体上限。
///
/// 分层超时覆盖不了「回合没有任何终态」这一失败形态：provider 流空闲、工具预算与
/// 重试预算都只约束各自那一层，只要 Daemon 不落 `turn_completed` / `run_failed`，
/// 等待方就会永挂。必须有一条与内层预算正交的总闸，到点按失败收口。
///
/// 固定常量，不做可配：这是安全兜底而不是业务参数。`--timeout` 的语义是 provider
/// 流空闲超时，绝不能复用为整体等待上限，否则「健康但耗时较长」的回合会被误判失败。
pub(crate) const DAEMON_TURN_WAIT_LIMIT: Duration = Duration::from_secs(10 * 60);

/// 解析 provider 流式响应空闲超时。
#[must_use]
pub(crate) fn provider_stream_idle_timeout(timeout_seconds: Option<u64>) -> Duration {
    timeout_seconds
        .map(Duration::from_secs)
        .unwrap_or_else(|| Duration::from_millis(PROVIDER_STREAM_IDLE_TIMEOUT_MS))
}
