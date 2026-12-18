use super::*;

#[test]
fn legacy_schema_version_is_rejected_without_touching_data() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE usage_facts (session_id TEXT PRIMARY KEY);
             INSERT INTO usage_facts (session_id) VALUES ('old-row');",
        )
        .unwrap();
    connection.pragma_update(None, "user_version", 6).unwrap();

    let error = initialize_schema(&connection).expect_err("旧版 usage schema 必须显式拒绝");
    assert!(error.contains("版本不支持: 6"), "{error}");
    assert!(error.contains("当前版本 7"), "{error}");

    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 6, "拒绝旧库时不得改写 user_version");
    let count: i64 = connection
        .query_row("SELECT COUNT(*) FROM usage_facts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1, "拒绝旧库时不得删除既有数据");
}

#[test]
fn clean_database_creates_all_columns_and_indices() {
    let connection = Connection::open_in_memory().unwrap();
    initialize_schema(&connection).expect("初始全新建库应成功");

    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 7, "全新建库 user_version 必须为 7");

    connection
        .execute(
            "INSERT INTO usage_facts (
                session_id, assistant_part_id, recorded_at_ms, hour_bucket_ms, day_bucket_ms,
                provider, model, source, status, total_input_tokens, cache_read_input_tokens,
                cache_write_input_tokens, output_tokens, reasoning_output_tokens,
                provider_calls, provider_duration_ms, usage_observed, cost_micros,
                source_fingerprint, upstream_model, reasoning_effort, request_path,
                speed_mode, ttft_ms, generation_speed_tps, pricing_rule_id, recalculated_at_ms
             ) VALUES (
                'sess-current', 'part-current', 2000, 2000, 2000,
                'prov-current', 'mod-current', 'axon_cli', 'completed', 200, 100,
                50, 100, 0, 1, 500, 1, NULL, 'fp-current',
                'upstream-gpt', 'high', 'primary_path', 'fast', 180, 55.5,
                'rule-1', 2001
             )",
            [],
        )
        .unwrap();

    connection
        .execute(
            "INSERT INTO pricing_rules (
                id, model_pattern, pricing_style, input_price_per_m_micros,
                output_price_per_m_micros, cache_read_price_per_m_micros,
                cache_write_price_per_m_micros, multiplier_basis_points,
                priority, created_at_ms, updated_at_ms
             ) VALUES ('r-current', 'model-current', 'openai', 100, 200, 50, 0, 10000, 1, 100, 100)",
            [],
        )
        .unwrap();

    connection
        .execute(
            "INSERT INTO usage_rollup_day (
                bucket_start_ms, provider, model, source, status,
                request_count, provider_call_count, total_input_tokens,
                cache_read_input_tokens, cache_write_input_tokens, output_tokens,
                reasoning_output_tokens, provider_duration_ms, measured_latency_count,
                priced_cost_micros, unpriced_request_count
             ) VALUES (86400000, 'prov-current', 'mod-current', 'axon_cli', 'completed', 1, 1, 200, 100, 50, 100, 0, 500, 1, 0, 1)",
            [],
        )
        .unwrap();
}
