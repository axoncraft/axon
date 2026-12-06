//! 运行态 SQLite schema 与索引定义。
//!
//! 事实源按生命周期拆成两个库，各自一套 DDL 与一个 `PRAGMA user_version`：
//! `control.sqlite3` 承载需要长期保留、需要原子条件更新的控制面状态；
//! `outbox.sqlite3` 承载有界、可按过期时间整批删除的待消费队列。

use std::sync::{Mutex, PoisonError};

/// 会话级事实投影的表定义：计划快照、作业清单与一次性回填标记。
#[path = "schema_session_facts.rs"]
mod schema_session_facts;
use schema_session_facts::{PROJECTION_EPOCH_DDL, SESSION_JOB_DDL, SESSION_PLAN_DDL};

/// 通知能力的 `inbox` 迁移：通知分型列与领取队列的局部索引。
#[path = "schema_notification.rs"]
mod schema_notification;
use schema_notification::NOTIFICATION_INBOX_MIGRATION;

use rusqlite::{Connection, TransactionBehavior};

use super::schema_context_snapshot::CONTEXT_SNAPSHOT_DDL;
use super::schema_outbox::OUTBOX_DDL;

/// WAL 模式的 PRAGMA 返回值。
const WAL_JOURNAL_MODE: &str = "wal";

/// 建库目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SchemaKind {
    /// 控制面库。
    Control,
    /// 待消费队列库。
    Outbox,
}

impl SchemaKind {
    /// schema 版本号，写入 `PRAGMA user_version`。
    ///
    /// 任何 schema 变更都必须递增：目标态只认当前版本的库，旧库直接拒绝打开，
    /// 不做补列、不做回填。
    const fn version(self) -> i64 {
        match self {
            // 9：子代理会话允许携带 goal_id 与 execution_id（执行子会话必须能说清属于哪个目标、哪次执行）。
            // 10：sessions.execution_id 记「当前这一轮是谁」。
            // 11：inbox 增 terminal_kind：派发轮没有 work_item、拿不到 lease，终态只能直接落在入站行上。
            // 12：新增 thread_turn_facts 侧车表（长会话的轮次标量事实不再读大记录）。
            // 13：新增 turn_activity 逐轮事实投影（索引页不再扫事件日志）。
            // 14：删掉无人使用的 turn_activity_latest 索引；thread_turn_facts 增 turn_sequence。
            // 15：新增 context_snapshots 会话级上下文快照投影（界面占用读数与剩余量同源）。
            // 16：新增 projection_state 投影水位（异步投影补齐的起点，只加表）。
            // 17：新增 projection_log_identity 日志身份（长度与修改时刻），用于发现日志被重写。
            // 18：新增 session_plan / session_job 会话级事实投影与 projection_epoch 回填标记。
            // 19：inbox 增通知分型与展示字段（kind/title/notify_status/icon/wake/
            //     correlation_key/expires_at_ms/payload_json）以及撤回时间。
            // 20：sessions 增 title_locked：人工改过的标题不再被轮后自动标题覆盖。
            Self::Control => 20,
            // 2：三张保留期表各增一个以 expires_at_ms 前导的清理索引，清批不再整索引扫描。
            Self::Outbox => 2,
        }
    }

    /// 从旧版本升到当前版本的迁移步骤，按 `from` 升序排列。
    ///
    /// 迁移在 `prepare_schema` 的 IMMEDIATE 事务里执行，失败整体回滚；并且必须幂等，
    /// 因为版本号只在事务末尾写入，崩溃后重入会再执行一次。因此这里只登记两类语句：
    /// 使用 `IF NOT EXISTS` 的加表/加索引，以及**只增列、不改既有列语义**的
    /// `ALTER TABLE ... ADD COLUMN`（带默认值，存量行因此有确定语义）。`DROP`、
    /// 改列类型与数据回填仍不在这一层，它们需要各自的备份与回滚设计。
    const fn migrations(self) -> &'static [(i64, &'static [&'static str])] {
        match self {
            // 15 升 16：投影水位表。旧库打开时补建，新库由 DDL 直接建。
            // 16 升 17：日志身份表，用来发现「事件日志被外部重写、投影还停在旧内容」。
            // 17 升 18：会话级计划快照与作业清单投影，外加回填标记。
            // 18 升 19：inbox 通知列。存量行按「用户输入且唤醒」补齐，行为与升级前一致。
            Self::Control => &[
                (15, &[PROJECTION_STATE_DDL]),
                (16, &[PROJECTION_LOG_IDENTITY_DDL]),
                (
                    17,
                    &[SESSION_PLAN_DDL, SESSION_JOB_DDL, PROJECTION_EPOCH_DDL],
                ),
                (18, NOTIFICATION_INBOX_MIGRATION),
                (19, &[SESSION_TITLE_LOCK_MIGRATION]),
            ],
            Self::Outbox => &[],
        }
    }

    /// 该库的全部 DDL 片段，按顺序执行。
    ///
    /// 按库与领域拆成多段：控制面库的正文表定义留在本模块，队列库与快照投影表各自成
    /// 模块（单文件行数硬限）。片段顺序不影响建表结果，外键引用在 SQLite 首次使用时才校验。
    const fn ddl(self) -> &'static [&'static str] {
        match self {
            Self::Control => &[
                CONTROL_DDL,
                CONTEXT_SNAPSHOT_DDL,
                PROJECTION_STATE_DDL,
                PROJECTION_LOG_IDENTITY_DDL,
                SESSION_PLAN_DDL,
                SESSION_JOB_DDL,
                PROJECTION_EPOCH_DDL,
            ],
            Self::Outbox => &[OUTBOX_DDL],
        }
    }
}

/// 投影水位：每个会话「已投影到哪一帧」。
///
/// 异步投影要靠它判断补齐起点；同步投影阶段它可以只写不读，等投影 worker 落地后转为
/// 唯一权威。表只增不改，迁移因此只需要一条 `CREATE TABLE IF NOT EXISTS`。
const PROJECTION_STATE_DDL: &str = "
    CREATE TABLE IF NOT EXISTS projection_state (
        session_id TEXT PRIMARY KEY,
        last_projected_seq INTEGER NOT NULL DEFAULT 0,
        updated_at_ms INTEGER NOT NULL
    );
";

/// 投影对应的日志身份：长度与修改时刻。
///
/// 事件日志被重写、截断或整体替换时，长度与修改时刻都会变；投影水位只认序号，看不出
/// 「同样长度的另一份日志」。启动时比对这张表与磁盘现状，对不上就重建该会话的投影。
const PROJECTION_LOG_IDENTITY_DDL: &str = "
    CREATE TABLE IF NOT EXISTS projection_log_identity (
        session_id TEXT PRIMARY KEY,
        projected_tail INTEGER NOT NULL,
        log_len INTEGER NOT NULL,
        log_mtime_ns INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );
";

/// 19 升 20：会话标题锁定标记。0 = 允许轮后自动标题更新；1 = 人工改过，锁住。
const SESSION_TITLE_LOCK_MIGRATION: &str =
    "ALTER TABLE sessions ADD COLUMN title_locked INTEGER NOT NULL DEFAULT 0";

/// 进程内建库的串行点。
///
/// 多个实例可能在同一瞬间进入建库路径。DDL 批次很长，并发执行会让另一个连接在准备语句
/// 时反复撞上写锁与 schema 变更重载（`SQLITE_BUSY`）。这里用进程级互斥把建库串行化，
/// 等待者随后在版本确认处直接返回。
static SCHEMA_INIT_LOCK: Mutex<()> = Mutex::new(());

/// 确保库处于 WAL 模式。
///
/// WAL 由 SQLite 持久记录在库头，切换成功后由后续所有连接继承；本函数只在首次建库
/// 路径（已持有进程内建库互斥）调用一次，因此不会与并发读者争抢独占锁。
fn ensure_wal_journal_mode(connection: &Connection) -> rusqlite::Result<()> {
    let current: String = connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    if current.eq_ignore_ascii_case(WAL_JOURNAL_MODE) {
        return Ok(());
    }
    // 切换后的取值由 SQLite 保证（成功为 "wal"，失败为原模式），这里只关心是否报错。
    let _switched: String =
        connection.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    Ok(())
}

/// `PRAGMA auto_vacuum` 的 INCREMENTAL 取值。
const AUTO_VACUUM_INCREMENTAL: i64 = 2;

/// 把空库的 `auto_vacuum` 钉到 INCREMENTAL。
///
/// 默认 `auto_vacuum = NONE` 时 `PRAGMA incremental_vacuum(N)` 是**空操作**：删除行只把页
/// 放回 freelist，库文件永不回落，清理链路上的「有界回收」因此形同虚设（实测同一批删除
/// 后 `page_count` 完全不变、`freelist` 满额）。该属性只能在**建表之前**改变，已有表的库
/// 要改必须整库 VACUUM，因此这里只对空库生效：新装用户拿到可持续回收的库，既有库保持
/// 原状，不在发布期做迁移。
fn ensure_incremental_auto_vacuum(connection: &Connection) -> rusqlite::Result<()> {
    let mode: i64 = connection.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
    if mode == AUTO_VACUUM_INCREMENTAL {
        return Ok(());
    }
    let tables: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        [],
        |row| row.get(0),
    )?;
    if tables > 0 {
        return Ok(());
    }
    connection.execute_batch(&format!("PRAGMA auto_vacuum = {AUTO_VACUUM_INCREMENTAL}"))?;
    Ok(())
}

/// 让连接上的库处于目标 schema。
///
/// 判据只有磁盘现状：`PRAGMA user_version` 是否等于目标版本。**不能**用「这个路径在本
/// 进程里初始化过」来代替它：库文件被删除、清空或替换后路径不变，但表已经没了（Linux
/// 上临时目录被提前回收时，连接池新建的连接会在原地长出一个空库，投影写入随即撞上
/// `no such table`）。已就绪的库只做只读确认，不取写锁；空库与陌生库才进入建库事务。
pub(super) fn prepare_schema(
    kind: SchemaKind,
    connection: &mut Connection,
) -> Result<(), SchemaPrepareError> {
    let _guard = SCHEMA_INIT_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // WAL 是库级持久属性，且切换需要独占锁：只在首次建库、并已持有进程内建库互斥时
    // 执行一次。逐连接重复切换会在并发读流下反复争抢独占锁（实测 busy_timeout 到期仍
    // 以 `SQLITE_BUSY` 失败），而稳态下的新连接只需一次无锁的模式读取即可确认。
    ensure_wal_journal_mode(connection)?;
    if schema_version(connection)? == kind.version() {
        return Ok(());
    }
    // 建表之前先定下自动回收模式：顺序反过来就再也改不动了（只能整库 VACUUM）。
    ensure_incremental_auto_vacuum(connection)?;
    // 首次建库必须落在一个 IMMEDIATE 写事务里。DDL 批次很长，且 `user_version` 在批次
    // **末尾**才写入：并发首次打开（本机 run、daemon、子代理执行面同时打开同一个库）时，
    // 后来的连接会进入「已建部分表、尚未写版本」的窗口，把正常建库误判为陌生库
    // （`InvalidQuery`），并把半成品库永久留在该状态。IMMEDIATE 使并发初始化者与普通
    // 写者一样按 busy_timeout 排队，建库要么整体可见、要么整体不可见。
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    initialize_schema(&transaction, kind)?;
    transaction.commit()?;
    Ok(())
}

/// 读取库头记录的 schema 版本；空库为 0。
fn schema_version(connection: &Connection) -> rusqlite::Result<i64> {
    connection.query_row("PRAGMA user_version", [], |row| row.get(0))
}

/// 建库阶段的失败。
///
/// 版本不匹配与 SQLite 错误必须分开：前者意味着库属于另一个版本的程序，用户能做的只有
/// 重启后台服务；把它混进 SQLite 的文案会让错误看起来像查询写错了。
pub(super) enum SchemaPrepareError {
    /// SQLite 层错误。
    Sqlite(rusqlite::Error),
    /// 库已有表，但版本与当前程序不一致。
    VersionMismatch {
        /// 当前程序期望的版本。
        expected: i64,
        /// 库头实际记录的版本。
        found: i64,
    },
}

impl From<rusqlite::Error> for SchemaPrepareError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

/// 初始化单个库的 schema。
pub(super) fn initialize_schema(
    connection: &Connection,
    kind: SchemaKind,
) -> Result<(), SchemaPrepareError> {
    let existing_tables: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        [],
        |row| row.get(0),
    )?;
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if existing_tables > 0 && (version == 0 || version > kind.version()) {
        /*
         * 没有版本标记的既有库仍是陌生库：它可能是另一个程序的库，也可能是更早的
         * 未版本化格式，两者都不能靠「补表」猜过去。高于当前版本的库同理，降级运行
         * 会读到它不认识的列。
         */
        return Err(SchemaPrepareError::VersionMismatch {
            expected: kind.version(),
            found: version,
        });
    }
    if existing_tables > 0 && version < kind.version() {
        /*
         * 只走**已登记的单步迁移**：登记的版本号必须正好等于库头版本。
         *
         * 这样「15 升 16」这类只加表的升级可以自动完成，而任何没登记过的旧库（例如
         * 版本 1 的陌生库）仍然按原策略拒绝打开，不会被「补表」猜过去。每条语句都
         * 幂等，整段在调用方的事务里，失败时连版本号一起回滚。
         */
        let Some((_, statements)) = kind.migrations().iter().find(|(from, _)| *from == version)
        else {
            return Err(SchemaPrepareError::VersionMismatch {
                expected: kind.version(),
                found: version,
            });
        };
        for statement in *statements {
            connection.execute_batch(statement)?;
        }
    }
    // 只给空库建表：既有库不跑 DDL。`CREATE ... IF NOT EXISTS` 在版本一致时执行等于
    // 一条「缺表就补表」的迁移通道，与「不迁移、缺表即不兼容」的目标态冲突。
    // 任何 schema 变更都必须递增版本，旧库因此会被上面的版本检查直接拒绝。
    if existing_tables == 0 {
        for ddl in kind.ddl() {
            connection.execute_batch(ddl)?;
        }
    }
    // `user_version` 不支持参数绑定，取值来自本模块常量。
    connection.execute_batch(&format!("PRAGMA user_version = {}", kind.version()))?;
    Ok(())
}

/// 控制面库：长期保留的状态机、目标与账本。
///
/// `daemon_instances.lease_expires_at_ms` 自租约解耦之后**不再是租约真值**，只是续租
/// 成功后的镜像：真值在独立的 `lease.sqlite3`（见 `infrastructure::lease_store`），
/// 内存投影见 `infrastructure::lease_watch`。这张表继续保留行与 `state`，因为
/// `sessions.owner_host_id` 的 JOIN、`delete_expired_daemon_instances` 的保留期清理、
/// 只读路由与 pid/进程启动标识都还依赖它，而它们都不用这个字段做 fence 判定。
const CONTROL_DDL: &str = "
        CREATE TABLE IF NOT EXISTS daemon_instances (
            host_id TEXT PRIMARY KEY, generation TEXT NOT NULL, pid INTEGER NOT NULL,
            process_start_id TEXT, state TEXT NOT NULL, lease_expires_at_ms INTEGER NOT NULL,
            created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS daemon_instances_retention
            ON daemon_instances(lease_expires_at_ms, host_id);
        CREATE TABLE IF NOT EXISTS sessions (
            session_id TEXT PRIMARY KEY NOT NULL,
            workspace_id TEXT,
            trust_scope TEXT NOT NULL
                CHECK (trust_scope IN ('private','group_workspace','restricted')),
            kind TEXT NOT NULL CHECK (kind IN ('primary','subagent','cron','goal')),
            root_session_id TEXT,
            agent_path TEXT,
            goal_id TEXT,
            execution_id TEXT,
            current_run_id TEXT NOT NULL,
            run_generation INTEGER NOT NULL DEFAULT 0,
            title TEXT,
            title_locked INTEGER NOT NULL DEFAULT 0,
            pinned INTEGER NOT NULL DEFAULT 0,
            archived INTEGER NOT NULL DEFAULT 0,
            sort_order INTEGER,
            cwd TEXT NOT NULL,
            status TEXT NOT NULL,
            owner_host_id TEXT,
            owner_generation TEXT,
            worker_attempt INTEGER NOT NULL DEFAULT 0,
            context_version INTEGER NOT NULL DEFAULT 0,
            last_checkpoint_seq INTEGER NOT NULL DEFAULT 0,
            last_event_sequence INTEGER NOT NULL DEFAULT 0,
            provider TEXT,
            model TEXT,
            model_name TEXT,
            created_at_ms INTEGER NOT NULL,
            last_activity_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            CHECK (root_session_id IS NULL OR kind = 'subagent'),
            CHECK (agent_path IS NULL OR kind = 'subagent'),
            CHECK (goal_id IS NULL OR kind IN ('cron','goal','subagent')),
            CHECK (1)
        );
        CREATE UNIQUE INDEX IF NOT EXISTS sessions_subagent_path
            ON sessions(root_session_id, agent_path)
            WHERE kind = 'subagent' AND agent_path IS NOT NULL;
        CREATE UNIQUE INDEX IF NOT EXISTS sessions_goal_binding
            ON sessions(goal_id)
            WHERE kind = 'goal' AND goal_id IS NOT NULL;
        -- 定时任务的会话绑定键是任务标识：同一任务多次运行复用同一条 kind='cron' 会话。
        CREATE UNIQUE INDEX IF NOT EXISTS sessions_cron_binding
            ON sessions(execution_id)
            WHERE kind = 'cron' AND execution_id IS NOT NULL;
        CREATE INDEX IF NOT EXISTS sessions_recovery
            ON sessions(status, owner_host_id, owner_generation);
        CREATE INDEX IF NOT EXISTS sessions_retention
            ON sessions(last_activity_at_ms, status, session_id);
        CREATE INDEX IF NOT EXISTS sessions_owner
            ON sessions(owner_host_id);
        CREATE INDEX IF NOT EXISTS sessions_by_activity
            ON sessions(pinned DESC, last_activity_at_ms DESC);
        CREATE INDEX IF NOT EXISTS sessions_by_workspace
            ON sessions(workspace_id, archived, sort_order, last_activity_at_ms);
        CREATE INDEX IF NOT EXISTS sessions_by_kind_root
            ON sessions(kind, root_session_id);
        CREATE TABLE IF NOT EXISTS session_metrics (
            session_id TEXT PRIMARY KEY,
            turn_count INTEGER NOT NULL DEFAULT 0,
            turn_succeeded INTEGER NOT NULL DEFAULT 0,
            turn_failed INTEGER NOT NULL DEFAULT 0,
            turn_interrupted INTEGER NOT NULL DEFAULT 0,
            total_active_ms INTEGER NOT NULL DEFAULT 0,
            total_provider_ms INTEGER NOT NULL DEFAULT 0,
            total_tool_ms INTEGER NOT NULL DEFAULT 0,
            max_turn_ms INTEGER NOT NULL DEFAULT 0,
            ttft_sum_ms INTEGER NOT NULL DEFAULT 0,
            ttft_samples INTEGER NOT NULL DEFAULT 0,
            ttft_max_ms INTEGER NOT NULL DEFAULT 0,
            ttft_histogram_json TEXT NOT NULL DEFAULT '[]',
            turn_histogram_json TEXT NOT NULL DEFAULT '[]',
            channel_mix_json TEXT NOT NULL DEFAULT '{}',
            total_input_tokens INTEGER NOT NULL DEFAULT 0,
            total_output_tokens INTEGER NOT NULL DEFAULT 0,
            total_reasoning_tokens INTEGER NOT NULL DEFAULT 0,
            total_cache_read_tokens INTEGER NOT NULL DEFAULT 0,
            total_cache_write_tokens INTEGER NOT NULL DEFAULT 0,
            total_tool_calls INTEGER NOT NULL DEFAULT 0,
            jobs_started INTEGER NOT NULL DEFAULT 0,
            jobs_completed INTEGER NOT NULL DEFAULT 0,
            jobs_failed INTEGER NOT NULL DEFAULT 0,
            jobs_running INTEGER NOT NULL DEFAULT 0,
            first_turn_at_ms INTEGER,
            last_turn_at_ms INTEGER,
            updated_at_ms INTEGER NOT NULL
        );
        -- 两张投影表：轮次标量事实与逐轮活动，读侧只查主键，不再读大记录或扫事件日志。
        CREATE TABLE IF NOT EXISTS thread_turn_facts (
            thread_id TEXT NOT NULL, assistant_part_id TEXT NOT NULL, recorded_at_ms INTEGER NOT NULL,
            turn_sequence INTEGER,
            model_name TEXT, reasoning_effort TEXT, reflection_notice TEXT, updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (thread_id, assistant_part_id));
        CREATE INDEX IF NOT EXISTS thread_turn_facts_latest ON thread_turn_facts(thread_id, recorded_at_ms DESC);
        CREATE TABLE IF NOT EXISTS turn_activity (
            session_id TEXT NOT NULL, interaction_id TEXT NOT NULL, received_at_ms INTEGER NOT NULL,
            answer_text TEXT, tool_names_json TEXT, metrics_json TEXT, updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (session_id, interaction_id));
        CREATE TABLE IF NOT EXISTS schedules (
            schedule_id TEXT PRIMARY KEY, session_id TEXT, kind TEXT NOT NULL,
            expression TEXT NOT NULL, payload_json TEXT NOT NULL, delivery_mode TEXT NOT NULL, status TEXT NOT NULL,
            next_run_at_ms INTEGER, lease_owner TEXT, lease_expires_at_ms INTEGER,
            failure_count INTEGER NOT NULL, retry_at_ms INTEGER, last_run_at_ms INTEGER
        );
        CREATE INDEX IF NOT EXISTS schedules_due
            ON schedules(status, next_run_at_ms, lease_expires_at_ms);
        CREATE INDEX IF NOT EXISTS schedules_session
            ON schedules(session_id);
        CREATE TABLE IF NOT EXISTS upgrade_handoffs (
            admission_id TEXT PRIMARY KEY, handoff_token TEXT NOT NULL UNIQUE,
            target_version TEXT NOT NULL DEFAULT 'unknown',
            old_host_id TEXT NOT NULL, old_generation TEXT NOT NULL,
            deadline_at_ms INTEGER NOT NULL, created_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL, state TEXT NOT NULL,
            claimed_by TEXT, claimed_at_ms INTEGER
        );
        CREATE INDEX IF NOT EXISTS upgrade_handoffs_ready
            ON upgrade_handoffs(state, deadline_at_ms);
        CREATE INDEX IF NOT EXISTS upgrade_handoffs_owner
            ON upgrade_handoffs(old_host_id, admission_id);
        CREATE INDEX IF NOT EXISTS upgrade_handoffs_expiry
            ON upgrade_handoffs(deadline_at_ms, admission_id);
        CREATE TABLE IF NOT EXISTS ingress_cursors (
            adapter TEXT NOT NULL, partition_key TEXT NOT NULL, cursor_json TEXT NOT NULL,
            updated_at_ms INTEGER NOT NULL, PRIMARY KEY(adapter, partition_key)
        );
        CREATE TABLE IF NOT EXISTS workspaces (
            workspace_id TEXT PRIMARY KEY NOT NULL,
            display_name TEXT NOT NULL,
            workspace_root TEXT NOT NULL,
            git_remote TEXT,
            default_branch TEXT,
            aliases_json TEXT NOT NULL,
            memory_namespace TEXT NOT NULL,
            pinned INTEGER NOT NULL,
            last_seen_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS workspaces_recent
            ON workspaces(last_seen_at_ms DESC, workspace_id);
        CREATE TABLE IF NOT EXISTS inbox (
            interaction_id TEXT PRIMARY KEY NOT NULL,
            source_channel TEXT NOT NULL,
            client TEXT NOT NULL DEFAULT '',
            source_message_id TEXT NOT NULL,
            scope_json TEXT NOT NULL,
            audience_json TEXT NOT NULL,
            reply_route_json TEXT NOT NULL,
            content TEXT NOT NULL,
            received_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            attachments_json TEXT NOT NULL DEFAULT '[]',
            model TEXT,
            reasoning_effort TEXT,
            session_id TEXT NOT NULL,
            tool_summary TEXT NOT NULL DEFAULT '',
            -- 记录分型：user_input / system_notice / notification。领取队列只消费 user_input。
            kind TEXT NOT NULL DEFAULT 'user_input',
            -- 通知展示字段；用户输入保持 NULL。
            title TEXT,
            notify_status TEXT,
            icon TEXT,
            -- 用户输入恒为 1；通知按提交方声明。
            wake INTEGER NOT NULL DEFAULT 1,
            correlation_key TEXT,
            expires_at_ms INTEGER,
            payload_json TEXT,
            -- 撤回时间：通知列表只返回未撤回且未过期的行。
            dismissed_at_ms INTEGER,
            -- 派发轮的终态（understood / rejected / interrupted）：只有 source_channel='agent'
            -- 的行会被写，正常入站轮的终态仍在 work_item 上。
            terminal_kind TEXT
        );
        CREATE UNIQUE INDEX IF NOT EXISTS inbox_source
            ON inbox(source_channel, source_message_id);
        CREATE INDEX IF NOT EXISTS inbox_retention
            ON inbox(received_at_ms, interaction_id);
        CREATE INDEX IF NOT EXISTS inbox_scope_recent
            ON inbox(scope_json, received_at_ms DESC, interaction_id DESC);
        CREATE INDEX IF NOT EXISTS inbox_scope_channel_recent
            ON inbox(scope_json, source_channel, received_at_ms DESC, interaction_id DESC);
        CREATE INDEX IF NOT EXISTS inbox_session_recent
            ON inbox(session_id, received_at_ms DESC, interaction_id DESC);
        CREATE INDEX IF NOT EXISTS inbox_session_kind_recent
            ON inbox(session_id, kind, received_at_ms DESC, interaction_id DESC);
        CREATE INDEX IF NOT EXISTS inbox_claimable_recent
            ON inbox(received_at_ms, interaction_id)
            WHERE kind='user_input' AND terminal_kind IS NULL;
        CREATE TABLE IF NOT EXISTS resume_pointer (
            singleton_key TEXT PRIMARY KEY NOT NULL,
            session_id TEXT NOT NULL,
            updated_at_ms INTEGER NOT NULL
        );        CREATE TABLE IF NOT EXISTS goals (
            goal_id TEXT PRIMARY KEY NOT NULL,
            scope_json TEXT NOT NULL,
            parent_goal_id TEXT,
            title TEXT NOT NULL,
            status TEXT NOT NULL,
            revision INTEGER NOT NULL,
            plan_json TEXT NOT NULL,
            acceptance_json TEXT NOT NULL,
            progress_json TEXT,
            waiting_reason TEXT,
            next_step TEXT,
            priority INTEGER NOT NULL DEFAULT 0,
            deadline_ms INTEGER,
            created_from_interaction_id TEXT,
            cancellation_reason TEXT,
            cancellation_requested_at_ms INTEGER,
            created_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS goals_active
            ON goals(status, updated_at_ms, goal_id);
        CREATE INDEX IF NOT EXISTS goals_scope_active
            ON goals(scope_json, status, updated_at_ms, goal_id);
        CREATE INDEX IF NOT EXISTS goals_priority
            ON goals(status, priority DESC, updated_at_ms, goal_id);
        CREATE TABLE IF NOT EXISTS work_items (
            execution_id TEXT PRIMARY KEY NOT NULL,
            goal_id TEXT,
            session_id TEXT,
            kind TEXT NOT NULL DEFAULT 'turn',
            payload_json TEXT NOT NULL DEFAULT '{}',
            goal_revision INTEGER,
            context_version INTEGER,
            attempt INTEGER NOT NULL,
            priority INTEGER NOT NULL,
            dedupe_key TEXT,
            inbox_id TEXT,
            terminal_kind TEXT,
            status TEXT NOT NULL,
            lease_token TEXT,
            lease_json TEXT,
            claimed_by TEXT,
            claimed_generation TEXT,
            lease_expires_at_ms INTEGER,
            started_at_ms INTEGER,
            committed_at_ms INTEGER,
            cancelled_at_ms INTEGER,
            retry_at_ms INTEGER,
            checkpoint_json TEXT,
            cancellation_requested_at_ms INTEGER,
            cancellation_reason TEXT,
            created_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            FOREIGN KEY(session_id) REFERENCES sessions(session_id)
        );
        CREATE TABLE IF NOT EXISTS work_item_history (
            work_id TEXT PRIMARY KEY NOT NULL,
            goal_id TEXT,
            session_id TEXT,
            kind TEXT NOT NULL DEFAULT 'turn',
            payload_json TEXT NOT NULL DEFAULT '{}',
            goal_revision INTEGER,
            context_version INTEGER,
            attempt INTEGER NOT NULL,
            priority INTEGER NOT NULL,
            dedupe_key TEXT,
            inbox_id TEXT,
            terminal_kind TEXT NOT NULL,
            status TEXT NOT NULL,
            started_at_ms INTEGER,
            committed_at_ms INTEGER,
            cancelled_at_ms INTEGER,
            checkpoint_json TEXT,
            cancellation_reason TEXT,
            created_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            finished_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS work_item_history_goal
            ON work_item_history(goal_id, finished_at_ms DESC, work_id DESC);
        CREATE INDEX IF NOT EXISTS work_item_history_session
            ON work_item_history(session_id, finished_at_ms DESC, work_id DESC);
        CREATE INDEX IF NOT EXISTS work_item_history_inbox
            ON work_item_history(inbox_id);
        CREATE INDEX IF NOT EXISTS work_item_history_terminal
            ON work_item_history(terminal_kind);
        CREATE INDEX IF NOT EXISTS work_item_history_status
            ON work_item_history(status);
        CREATE VIEW IF NOT EXISTS work_items_all AS
            SELECT execution_id, goal_id, session_id, kind, payload_json, goal_revision,
                   context_version, attempt, priority, dedupe_key, inbox_id, terminal_kind,
                   status, lease_token, lease_json, claimed_by, claimed_generation,
                   lease_expires_at_ms, started_at_ms, committed_at_ms, cancelled_at_ms,
                   retry_at_ms, checkpoint_json, cancellation_requested_at_ms,
                   cancellation_reason, created_at_ms, updated_at_ms
            FROM work_items
            UNION ALL
            SELECT work_id AS execution_id, goal_id, session_id, kind, payload_json,
                   goal_revision, context_version, attempt, priority, dedupe_key, inbox_id,
                   terminal_kind, status, NULL, NULL, NULL, NULL, NULL, started_at_ms,
                   committed_at_ms, cancelled_at_ms, NULL, checkpoint_json, NULL,
                   cancellation_reason, created_at_ms, updated_at_ms
            FROM work_item_history;       CREATE INDEX IF NOT EXISTS work_items_goal_history
            ON work_items(goal_id, created_at_ms DESC, execution_id DESC);
        CREATE INDEX IF NOT EXISTS work_items_goal_dedupe
            ON work_items(goal_id, dedupe_key, created_at_ms, execution_id);
        CREATE UNIQUE INDEX IF NOT EXISTS work_items_active_dedupe
            ON work_items(COALESCE(session_id, goal_id), dedupe_key)
            WHERE dedupe_key IS NOT NULL
              AND status NOT IN ('completed','failed','cancelled');
        CREATE INDEX IF NOT EXISTS work_items_claim
            ON work_items(status, priority DESC, created_at_ms, execution_id, retry_at_ms);
        CREATE INDEX IF NOT EXISTS work_items_session_claim
            ON work_items(session_id, status, priority DESC, created_at_ms, execution_id, retry_at_ms, lease_expires_at_ms);
        CREATE INDEX IF NOT EXISTS work_items_stale_running
            ON work_items(status, priority DESC, created_at_ms, execution_id, lease_expires_at_ms)
            WHERE status='running';
        CREATE UNIQUE INDEX IF NOT EXISTS work_items_inbox
            ON work_items(inbox_id)
            WHERE inbox_id IS NOT NULL;
        CREATE INDEX IF NOT EXISTS work_items_inbox_state
            ON work_items(inbox_id, status, lease_expires_at_ms);
        CREATE INDEX IF NOT EXISTS work_items_terminal
            ON work_items(terminal_kind, updated_at_ms)
            WHERE terminal_kind IS NOT NULL;
        CREATE INDEX IF NOT EXISTS work_items_conclusive
            ON work_items(status, updated_at_ms ASC, execution_id ASC);
        CREATE TABLE IF NOT EXISTS goal_results (
            result_id TEXT PRIMARY KEY NOT NULL,
            goal_id TEXT NOT NULL,
            execution_id TEXT NOT NULL,
            succeeded INTEGER NOT NULL,
            summary TEXT NOT NULL,
            receipt_refs_json TEXT NOT NULL,
            artifact_refs_json TEXT NOT NULL,
            error_kind TEXT,
            created_at_ms INTEGER NOT NULL,
            -- 只约束 goal：执行行终结后会搬进 work_item_history，不能再对在途表建外键。
            FOREIGN KEY(goal_id) REFERENCES goals(goal_id)
        );
        CREATE INDEX IF NOT EXISTS goal_results_goal
            ON goal_results(goal_id, created_at_ms DESC, result_id);
        CREATE INDEX IF NOT EXISTS goal_results_execution
            ON goal_results(execution_id);
        CREATE INDEX IF NOT EXISTS goal_results_created
            ON goal_results(created_at_ms ASC, result_id ASC);
        CREATE TABLE IF NOT EXISTS goal_result_reads (
            result_id TEXT PRIMARY KEY NOT NULL,
            acknowledged_at_ms INTEGER NOT NULL,
            acknowledged_source TEXT NOT NULL,
            FOREIGN KEY(result_id) REFERENCES goal_results(result_id)
        );
        CREATE TABLE IF NOT EXISTS decisions (
            decision_id TEXT PRIMARY KEY NOT NULL,
            scope_json TEXT NOT NULL,
            actor TEXT NOT NULL,
            effect TEXT NOT NULL,
            revision INTEGER NOT NULL,
            expires_at_ms INTEGER,
            created_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS decisions_scope
            ON decisions(effect, expires_at_ms, created_at_ms, decision_id);
        CREATE UNIQUE INDEX IF NOT EXISTS decisions_scope_revision
            ON decisions(scope_json, revision);
        CREATE INDEX IF NOT EXISTS decisions_expiry
            ON decisions(expires_at_ms)
            WHERE expires_at_ms IS NOT NULL;
        CREATE TABLE IF NOT EXISTS ledger_events (
            event_id TEXT PRIMARY KEY NOT NULL,
            sequence INTEGER NOT NULL,
            event_type TEXT NOT NULL,
            idempotency_key TEXT NOT NULL,
            cause_event_id TEXT,
            payload_json TEXT NOT NULL,
            occurred_at_ms INTEGER NOT NULL
        );
        CREATE UNIQUE INDEX IF NOT EXISTS ledger_events_idempotency
            ON ledger_events(idempotency_key);
        CREATE UNIQUE INDEX IF NOT EXISTS ledger_events_sequence
            ON ledger_events(sequence);
        CREATE INDEX IF NOT EXISTS ledger_events_goal_lookup
            ON ledger_events(
                COALESCE(
                    json_extract(payload_json, '$.goal_id'),
                    json_extract(payload_json, '$.goalId')
                ),
                sequence
            );
";
