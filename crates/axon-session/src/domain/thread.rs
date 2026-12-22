//! Thread 领域模型与只读视图。

use serde::{Deserialize, Serialize};

use super::{ThreadSettings, Turn, TurnStatus};

/// Thread ID。
pub type ThreadId = String;

/// Thread 来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadSource {
    /// CLI run 入口。
    CliRun,
    /// TUI 入口。
    Tui,
    /// 远控入口。
    Remote,
}

/// Thread 状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadStatus {
    /// 未加载。
    NotLoaded,
    /// 空闲可继续。
    Idle,
    /// 正在运行。
    Active,
    /// 系统错误。
    SystemError,
    /// 已归档。
    Archived,
}

/// Thread 聚合。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    /// Thread ID。
    pub thread_id: ThreadId,
    /// 会话树根 ID。
    pub session_root_id: ThreadId,
    /// 父 thread ID。
    pub parent_thread_id: Option<ThreadId>,
    /// fork 来源 ID。
    pub forked_from_thread_id: Option<ThreadId>,
    /// Thread 名称。
    pub name: Option<String>,
    /// 当前状态。
    pub status: ThreadStatus,
    /// 来源。
    pub source: ThreadSource,
    /// 是否仅内存态。
    pub ephemeral: bool,
    /// 设置快照。
    pub settings: ThreadSettings,
    /// 子会话来源：用户可见的委派还是运行侧内务；非子会话为缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_origin: Option<String>,
    /// 创建时间。
    pub created_at_ms: u64,
    /// 更新时间。
    pub updated_at_ms: u64,
    /// 归档时间。
    pub archived_at_ms: Option<u64>,
}

/// Thread 摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSummary {
    /// Thread ID。
    pub thread_id: ThreadId,
    /// 父 thread ID。
    pub parent_thread_id: Option<ThreadId>,
    /// fork 来源 ID。
    pub forked_from_thread_id: Option<ThreadId>,
    /// 创建时间。
    pub created_at_ms: u64,
    /// 更新时间。
    pub updated_at_ms: u64,
    /// Thread 名称。
    pub name: Option<String>,
    /// Provider 名称。
    pub provider: String,
    /// 模型名称。
    pub model: String,
    /// 工作目录。
    pub cwd: String,
    /// 状态。
    pub status: ThreadStatus,
    /// 子会话来源；非子会话为缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_origin: Option<String>,
    /// 末轮状态；没有轮次时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_status: Option<TurnStatus>,
    /// 末轮记录时间；没有轮次时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_at_ms: Option<u64>,
    /// Turn 数。
    pub turn_count: usize,
}

/// Thread 列表查询。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadListQuery {
    /// 返回数量上限。
    pub limit: usize,
    /// 游标；格式由应用服务维护，不暴露存储路径。
    pub cursor: Option<String>,
    /// 工作目录过滤。
    pub cwd: Option<String>,
    /// 是否只返回已归档 thread。
    pub archived: Option<bool>,
}

/// Thread 列表页。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSummaryPage {
    /// 总记录数，已应用过滤条件但未应用 limit。
    pub total_records: usize,
    /// 下一页游标。
    pub next_cursor: Option<String>,
    /// 当前页摘要。
    pub threads: Vec<ThreadSummary>,
}

/// Thread 详情。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadDetail {
    /// Thread 聚合。
    pub thread: Thread,
    /// 可见 turns。
    pub turns: Vec<Turn>,
    /// 最新压缩后的模型历史。
    pub compacted_history: Option<ThreadCompaction>,
    /// 当前活跃窗口中已折叠为单行定位符的工具回执 `provider_call_id` 集合。
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub folded_tool_call_ids: std::collections::BTreeSet<String>,
}

/// Thread 窗口轮转投影。
///
/// 不启用 `deny_unknown_fields`：旧日志里的 `beforeTokens` / `afterTokens` 已随换窗读数
/// 整体下线，反序列化时必须静默忽略，否则曾换过窗的历史会话会整条读不出来。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCompaction {
    /// FreshWindow 的 OpenAI-compatible messages JSON。
    pub history_json: String,
    /// 首个仍然可见的 Turn sequence；它之前的轮次已经并入本 checkpoint。
    ///
    /// 换窗那一轮的回复在换窗之后才产生，压缩摘要里不可能包含它，因此边界取「包含」：
    /// 恢复时保留 `sequence >= through_sequence` 的轮次。
    pub through_sequence: u64,
    /// Session Notes 生成并通过完整性门禁的 canonical checkpoint。
    pub checkpoint_text: String,
    /// 记录时间。
    pub recorded_at_ms: u64,
    /// 换窗发生在轮次中途时的轮内断点：恢复时只重放断点之后的项，
    /// 不再把该轮在换窗前积累的多个窗口历史整段重放。
    ///
    /// 旧快照没有该字段（反序列化为 `None`），恢复侧退回按 `through_sequence` 的整轮口径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary: Option<ThreadCompactionBoundary>,
}

/// 换窗在轮次中途的断点。
///
/// `through_sequence` 只定位到轮；长任务的工具循环里换窗发生在轮次中途，需要把
/// 「快照已经覆盖到该轮哪里」也记下来，否则恢复时按整轮过滤会把换窗前积累的
/// 多个窗口历史重新装回模型上下文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCompactionBoundary {
    /// 换窗发生时所在轮次的 ID（轮序会因补号或重启漂移，ID 稳定）。
    pub turn_id: String,
    /// 快照提交时该轮已有的历史项数量（下标上界，不含）；无 provider_turn_id 的项按它切。
    pub item_count: u64,
    /// 快照提交时该轮已落盘的最大 `provider_turn_id`；该轮中它之后产生的项才需要重放。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_turn_id: Option<u64>,
}
