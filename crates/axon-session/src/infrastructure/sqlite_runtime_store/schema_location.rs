//! 控制面数据库 19 -> 20 与 20 -> 21 的单列追加迁移常量。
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
