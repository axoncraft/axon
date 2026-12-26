//! `MemoryHub` 后台工作队列：有界可 drain 的 WAL 落盘队列与有界并发 Embedding 线程池。

use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const WAL_QUEUE_CAP: usize = 8_192;
const EMBED_QUEUE_CAP: usize = 1_024;
const EMBED_WORKERS: usize = 4;

type Job = Box<dyn FnOnce() + Send>;

struct BoundedQueue {
    inner: Mutex<QueueState>,
    not_empty: Condvar,
    drained: Condvar,
    cap: usize,
}

struct QueueState {
    items: std::collections::VecDeque<Job>,
    in_flight: usize,
}

impl BoundedQueue {
    fn new(cap: usize) -> Self {
        Self {
            inner: Mutex::new(QueueState {
                items: std::collections::VecDeque::new(),
                in_flight: 0,
            }),
            not_empty: Condvar::new(),
            drained: Condvar::new(),
            cap,
        }
    }

    fn push(&self, job: Job) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.items.len() >= self.cap {
            // 有界保护：丢弃最旧的非关键异步任务防止 OOM，绝不阻塞热路径。
            guard.items.pop_front();
        }
        guard.items.push_back(job);
        self.not_empty.notify_one();
    }

    fn pop(&self) -> Job {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(job) = guard.items.pop_front() {
                guard.in_flight += 1;
                return job;
            }
            guard = self
                .not_empty
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn finish_one(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.in_flight = guard.in_flight.saturating_sub(1);
        if guard.items.is_empty() && guard.in_flight == 0 {
            self.drained.notify_all();
        }
    }

    fn wait_drained(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !guard.items.is_empty() || guard.in_flight > 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, _) = self
                .drained
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next;
        }
        true
    }
}

fn wal_queue() -> &'static Arc<BoundedQueue> {
    static Q: OnceLock<Arc<BoundedQueue>> = OnceLock::new();
    Q.get_or_init(|| {
        let q = Arc::new(BoundedQueue::new(WAL_QUEUE_CAP));
        let worker_q = Arc::clone(&q);
        let _ = std::thread::Builder::new()
            .name("axon-mem-wal-worker".to_owned())
            .spawn(move || {
                loop {
                    let task = worker_q.pop();
                    task();
                    worker_q.finish_one();
                }
            });
        q
    })
}

fn embed_queue() -> &'static Arc<BoundedQueue> {
    static Q: OnceLock<Arc<BoundedQueue>> = OnceLock::new();
    Q.get_or_init(|| {
        let q = Arc::new(BoundedQueue::new(EMBED_QUEUE_CAP));
        for idx in 0..EMBED_WORKERS {
            let worker_q = Arc::clone(&q);
            let _ = std::thread::Builder::new()
                .name(format!("axon-mem-embed-{idx}"))
                .spawn(move || {
                    loop {
                        let task = worker_q.pop();
                        task();
                        worker_q.finish_one();
                    }
                });
        }
        q
    })
}

/// 投递一条后台 WAL 落盘任务。
pub(crate) fn submit_wal_task(job: Job) {
    wal_queue().push(job);
}

/// 投递一条后台 Embedding 任务（4 线程有界并发池）。
pub(crate) fn submit_embed_task(job: Job) {
    embed_queue().push(job);
}

/// 在进程退出前显式等待后台 WAL 队列刷空（独立 CLI 短进程兜底，防止退出强杀丢统计）。
pub fn drain_wal_queue(timeout: Duration) -> bool {
    wal_queue().wait_drained(timeout)
}
