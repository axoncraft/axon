//! 事件帧的合并写入：会话级单写者 + 有界队列 + 按批提交。
//!
//! ## 为什么需要
//!
//! 2026-12-02 的事故日志里 126 条「事件序号分配偏慢」有 125 条只带 1 帧，67 条「日志追加
//! 偏慢」全部只带 1 帧：每个流式帧各触发一次 `BEGIN IMMEDIATE` 控制面事务、一次事件面
//! 追加与一次 `sync_data`，单会话一天发到 3854 帧。追加接口本来就支持整批
//! （`append_preallocated` 收 `&mut [RuntimeEventRecord]`），只是上游逐帧调用。
//!
//! ## 做法
//!
//! 写请求先进入**本会话**的有界队列，由当前唯一的领导线程把队列里的帧合并成一批：一次
//! 事务分配整段连续序号、一次文件追加，再按每个调用方自己的帧段回填序号。领导权按会话
//! 分片：同一会话同时只有一个线程在提交，跨会话仍并行。这样 `event_log_write_lock` 的
//! 会话级粒度保持不变（一条慢会话不会挡住别的会话），同一会话内不再有多线程抢同一把
//! 写锁。
//!
//! 为什么不做成「全库单写者线程」：那会把一条慢会话的 39 秒长事务变成所有会话的队头阻塞，
//! 与 `event_log_write_lock` 按会话分片的设计直接冲突；而且「所有调用方在同一把锁上排队」
//! 只是把 SQLite 的锁问题原样搬到应用层。跨会话的争用仍交给 SQLite 自身的写锁加
//! [`super::super::with_busy_retry`] 兜底，本模块只把「每帧一次事务」压成「每批一次事务」。
//!
//! 也不新增后台线程：领导权由「第一个把帧放进队列的调用方」临时持有，它在自己的调用栈里
//! 把队列抽干后立刻放权，因此不存在需要管理生命周期的常驻写线程。
//!
//! ## 为什么不引入固定等待
//!
//! 默认合并窗口为 0 毫秒：领导线程一拿到队列就提交，**不为合并人为等待**，因此单帧的
//! 入队到提交延迟与改造前同级（多出的是两次互斥与一次队列进出，量级微秒）。批量来自
//! 「上一批提交期间到达的帧」：写盘与事务本来就要花时间，这段时间里到达的帧自然合并成
//! 下一批。窗口长度是编译期常量，不开放运行期配置：它是延迟与事务次数的取舍，需要调整
//! 时改 [`MERGE_WINDOW_MS_DEFAULT`] 并重新评估单帧延迟，而不是让现场靠环境变量试探。
//!
//! ## 序号连续性
//!
//! 队列先进先出，同一会话的帧按入队顺序成组；组内一次事务分配连续号段、一次追加落盘
//! （实现见子模块 [`batch`]）。因此「序号分配与文件落盘在同一把会话级锁内」这条不变量
//! 原样保留：领导线程持锁完成分配与落盘，其它写入口（`write_events_at_locked` /
//! `write_records_locked`）持同一把锁。重排（`SequenceTailMismatch` 补偿）作用于整批，
//! 批内顺序与连续性同样不变。
//!
//! ## 不丢帧
//!
//! [`submit`] 是同步语义：返回即代表本请求的帧已落盘、水位已推进。进程退出、错误路径与
//! 交互收口因此不需要额外 flush 钩子，队列里也不存在「已返回给调用方但未提交」的帧。
//! 队列满时入队阻塞而不是丢弃，并记一次背压（[`SqliteRuntimeStore::event_merge_totals`]）。

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axon_domain::{DaemonSessionId, InteractionId};

use super::super::SqliteRuntimeStore;
use crate::domain::runtime::{DaemonHostRecord, SessionEventRecord};
use crate::ports::RuntimeStoreError;

/// 批次提交：一次控制面事务 + 一次事件面追加。
#[path = "event_log_merge_batch.rs"]
mod batch;
use batch::flush_batch;

/// 单批合并的帧数上限。
///
/// 一批对应一次 `BEGIN IMMEDIATE` 加一次文件追加。上限取 64：一帧明文约 1 至 8KB，64 帧
/// 的缓冲在 512KB 以内，压成一帧后仍是合理的顺序写粒度；再大则单批持锁时间变长，慢会话
/// 的一次长写会连累同一会话里其它等待者，吃掉合并省下的收益。
const MERGE_BATCH_LIMIT_FRAMES: usize = 64;

/// 待写队列的有界容量（按帧计）。
///
/// 队列满说明写者已经远远落后于生产者。策略是**阻塞**而不是丢弃：丢一帧就是订阅端永久
/// 缺帧，等一次只是慢。4096 帧相当于 64 批（合并上限）的量，积压到这里已经能从
/// [`SqliteRuntimeStore::event_merge_pending_frames`] 看见背压，不会无界增长。
const MERGE_QUEUE_CAPACITY_FRAMES: usize = 4096;

/// 合并窗口的默认时长：0 毫秒（写者一拿到队列就提交，不为合并等待）。
/// 合并窗口的默认档：2 毫秒。
///
/// 0 表示「入队即提交」：每一帧都要单独开一次写事务、跨一次进程锁、付一次 `fsync`。
/// 2026-12-11 的现场里单帧批占全部提交的绝大多数，写锁被每秒上百次单帧事务切碎，
/// 「事件序号分配偏慢」因此单日 1214 条。2 毫秒足以把同一会话内相邻的流式帧合并成
/// 一批，而调用方视角的额外等待不超过 2 毫秒：领导线程本来就在提交时窗口已经过期，
/// 不会为合并多等一毫秒，积压也按 [`MERGE_BATCH_LIMIT_FRAMES`] 提前收工。
const MERGE_WINDOW_MS_DEFAULT: u64 = 2;

/// 合并窗口的可配置上限：100 毫秒。
///
/// 再大就属于「拿延迟换事务次数」，单帧从入队到提交会被拉到 100 毫秒以上，与流式帧的
/// 交互体感冲突；越界取值在这里夹住。
/// 单测覆盖窗口时的上限：100 毫秒。生产路径不用，只约束测试注入值。
#[cfg(test)]
const MERGE_WINDOW_MS_MAX: u64 = 100;

/// 进程内最多常驻多少个会话队列。
///
/// 队列结构本身很小（一个双端队列加两把同步原语），但会话数没有上界，这里按「同时活跃的
/// 会话数」封顶；超出时先淘汰空闲队列，正在写的队列一律保留。
const MAX_SESSION_QUEUES: usize = 512;

/// 全进程排队中的帧数：背压的真实读数。
static PENDING_FRAMES: AtomicU64 = AtomicU64::new(0);
/// 已提交批数（一次事务加一次追加算一批）。
static FLUSHES: AtomicU64 = AtomicU64::new(0);
/// 已提交帧数。
static FRAMES_WRITTEN: AtomicU64 = AtomicU64::new(0);
/// 覆盖多帧的批数：批量是否真的生效看它。
static BATCHED_FLUSHES: AtomicU64 = AtomicU64::new(0);
/// 只覆盖 1 帧的批数：与上一条一起构成帧数分布。
static SINGLE_FRAME_FLUSHES: AtomicU64 = AtomicU64::new(0);
/// 单批最大帧数。
static MAX_BATCH_FRAMES: AtomicU64 = AtomicU64::new(0);
/// 因队列满而等待过的入队次数。
static BACKPRESSURE_WAITS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// 本线程是否正在执行合并写：合并写里再触发追加时必须就地提交，否则会等自己。
    static IN_FLUSH: Cell<bool> = const { Cell::new(false) };

    /// 单测用：本线程创建队列时使用的合并窗口（毫秒）。
    #[cfg(test)]
    static WINDOW_OVERRIDE: Cell<Option<u64>> = const { Cell::new(None) };
}

/// 一次追加请求。
struct Job {
    /// 调用方持有的 store 句柄：跨线程执行写入时要有自己的写入口。
    store: SqliteRuntimeStore,
    session_id: DaemonSessionId,
    host: DaemonHostRecord,
    /// 本次请求的帧（事件类型, JSON 载荷）。跨线程传递因此必须拥有所有权。
    events: Vec<(String, String)>,
    now_ms: u64,
    /// 需要校验的 Interaction 租约（状态机入口才有）。
    lease: Option<(InteractionId, String)>,
    /// 只落归属、不校验租约的 Interaction（收口后的逐轮事实）。
    attribution: Option<InteractionId>,
    ticket: Arc<Ticket>,
    /// 入队时刻：合并窗口的起算点。
    enqueued_at: Instant,
}

impl Job {
    /// 本请求写入归属列的值：租约入口与只归属入口二选一。
    fn interaction_column(&self) -> Option<&str> {
        self.attribution
            .as_ref()
            .or(self
                .lease
                .as_ref()
                .map(|(interaction_id, _)| interaction_id))
            .map(InteractionId::as_str)
    }
}

/// 一次请求的完成票据：领导线程把结果投进来，调用方在它上面阻塞。
struct Ticket {
    slot: Mutex<Option<Result<Vec<SessionEventRecord>, RuntimeStoreError>>>,
    ready: Condvar,
}

impl Ticket {
    fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            ready: Condvar::new(),
        }
    }

    /// 投递结果；先到先得，重复投递无效（panic 兜底会补投一次）。
    fn publish(&self, outcome: Result<Vec<SessionEventRecord>, RuntimeStoreError>) {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return;
        }
        *slot = Some(outcome);
        drop(slot);
        self.ready.notify_all();
    }

    /// 等自己的结果：返回即代表本请求的帧已落盘、水位已推进。
    fn wait(&self) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(outcome) = slot.take() {
                return outcome;
            }
            slot = self
                .ready
                .wait(slot)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// 一条会话日志的待写队列与领导权。
struct SessionQueue {
    state: Mutex<QueueState>,
    /// 队列状态变化：入队、取批、放领导权都会通知。窗口等待也睡在它上面。
    changed: Condvar,
    /// 合并窗口：0 表示不等待。
    window: Duration,
}

struct QueueState {
    queue: VecDeque<Job>,
    /// 排队中的帧数（含尚未取批的部分）。
    frames: usize,
    /// 是否已有领导线程在提交。
    flushing: bool,
}

impl SessionQueue {
    fn new(window: Duration) -> Self {
        Self {
            state: Mutex::new(QueueState {
                queue: VecDeque::new(),
                frames: 0,
                flushing: false,
            }),
            changed: Condvar::new(),
            window,
        }
    }

    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 入队；返回本线程是否成为领导。
    ///
    /// 队列满时阻塞等待领导抽干，并记一次背压。这里只在取队列状态时短暂持锁，不跨任何
    /// 数据库或文件操作，因此「入队」不是把所有调用方串在同一把锁上。
    fn enqueue(&self, job: Job) -> bool {
        let frames = job.events.len();
        let mut state = self.lock();
        while state.frames >= MERGE_QUEUE_CAPACITY_FRAMES {
            let waits = BACKPRESSURE_WAITS.fetch_add(1, Ordering::Relaxed) + 1;
            if waits == 1 || waits.is_multiple_of(1024) {
                axon_logger::warning(&format!(
                    "事件合并队列已满（容量 {MERGE_QUEUE_CAPACITY_FRAMES} 帧，累计背压 {waits} 次），加入队列先等待"
                ));
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.frames = state.frames.saturating_add(frames);
        state.queue.push_back(job);
        let leader = if state.flushing {
            false
        } else {
            state.flushing = true;
            true
        };
        drop(state);
        PENDING_FRAMES.fetch_add(u64::try_from(frames).unwrap_or(u64::MAX), Ordering::Relaxed);
        // 唤醒可能在等窗口的领导线程与在等空间的写者，由它们各自重判条件。
        self.changed.notify_all();
        leader
    }

    /// 领导线程主循环：取一批、提交一批，直到队列为空才放掉领导权。
    fn lead(self: &Arc<Self>) {
        let mut guard = LeaderGuard {
            queue: Arc::clone(self),
            released: false,
        };
        while let Some(batch) = self.next_batch() {
            flush_batch(batch);
        }
        /*
         * 放权已经在 `next_batch` 的同一处临界区里完成：这里只标记守卫不再兜底。
         * 若在此处再改一次标志，会与「刚刚上任的新领导」抢同一个位，出现两个领导同时提交，
         * 序号就会按两条不同顺序落盘。
         */
        guard.released = true;
    }

    /// 取下一批；队列为空时在同一把锁内放掉领导权并返回 `None`。
    fn next_batch(&self) -> Option<Vec<Job>> {
        let mut state = self.lock();
        if !self.window.is_zero() {
            state = self.await_window(state);
        }
        if state.queue.is_empty() {
            /*
             * 「判空」与「放权」必须同处一个临界区：分两次进锁时，放权之前入队的请求会看到
             * `flushing=true` 而当跟随者，放权之后却已经没有人替它提交，只能永远等下去。
             */
            state.flushing = false;
            drop(state);
            self.changed.notify_all();
            return None;
        }
        let mut batch = Vec::new();
        let mut frames = 0usize;
        while let Some(job) = state.queue.pop_front() {
            frames = frames.saturating_add(job.events.len());
            batch.push(job);
            if frames >= MERGE_BATCH_LIMIT_FRAMES {
                break;
            }
        }
        state.frames = state.frames.saturating_sub(frames);
        drop(state);
        PENDING_FRAMES.fetch_sub(u64::try_from(frames).unwrap_or(u64::MAX), Ordering::Relaxed);
        // 这一批已经把积压搬走，等在容量上的写者可以入队了。
        self.changed.notify_all();
        Some(batch)
    }

    /// 窗口等待：合并窗口为 0 时直接返回，不为合并多等一毫秒。
    ///
    /// 起点取本批第一帧的入队时刻，因此调用方视角的额外等待不超过窗口长度；积压一到
    /// 合并上限也立刻收工，不必等窗口过期。
    fn await_window<'a>(
        &self,
        mut state: MutexGuard<'a, QueueState>,
    ) -> MutexGuard<'a, QueueState> {
        let Some(deadline) = state.queue.front().map(|job| job.enqueued_at + self.window) else {
            return state;
        };
        loop {
            if state.queue.is_empty() || state.frames >= MERGE_BATCH_LIMIT_FRAMES {
                return state;
            }
            let now = Instant::now();
            if now >= deadline {
                return state;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (next, _) = self
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
        }
    }
}

/// 领导权守卫：领导线程异常展开时必须放开领导权。
///
/// 正常路径的放权由 `next_batch` 在临界区内完成（见那里的注释），因此守卫在正常结束时
/// 不做任何事。异常路径上积压的请求不会有人处理，因此在这里给它们一个明确错误，让调用方
/// 拿到失败而不是永远阻塞（同步语义下「永远阻塞」等于把一次 panic 放大成写路径挂死）。
struct LeaderGuard {
    queue: Arc<SessionQueue>,
    released: bool,
}

impl Drop for LeaderGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let mut state = self.queue.lock();
        // 走到这里说明领导线程在提交途中展开：领导位仍归本线程（只有它会清），可以安全清掉。
        state.flushing = false;
        let stuck: Vec<Job> = state.queue.drain(..).collect();
        let frames: usize = stuck.iter().map(|job| job.events.len()).sum();
        state.frames = state.frames.saturating_sub(frames);
        drop(state);
        PENDING_FRAMES.fetch_sub(u64::try_from(frames).unwrap_or(u64::MAX), Ordering::Relaxed);
        self.queue.changed.notify_all();
        for job in stuck {
            job.ticket.publish(Err(RuntimeStoreError::Storage(
                "事件合并写者异常退出，本批未提交".to_owned(),
            )));
        }
    }
}

/// 进程内的会话队列注册表：同一个日志路径只有一条队列。
static QUEUES: LazyLock<Mutex<HashMap<PathBuf, Arc<SessionQueue>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 提交一批帧并按原语义返回落盘记录。
///
/// 返回即代表帧已写进事件面文件、控制面水位已推进、派生投影已投递：进程退出与错误路径
/// 因此不需要额外 flush。
pub(super) fn submit(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    host: &DaemonHostRecord,
    events: &[(String, String)],
    now_ms: u64,
    interaction_lease: Option<(&InteractionId, &str)>,
    attribution: Option<&InteractionId>,
) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let log_key = store.event_log(session_id).path();
    let ticket = Arc::new(Ticket::new());
    let job = Job {
        store: store.clone(),
        session_id: session_id.clone(),
        host: host.clone(),
        events: events.to_vec(),
        now_ms,
        lease: interaction_lease
            .map(|(interaction_id, token)| (interaction_id.clone(), token.to_owned())),
        attribution: attribution.cloned(),
        ticket: Arc::clone(&ticket),
        enqueued_at: Instant::now(),
    };
    // 排障开关或「合并写里再触发追加」：就地提交，语义与队列里的一次单请求批完全一致。
    if IN_FLUSH.with(Cell::get) {
        flush_batch(vec![job]);
        return ticket.wait();
    }
    let queue = session_queue(&log_key);
    if queue.enqueue(job) {
        // 本线程成为领导：在同一调用栈里提交，不额外起线程。
        queue.lead();
    }
    ticket.wait()
}

/// 单测用：走「合并被关闭」时的那一段实现，就地提交一帧。
///
/// 与合并路径共用 [`flush_batch`]，因此两条路径的实现完全一致，只差「谁触发提交」：
/// 这条用于给出改造前语义（一帧一次事务）的单帧延迟基线。
#[cfg(test)]
pub(super) fn submit_inline_for_tests(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    host: &DaemonHostRecord,
    events: &[(String, String)],
    now_ms: u64,
) -> Result<Vec<SessionEventRecord>, RuntimeStoreError> {
    let ticket = Arc::new(Ticket::new());
    let job = Job {
        store: store.clone(),
        session_id: session_id.clone(),
        host: host.clone(),
        events: events.to_vec(),
        now_ms,
        lease: None,
        attribution: None,
        ticket: Arc::clone(&ticket),
        enqueued_at: Instant::now(),
    };
    flush_batch(vec![job]);
    ticket.wait()
}

/// 单测用：设置本线程创建队列时使用的合并窗口（毫秒）。
#[cfg(test)]
pub(super) fn set_merge_window_for_tests(millis: Option<u64>) {
    WINDOW_OVERRIDE.with(|cell| cell.set(millis));
}

/// 取某个日志路径的队列；进程内同一日志只有一条。
fn session_queue(log_key: &Path) -> Arc<SessionQueue> {
    let mut queues = QUEUES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = queues.get(log_key) {
        return Arc::clone(existing);
    }
    if queues.len() >= MAX_SESSION_QUEUES {
        evict_idle(&mut queues);
    }
    let created = Arc::new(SessionQueue::new(merge_window()));
    queues.insert(log_key.to_path_buf(), Arc::clone(&created));
    created
}

/// 淘汰空闲队列：没有积压也没有领导线程的条目才会被丢掉，正在写的队列一律保留。
fn evict_idle(queues: &mut HashMap<PathBuf, Arc<SessionQueue>>) {
    queues.retain(|_, queue| {
        let state = queue.lock();
        !state.queue.is_empty() || state.flushing
    });
}

/// 合并窗口：固定为默认档（0 毫秒，即不等窗口），单测可用 [`set_merge_window_for_tests`] 覆盖。
fn merge_window() -> Duration {
    #[cfg(test)]
    if let Some(millis) = WINDOW_OVERRIDE.with(Cell::get) {
        return Duration::from_millis(millis.min(MERGE_WINDOW_MS_MAX));
    }
    Duration::from_millis(MERGE_WINDOW_MS_DEFAULT)
}

impl SqliteRuntimeStore {
    /// 事件合并队列当前积压的帧数：背压的真实读数，归零表示写路径没被队列压住。
    #[must_use]
    pub fn event_merge_pending_frames(&self) -> u64 {
        PENDING_FRAMES.load(Ordering::Relaxed)
    }

    /// 事件合并写入的累计读数，顺序为
    /// `(提交批数, 覆盖帧数, 多帧批数, 单帧批数, 最大批帧数, 背压等待次数)`。
    ///
    /// 「多帧批数 / 单帧批数」就是帧数分布的现场证据：逐帧写入时后者单调增长，合并生效时
    /// 前者随之增长。
    #[must_use]
    pub fn event_merge_totals(&self) -> (u64, u64, u64, u64, u64, u64) {
        (
            FLUSHES.load(Ordering::Relaxed),
            FRAMES_WRITTEN.load(Ordering::Relaxed),
            BATCHED_FLUSHES.load(Ordering::Relaxed),
            SINGLE_FRAME_FLUSHES.load(Ordering::Relaxed),
            MAX_BATCH_FRAMES.load(Ordering::Relaxed),
            BACKPRESSURE_WAITS.load(Ordering::Relaxed),
        )
    }
}

#[cfg(test)]
#[path = "event_log_merge_tests.rs"]
mod tests;
