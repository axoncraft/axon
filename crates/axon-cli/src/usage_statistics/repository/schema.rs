use rusqlite::Connection;

use super::db_error;

pub(crate) const USAGE_DATABASE_SCHEMA_VERSION: i64 = 7;

pub(super) fn initialize_schema(connection: &Connection) -> Result<(), String> {
    let version = connection
        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .map_err(db_error("读取 usage schema version"))?;

    if version == USAGE_DATABASE_SCHEMA_VERSION {
        return Ok(());
    }
    if version != 0 {
        // 历史版本迁移已移除：显式拒绝旧库，避免静默丢数据或半迁移。
        return Err(format!(
            "usage schema 版本不支持: {version}；当前版本 {USAGE_DATABASE_SCHEMA_VERSION}，请备份旧库后重建"
        ));
    }

    create_schema_current(connection)?;
    connection
        .pragma_update(None, "user_version", USAGE_DATABASE_SCHEMA_VERSION)
        .map_err(db_error("写入 usage schema version"))
}

fn create_schema_current(connection: &Connection) -> Result<(), String> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS usage_facts (
                session_id TEXT NOT NULL,
                assistant_part_id TEXT NOT NULL,
                recorded_at_ms INTEGER NOT NULL,
                hour_bucket_ms INTEGER NOT NULL,
                day_bucket_ms INTEGER NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                source TEXT NOT NULL,
                status TEXT NOT NULL,
                total_input_tokens INTEGER NOT NULL,
                cache_read_input_tokens INTEGER NOT NULL,
                cache_write_input_tokens INTEGER NOT NULL,
                output_tokens INTEGER NOT NULL,
                reasoning_output_tokens INTEGER NOT NULL,
                provider_calls INTEGER NOT NULL,
                provider_duration_ms INTEGER NOT NULL,
                usage_observed INTEGER NOT NULL,
                cost_micros INTEGER,
                source_fingerprint TEXT NOT NULL,
                upstream_model TEXT DEFAULT NULL,
                reasoning_effort TEXT DEFAULT NULL,
                request_path TEXT DEFAULT NULL,
                speed_mode TEXT DEFAULT NULL,
                ttft_ms INTEGER DEFAULT NULL,
                generation_speed_tps REAL DEFAULT NULL,
                pricing_rule_id TEXT DEFAULT NULL,
                recalculated_at_ms INTEGER DEFAULT NULL,
                PRIMARY KEY (session_id, assistant_part_id)
             );
             CREATE INDEX IF NOT EXISTS idx_usage_facts_time
                ON usage_facts(recorded_at_ms DESC);
             CREATE INDEX IF NOT EXISTS idx_usage_facts_provider_time
                ON usage_facts(provider, recorded_at_ms DESC);
             CREATE INDEX IF NOT EXISTS idx_usage_facts_model_status_time
                ON usage_facts(model, status, recorded_at_ms DESC);
             CREATE INDEX IF NOT EXISTS idx_usage_facts_audit_query
                ON usage_facts(model, status, source, recorded_at_ms DESC);
             /*
              * 只保留日桶。分钟桶与小时桶已删除：前者唯一读取方是 debug 命令且该命令
              * 已有内存滑动窗口，后者的保留期与 usage_facts 完全相同、随时可重算。
              * 两者的维护代价是每轮投影的「整桶 DELETE + 全量 GROUP BY 重建」。
              */
             CREATE TABLE IF NOT EXISTS usage_rollup_day (
                bucket_start_ms INTEGER NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                source TEXT NOT NULL,
                status TEXT NOT NULL,
                request_count INTEGER NOT NULL,
                provider_call_count INTEGER NOT NULL,
                total_input_tokens INTEGER NOT NULL,
                cache_read_input_tokens INTEGER NOT NULL,
                cache_write_input_tokens INTEGER NOT NULL,
                output_tokens INTEGER NOT NULL,
                reasoning_output_tokens INTEGER NOT NULL,
                provider_duration_ms INTEGER NOT NULL,
                measured_latency_count INTEGER NOT NULL,
                priced_cost_micros INTEGER NOT NULL,
                unpriced_request_count INTEGER NOT NULL,
                PRIMARY KEY (bucket_start_ms, provider, model, source, status)
             );
             CREATE TABLE IF NOT EXISTS usage_projection_state (
                projector TEXT PRIMARY KEY,
                source_watermark_rowid INTEGER NOT NULL,
                last_success_at_ms INTEGER,
                projected_fact_count INTEGER NOT NULL
             );
             /*
              * 逐 thread 的投影水位。
              *
              * 全局时间戳位移键会造成队头阻塞：一旦某个 thread 因时间预算被截断，全局
              * 水位就卡在它身上，所有比它更新的 thread 在下一轮都要重读一遍，停机时间
              * 越长重读量越大。按 thread 记水位之后，截断只影响它自己。
              */
             CREATE TABLE IF NOT EXISTS usage_thread_watermarks (
                thread_id TEXT PRIMARY KEY,
                watermark_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS pricing_rules (
                id TEXT PRIMARY KEY NOT NULL,
                model_pattern TEXT NOT NULL,
                pricing_style TEXT NOT NULL,
                input_price_per_m_micros INTEGER NOT NULL,
                output_price_per_m_micros INTEGER NOT NULL,
                cache_read_price_per_m_micros INTEGER NOT NULL,
                cache_write_price_per_m_micros INTEGER NOT NULL,
                multiplier_basis_points INTEGER NOT NULL DEFAULT 10000,
                priority INTEGER NOT NULL DEFAULT 0,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_pricing_pattern
                ON pricing_rules(model_pattern, priority DESC);",
        )
        .map_err(db_error("初始化 usage schema v6"))
}

#[cfg(test)]
#[path = "schema_tests.rs"]
mod schema_tests;
