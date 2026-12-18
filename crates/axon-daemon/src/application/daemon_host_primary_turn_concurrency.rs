//! 主 turn 并发上限的运行期配置句柄。
//!
//! 单独成篇：宿主本体接近行数硬限，这里只放并发上限的 builder 与共享句柄。

use std::sync::{Arc, atomic::AtomicUsize};

use super::DaemonHost;
use crate::ports::ProcessIdentity;
use axon_session::RuntimeStore;
use axon_session_runtime::{EventPublisher, RuntimeClock, TurnExecutor};

impl<S, E, P, C, I> DaemonHost<S, E, P, C, I>
where
    S: RuntimeStore + Clone + 'static,
    E: TurnExecutor + Clone + 'static,
    P: EventPublisher + Clone + 'static,
    C: RuntimeClock + Clone + 'static,
    I: ProcessIdentity + Clone + 'static,
{
    /// 设置主 turn 最大并发 session 数；小于 1 的值按 1 处理。
    #[must_use]
    pub fn with_primary_turn_max_concurrency(mut self, max_concurrency: usize) -> Self {
        self.primary_turn_max_concurrency = Arc::new(AtomicUsize::new(max_concurrency.max(1)));
        self
    }

    /// 共享并发上限句柄，供配置热刷新更新当前上限。
    #[must_use]
    pub fn primary_turn_max_concurrency_handle(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.primary_turn_max_concurrency)
    }
}
