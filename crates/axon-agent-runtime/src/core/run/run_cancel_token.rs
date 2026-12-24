use std::collections::HashMap;
use std::sync::{
    Arc, Condvar, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use tokio::sync::Notify;

#[derive(Debug)]
struct CancellationState {
    cancelled: AtomicBool,
    /// 该取消是否来自用户对某个工具调用的手动终止。
    ///
    /// 与整轮中断、租约丢失和停机传播分开：只有「停止单个工具」会置位，
    /// 编排层据此把工具回执标成「用户已手动终止」。
    user_cancelled: AtomicBool,
    changed: Condvar,
    wait_lock: Mutex<()>,
    notify: Notify,
    children: Mutex<Vec<Weak<CancellationState>>>,
    /// 工具调用标识 → 可单独取消的子令牌。
    ///
    /// 保存弱引用：令牌随工具执行或前台 shell 会话释放后自动失效，不需要
    /// 额外注销，也不会把已经结束的调用留成可被再次取消的僵尸。
    tools: Mutex<HashMap<String, Weak<CancellationState>>>,
}

impl CancellationState {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            user_cancelled: AtomicBool::new(false),
            changed: Condvar::new(),
            wait_lock: Mutex::new(()),
            notify: Notify::new(),
            children: Mutex::new(Vec::new()),
            tools: Mutex::new(HashMap::new()),
        }
    }

    fn cancel(&self) {
        if self.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        self.wake();
    }

    /// 用户手动终止单个工具调用：记下来源后按普通取消唤醒等待方。
    fn cancel_by_user(&self) -> bool {
        if self.cancelled.swap(true, Ordering::SeqCst) {
            return false;
        }
        self.user_cancelled.store(true, Ordering::SeqCst);
        self.wake();
        true
    }

    fn wake(&self) {
        self.changed.notify_all();
        self.notify.notify_waiters();
        let children = {
            let mut children = self
                .children
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            children.retain(|child| child.strong_count() > 0);
            children
                .iter()
                .filter_map(Weak::upgrade)
                .collect::<Vec<_>>()
        };
        for child in children {
            child.cancel();
        }
    }

    fn register_child(&self, child: &Arc<Self>) {
        let mut children = self
            .children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.cancelled.load(Ordering::SeqCst) {
            drop(children);
            child.cancel();
            return;
        }
        children.retain(|candidate| candidate.strong_count() > 0);
        children.push(Arc::downgrade(child));
    }
}

/// 跨运行时边界传递的协作式取消令牌。
///
/// 令牌可被同步检查，也可在异步 I/O、限流和退避等待中直接等待取消通知。
#[derive(Debug, Clone)]
pub struct RunCancelToken {
    state: Arc<CancellationState>,
}

impl Default for RunCancelToken {
    fn default() -> Self {
        Self {
            state: Arc::new(CancellationState::new()),
        }
    }
}

impl RunCancelToken {
    /// 创建继承父级取消状态的子令牌。
    #[must_use]
    pub fn child_token(&self) -> Self {
        let child = Self::default();
        self.state.register_child(&child.state);
        child
    }

    /// 为一次工具调用创建可单独终止的子令牌。
    ///
    /// 子令牌继承父令牌取消（整轮中断仍会波及它），但反向隔离：取消子令牌
    /// 不影响父令牌与同轮其它工具调用。登记用弱引用，令牌的强引用全部释放后
    /// 自动不可再命中。
    #[must_use]
    pub fn tool_token(&self, key: &str) -> Self {
        let child = Self::default();
        self.state.register_child(&child.state);
        let mut tools = self
            .state
            .tools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tools.retain(|_, token| token.strong_count() > 0);
        tools.insert(key.to_owned(), Arc::downgrade(&child.state));
        child
    }

    /// 手动终止某个工具调用的子令牌；命中并受理返回 true。
    ///
    /// 只影响该 key 对应的子令牌，不波及本轮其它工具。已结束或已经取消的
    /// 调用返回 false，调用方据此如实回报，不假装停成功。
    pub fn cancel_tool(&self, key: &str) -> bool {
        let child = {
            let mut tools = self
                .state
                .tools
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tools.remove(key).and_then(|token| token.upgrade())
        };
        child.is_some_and(|state| state.cancel_by_user())
    }

    /// 这次取消是否由用户手动终止工具调用触发。
    #[must_use]
    pub fn is_cancelled_by_user(&self) -> bool {
        self.state.user_cancelled.load(Ordering::SeqCst)
    }

    /// 触发取消并唤醒所有等待者。
    pub fn cancel(&self) {
        self.state.cancel();
    }

    /// 返回当前令牌是否已取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::SeqCst)
    }

    /// 阻塞等待本令牌取消，或在等待期到达时返回。
    #[must_use]
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        if self.is_cancelled() {
            return true;
        }
        let lock = self
            .state
            .wait_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = self
            .state
            .changed
            .wait_timeout_while(lock, timeout, |()| !self.is_cancelled())
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.is_cancelled()
    }

    /// 异步等待本令牌取消。
    pub async fn cancelled(&self) {
        let notified = self.state.notify.notified();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }

    /// 判断两个令牌是否代表同一次执行。
    #[must_use]
    pub fn same_execution(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    /// 构造一个已取消的测试令牌。
    #[cfg(test)]
    #[must_use]
    pub fn cancelled_for_test() -> Self {
        let token = Self::default();
        token.cancel();
        token
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::RunCancelToken;

    const CANCEL_TRIGGER_DELAY: Duration = Duration::from_millis(5);
    /// 取消传播的等待上限。
    ///
    /// 断言的是「取消能唤醒等待方」，不是「取消在 100 ms 内完成」：并行门禁下测试线程
    /// 会被抢占数百毫秒，窗口过窄会把实现正确的代码误判成唤醒失败。
    const CANCEL_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn parent_cancellation_wakes_child_sync_waiter() {
        let parent = RunCancelToken::default();
        let child = parent.child_token();
        let trigger = parent.clone();
        let waiter = std::thread::spawn(move || child.wait_timeout(CANCEL_WAIT_TIMEOUT));

        std::thread::sleep(CANCEL_TRIGGER_DELAY);
        trigger.cancel();

        assert!(waiter.join().unwrap());
    }

    #[test]
    fn parent_cancellation_wakes_child_async_waiter() {
        let parent = RunCancelToken::default();
        let child = parent.child_token();
        let trigger = parent.clone();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();

        let waiter = runtime.block_on(async move {
            let cancellation = child.cancelled();
            std::thread::spawn(move || {
                std::thread::sleep(CANCEL_TRIGGER_DELAY);
                trigger.cancel();
            });
            tokio::time::timeout(CANCEL_WAIT_TIMEOUT, cancellation).await
        });

        assert!(waiter.is_ok());
    }

    #[test]
    fn tool_cancel_isolated_to_one_call_and_marked_user_requested() {
        let turn = RunCancelToken::default();
        let shell = turn.tool_token("tool-part:turn:1");
        let search = turn.tool_token("tool-part:turn:2");

        assert!(turn.cancel_tool("tool-part:turn:1"));
        assert!(shell.is_cancelled());
        assert!(shell.is_cancelled_by_user());
        assert!(!turn.is_cancelled());
        assert!(!turn.is_cancelled_by_user());
        assert!(!search.is_cancelled());
        assert!(!search.is_cancelled_by_user());

        // 同一调用只能受理一次；第二次点击如实回报 false。
        assert!(!turn.cancel_tool("tool-part:turn:1"));
        assert!(turn.cancel_tool("tool-part:turn:2"));
    }

    #[test]
    fn turn_cancel_still_propagates_to_tool_tokens_without_user_mark() {
        let turn = RunCancelToken::default();
        let shell = turn.tool_token("tool-part:turn:1");

        turn.cancel();

        assert!(shell.is_cancelled());
        assert!(!shell.is_cancelled_by_user());
        // 已被整轮取消波及的调用不再接受手动终止。
        assert!(!turn.cancel_tool("tool-part:turn:1"));
    }

    #[test]
    fn finished_tool_token_is_no_longer_cancellable() {
        let turn = RunCancelToken::default();
        {
            let _finished = turn.tool_token("tool-part:turn:1");
        }
        assert!(!turn.cancel_tool("tool-part:turn:1"));
    }
}
