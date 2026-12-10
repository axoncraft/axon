//! 控制面数据库的增量迁移与投影表 DDL 常量。
//!
//! 从 `schema.rs` 拆出，确保 `schema.rs` 严格保持在单文件 700 行硬限以内。

/// 19 升 20：会话标题锁定标记。0 = 允许轮后自动标题更新；1 = 人工改过，锁住。
pub(super) const SESSION_TITLE_LOCK_MIGRATION: &str =
    "ALTER TABLE sessions ADD COLUMN title_locked INTEGER NOT NULL DEFAULT 0";

/// 20 升 21：`inbox` 增客户端上报位置列。
///
/// 存量行保持 `NULL`（等价 `client_location = None`），新老记录语义一致。
pub(super) const CLIENT_LOCATION_INBOX_MIGRATION: &str =
    "ALTER TABLE inbox ADD COLUMN client_location_json TEXT";

/// 21 升 22：`turn_activity` 增收口标记与事件序号区间。
///
/// - `finalized`：区分「这一轮确实没有正文或读数（如注入消息、空回答、失败轮）」与「投影尚未追齐」，
///   避免读路径对已收口历史轮次反复回扫事件日志；
/// - `first_seq` / `last_seq`：记录本轮事件在日志中的序号范围，供读路径精准截断扫描范围。
pub(super) const TURN_ACTIVITY_V22_MIGRATION: &[&str] = &[
    "ALTER TABLE turn_activity ADD COLUMN finalized INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE turn_activity ADD COLUMN first_seq INTEGER",
    "ALTER TABLE turn_activity ADD COLUMN last_seq INTEGER",
];

/// 投影水位：每个会话「已投影到哪一帧」。
///
/// 异步投影要靠它判断补齐起点；同步投影阶段它可以只写不读，等投影 worker 落地后转为
/// 唯一权威。表只增不改，迁移因此只需要一条 `CREATE TABLE IF NOT EXISTS`。
pub(super) const PROJECTION_STATE_DDL: &str = "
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
pub(super) const PROJECTION_LOG_IDENTITY_DDL: &str = "
    CREATE TABLE IF NOT EXISTS projection_log_identity (
        session_id TEXT PRIMARY KEY,
        projected_tail INTEGER NOT NULL,
        log_len INTEGER NOT NULL,
        log_mtime_ns INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );
";
