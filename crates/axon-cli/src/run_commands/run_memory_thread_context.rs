//! 前台线索与未闭合承诺的会话态读写（持久化在 `<axon_root>/data/session-threads/*.json`）。
//!
//! 读写分离：只有读侧 `prepare_memory_thread_context` 进入模型 payload（无副作用、逐字节一致），
//! 写入侧 `maintain_memory_thread` 由每轮准备阶段调用一次。线索与承诺不再写入长期记忆库。

use std::path::Path;

use axon_config::AxonConfig;

use super::session_thread_store::{
    THREADS_ENABLED_DEFAULT, ThreadScope, maintain_session_thread, render_session_thread,
};

const LOCAL_USER_REF: &str = "user:local";
const THREAD_NAMESPACE: &str = "memory-scope:local";

fn local_scope(session_ref: &str) -> ThreadScope<'_> {
    ThreadScope {
        namespace_ref: THREAD_NAMESPACE,
        user_ref: LOCAL_USER_REF,
        session_ref,
    }
}

/// 读取指定会话既有线索与承诺并渲染成动态上下文段；无内容时返回 `None`。
pub(super) fn prepare_memory_thread_context(
    axon_root: &Path,
    _config: &AxonConfig,
    session_ref: &str,
    tz_offset_min: i32,
) -> Option<String> {
    if !THREADS_ENABLED_DEFAULT {
        return None;
    }
    render_session_thread(axon_root, &local_scope(session_ref), tz_offset_min)
}

/// 维护本轮会话的前台线索与未闭合承诺，返回新写入的承诺 ID。
pub(super) fn maintain_memory_thread(
    axon_root: &Path,
    _config: &AxonConfig,
    session_ref: &str,
    prompt: &str,
    now_ms: i64,
) -> Option<String> {
    if !THREADS_ENABLED_DEFAULT {
        return None;
    }
    maintain_session_thread(axon_root, &local_scope(session_ref), prompt, now_ms)
}

#[cfg(test)]
#[path = "run_memory_thread_context_tests.rs"]
mod tests;
