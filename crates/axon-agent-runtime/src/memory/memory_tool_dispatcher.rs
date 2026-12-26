//! Canonical builtin Memory 工具执行边界（直连 `axon-memory` Markdown 卡片内核）。

use std::{path::Path, time::Duration};

use axon_config::AxonConfig;
use axon_domain::{AxonError, AxonOwnerId, AxonResult, MemoryId};
use axon_memory::{MemoryHybridScope, MemoryWriteScope, personal_memory_scope};

pub use crate::memory_tool_write::{CanonicalWriteExtras, CanonicalWriteReport};
use crate::memory_tool_write::{execute_write_in_cwd, execute_write_in_cwd_on_hub};

/// 扩展写入参数别名。
pub type CanonicalMemoryWriteExtras<'a> = CanonicalWriteExtras<'a>;
/// 写入回执别名。
pub type CanonicalMemoryWriteReport = CanonicalWriteReport;

/// 受信任的 Memory 运行时作用域。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryToolScope {
    /// Coding Agent 的 owner-scoped Personal Memory。
    Personal {
        /// 稳定 AxonOwnerId。
        owner_id: AxonOwnerId,
    },
    /// Coding Agent 的 workspace-scoped Memory。
    Workspace {
        /// 已由 Coding Agent runtime 绑定的 Workspace scope。
        scope: MemoryWriteScope,
    },
}

impl MemoryToolScope {
    pub(crate) fn hybrid_scope(&self) -> AxonResult<MemoryHybridScope> {
        match self {
            Self::Personal { owner_id } => {
                let scope = personal_memory_scope(owner_id.as_str());
                let user_ref = scope.user_ref.ok_or_else(|| {
                    AxonError::tool_invalid_arguments("Personal Memory 缺少稳定 owner")
                })?;
                Ok(MemoryHybridScope {
                    user_ref: Some(user_ref),
                    namespace_ref: scope.namespace_ref,
                })
            }
            Self::Workspace { scope } => Ok(MemoryHybridScope {
                user_ref: scope.user_ref.clone(),
                namespace_ref: scope.namespace_ref.clone(),
            }),
        }
    }
}

/// canonical Memory 查询输入；scope 只能由可信运行时构造。
pub struct CanonicalMemorySearchInput<'a> {
    /// Axon 配置路径。
    pub config_path: &'a Path,
    /// 已加载配置。
    pub config: &'a AxonConfig,
    /// 可信作用域。
    pub scope: &'a MemoryToolScope,
    /// 语义查询。
    pub query: &'a str,
    /// 最大返回条目数。
    pub limit: usize,
    /// 查询时间。
    pub now_ms: u64,
    /// 可选更新时间窗 `[start_ms, end_ms]`；`None` 表示不按时间收窄。
    pub time_range: Option<(i64, i64)>,
}

/// canonical Memory 写入输入；scope 只能由可信运行时构造。
pub struct CanonicalMemoryWriteInput<'a> {
    /// Axon 配置路径。
    pub config_path: &'a Path,
    /// 已加载配置。
    pub config: &'a AxonConfig,
    /// 可信作用域。
    pub scope: &'a MemoryToolScope,
    /// 会话 ID。
    pub conversation_id: &'a str,
    /// turn ID。
    pub turn_id: &'a str,
    /// 记忆类型。
    pub kind: &'a str,
    /// 记忆摘要。
    pub summary: &'a str,
    /// 证据摘要。
    pub evidence: &'a str,
    /// 被覆盖的真实 Memory ID。
    pub supersedes_memory_ids: Vec<MemoryId>,
    /// 写入时间。
    pub now_ms: u64,
}

/// canonical Memory 工具执行器。
#[derive(Debug, Clone, Copy)]
pub struct MemoryToolDispatcher {
    timeout: Duration,
}

impl MemoryToolDispatcher {
    /// 创建执行器。
    #[must_use]
    pub const fn new(timeout: Duration) -> Self {
        Self { timeout }
    }

    /// 未显式给出毫秒时间窗时，从查询文本里的相对时间词推断闭区间。
    ///
    /// 这是全仓唯一的相对时间推断入口：canonical 工具派发与 axon-cli 工具编排器
    /// 都必须调它，禁止各自维护一份解析逻辑。
    pub fn infer_time_range_from_query(query: &str) -> Option<(i64, i64)> {
        let now = i64::try_from(now_ms()).ok()?;
        let tz_offset_min = chrono::Local::now().offset().local_minus_utc() / 60;
        let range = axon_memory::parse_temporal_hint(query, now, tz_offset_min)?;
        Some((range.start_ms, range.end_ms))
    }

    /// 在单个可信 scope 内执行 canonical Memory 查询。
    pub fn search_canonical(&self, input: CanonicalMemorySearchInput<'_>) -> AxonResult<String> {
        self.search_canonical_with_budget(input, None)
    }

    /// 带 token 预算的 canonical Memory 查询。
    pub fn search_canonical_with_budget(
        &self,
        input: CanonicalMemorySearchInput<'_>,
        max_tokens: Option<usize>,
    ) -> AxonResult<String> {
        self.search_scopes_combined(
            input.config_path,
            input.config,
            std::slice::from_ref(input.scope),
            input.query,
            input.limit,
            input.now_ms,
            input.time_range,
            max_tokens,
        )
    }

    /// 多作用域合并查询（一次 query embedding 跨 Personal 与 Workspace 共享）。
    #[allow(clippy::too_many_arguments)]
    pub fn search_scopes_combined(
        &self,
        config_path: &Path,
        config: &AxonConfig,
        scopes: &[MemoryToolScope],
        query: &str,
        limit: usize,
        now_ms: u64,
        time_range: Option<(i64, i64)>,
        max_tokens: Option<usize>,
    ) -> AxonResult<String> {
        self.search_scopes_combined_with_filters(
            config_path,
            config,
            scopes,
            query,
            limit,
            now_ms,
            time_range,
            max_tokens,
            None,
            None,
        )
    }

    /// 多作用域合并查询，支持可选 `kinds`、`modality` 与 `max_tokens` 过滤。
    #[allow(clippy::too_many_arguments)]
    pub fn search_scopes_combined_with_filters(
        &self,
        config_path: &Path,
        config: &AxonConfig,
        scopes: &[MemoryToolScope],
        query: &str,
        limit: usize,
        now_ms: u64,
        time_range: Option<(i64, i64)>,
        max_tokens: Option<usize>,
        kinds: Option<Vec<axon_domain::MemoryKind>>,
        modality: Option<String>,
    ) -> AxonResult<String> {
        let query = query.trim();
        if query.is_empty() || limit == 0 || scopes.is_empty() {
            return Err(AxonError::tool_invalid_arguments(
                "memory_search query、limit 与 scope 无效",
            ));
        }
        let hybrid_scopes = scopes
            .iter()
            .map(MemoryToolScope::hybrid_scope)
            .collect::<AxonResult<Vec<_>>>()?;
        axon_memory::memory_query_summary_for_scopes_filtered(
            config_path,
            config,
            query,
            limit,
            now_ms,
            self.timeout,
            &hybrid_scopes,
            time_range,
            max_tokens,
            kinds,
            modality,
        )
        .map_err(AxonError::runtime_protocol)
    }

    /// 基础写入（不带扩展字段）。
    pub fn write_canonical(
        &self,
        input: CanonicalMemoryWriteInput<'_>,
    ) -> AxonResult<CanonicalWriteReport> {
        execute_write_in_cwd(&input, None, &CanonicalWriteExtras::default())
    }

    /// 按给定 cwd 解析 Workspace 作用域写入（支持 title/trigger_cue/tags/body 与原地修订）。
    pub fn write_canonical_in_cwd(
        &self,
        input: CanonicalMemoryWriteInput<'_>,
        cwd: &Path,
        extra: &CanonicalWriteExtras<'_>,
    ) -> AxonResult<CanonicalWriteReport> {
        execute_write_in_cwd(&input, Some(cwd), extra)
    }

    /// 在指定 `MemoryHub` 上执行写入（HTTP 适配器绑定自身 `axon_root` 时使用，避免全局缓存串根）。
    pub fn write_canonical_on_hub(
        &self,
        hub: &std::sync::Arc<axon_memory::MemoryHub>,
        input: CanonicalMemoryWriteInput<'_>,
        cwd: &Path,
        extra: &CanonicalWriteExtras<'_>,
    ) -> AxonResult<CanonicalWriteReport> {
        execute_write_in_cwd_on_hub(hub, &input, Some(cwd), extra)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_tool_scope_maps_to_hybrid_scope() {
        let personal = MemoryToolScope::Personal {
            owner_id: AxonOwnerId::parse("owner_550e8400-e29b-41d4-a716-446655440000")
                .expect("owner"),
        }
        .hybrid_scope()
        .expect("personal scope");
        assert!(personal.user_ref.is_some());

        let scope = MemoryToolScope::Workspace {
            scope: MemoryWriteScope {
                namespace_ref: "workspace:repo".to_owned(),
                repo_ref: Some("repo".to_owned()),
                user_ref: None,
            },
        }
        .hybrid_scope()
        .expect("workspace scope");
        assert!(scope.user_ref.is_none());
        assert_eq!(scope.namespace_ref, "workspace:repo");
    }

    #[test]
    fn canonical_write_persists_markdown_and_supersedes() {
        let temp = axon_test_support::test_temp_dir();
        let axon_root = temp.path().join("root");
        std::fs::create_dir_all(&axon_root).expect("mkdir axon_root");
        let config_path = axon_root.join("config.toml");
        std::fs::write(&config_path, "").expect("写测试配置");
        let mut config = AxonConfig::default();
        config.memory.embedding.enabled = false;
        let ws = temp.path().join("ws");
        std::fs::create_dir_all(&ws).expect("mkdir ws");
        let ws_scope = axon_memory::memory_scope_refs_in_axon_root(&ws, &axon_root);
        let scope = MemoryToolScope::Workspace { scope: ws_scope };
        let dispatcher = MemoryToolDispatcher::new(Duration::from_secs(1));
        let first = dispatcher
            .write_canonical_in_cwd(
                CanonicalMemoryWriteInput {
                    config_path: &config_path,
                    config: &config,
                    scope: &scope,
                    conversation_id: "conv-1",
                    turn_id: "turn-1",
                    kind: "knowledge",
                    summary: "第一版构建命令使用 cargo build",
                    evidence: "用户 2026-12-24 确认",
                    supersedes_memory_ids: Vec::new(),
                    now_ms: 1_700_000_000_000,
                },
                &ws,
                &CanonicalWriteExtras::default(),
            )
            .expect("首次写入");
        assert!(first.admission_accepted, "{:?}", first.admission_reason);
        let first_id = first.memory_id.expect("应有 memory_id").0;

        let second = dispatcher
            .write_canonical_in_cwd(
                CanonicalMemoryWriteInput {
                    config_path: &config_path,
                    config: &config,
                    scope: &scope,
                    conversation_id: "conv-1",
                    turn_id: "turn-2",
                    kind: "knowledge",
                    summary: "构建命令改用 cargo build --release",
                    evidence: "用户 2026-12-24 改定",
                    supersedes_memory_ids: vec![MemoryId(first_id)],
                    now_ms: 1_700_000_010_000,
                },
                &ws,
                &CanonicalWriteExtras::default(),
            )
            .expect("替代写入");
        assert_eq!(second.superseded_memory_ids, vec![MemoryId(first_id)]);

        let hub = axon_memory::MemoryHub::shared_for_config(&config_path, &config).expect("hub");
        let second_id = second.memory_id.unwrap().0;
        assert!(
            hub.find_card_anywhere(second_id, 1_700_000_020_000)
                .is_some()
        );
        assert!(
            hub.find_card_anywhere(first_id, 1_700_000_020_000)
                .is_some()
        );
    }

    #[test]
    fn relative_time_hint_becomes_time_range_but_fuzzy_words_do_not() {
        for query in ["昨天的日志", "上周三那个方案", "近3天", "本月的花费"] {
            let range = MemoryToolDispatcher::infer_time_range_from_query(query)
                .unwrap_or_else(|| panic!("{query} 应解析出时间窗"));
            assert!(range.0 <= range.1, "{query} 的时间窗必须有序");
        }
        for query in ["最近3天", "之前那个方案", "上次说的配置", "部署脚本", ""]
        {
            assert!(
                MemoryToolDispatcher::infer_time_range_from_query(query).is_none(),
                "{query} 不应被解析成时间窗"
            );
        }
    }
}
