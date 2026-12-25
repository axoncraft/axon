//! 兼容转接面：Memory 写入范围与回执统一指向 Markdown 卡片实现。

pub use crate::memory_tool_write::CanonicalWriteReport;
/// 兼容旧导出名：统一指向新的卡片写入回执。
pub type MemoryWriteTriggerReport = CanonicalWriteReport;
pub use axon_memory::{
    MemoryWriteScope, memory_scope_refs, memory_scope_refs_with_namespace, personal_memory_scope,
};

/// 默认写入重要度（basis points）。
pub const MEMORY_WRITE_TRIGGER_DEFAULT_IMPORTANCE_BASIS_POINTS: u16 = 8_000;
