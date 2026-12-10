//! prompt cache 采样口径与遥测状态的边界用例。
use super::*;

fn shape(messages: &[&str], tools: &str) -> ProviderVisibleCacheShape {
    ProviderVisibleCacheShape {
        protocol: ProviderStreamProtocol::OpenAiCompatible,
        model_hash: "m".repeat(64),
        system_hash: "s".repeat(64),
        system_block_fingerprints: vec!["b".repeat(64)],
        tools_hash: tools.to_owned(),
        options_hash: "o".repeat(64),
        message_hashes: messages.iter().map(|value| (*value).to_owned()).collect(),
        prompt_hash: "p".repeat(64),
        canonical_prefix_hash: "c".repeat(64),
        covered_message_count: messages.len(),
        breakpoint_covered_messages: messages.len(),
    }
}

fn usage(input_tokens: u64, cached: u64) -> TokenUsageTelemetry {
    TokenUsageTelemetry {
        input_tokens,
        cache_read_input_tokens: cached,
        total_input_tokens: input_tokens.saturating_add(cached),
        output_tokens: 7,
        ..TokenUsageTelemetry::default()
    }
}

fn sample(break_reason: &str) -> PromptCacheSample {
    PromptCacheSample {
        sampled_at_ms: 1,
        session_fingerprint: String::new(),
        pid: 1,
        provider: "p".to_owned(),
        model: "m".to_owned(),
        protocol: "openai_compatible".to_owned(),
        attempt_index: 1,
        ok: true,
        cache_break_reason: break_reason.to_owned(),
        common_prefix_messages: 0,
        previous_message_count: 0,
        current_message_count: 0,
        conversation_rewritten: false,
        message_prefix_changed: false,
        channel_switched: false,
        model_hash: String::new(),
        system_hash: String::new(),
        system_block_fingerprints: Vec::new(),
        tools_hash: String::new(),
        options_hash: String::new(),
        prompt_hash: String::new(),
        canonical_prefix_hash: String::new(),
        cache_breakpoint_covered_messages: 0,
        cache_breakpoint_coverage_basis_points: 0,
        static_prefix_tokens: 0,
        conversation_tokens: 0,
        input_tokens: 0,
        cached_input_tokens: 0,
        total_input_tokens: 0,
        output_tokens: 0,
        cache_hit_rate_basis_points: 0,
    }
}

/// 采样以 camelCase 落盘并可原样回读，供事后按时间轴还原断裂点。
#[test]
fn samples_round_trip_through_json() {
    let current = compact_shape(&shape(&["a", "b"], "tools"));
    let comparison = ProviderVisibleCacheShapeComparison {
        reason: ProviderVisibleCacheBreakReason::HistoryAppended,
        common_prefix_messages: 1,
        previous_message_count: 1,
        current_message_count: 2,
        conversation_rewritten: false,
        message_prefix_changed: false,
    };
    let built = build_sample(
        1_700_000_000_000,
        "session-fingerprint",
        "probe-provider",
        "probe-model",
        ProviderStreamProtocol::OpenAiCompatible,
        1,
        &current,
        &comparison,
        true,
        Some(&usage(100, 900)),
        Some(&ContextTokenComposition {
            system_prompt_tokens: 60_000,
            tool_definition_tokens: 5_000,
            conversation_tokens: 1_200,
        }),
    );
    assert_eq!(built.cache_hit_rate_basis_points, 9_000);
    assert_eq!(
        built.static_prefix_tokens, 65_000,
        "P_prefix = system + tools"
    );
    assert_eq!(built.conversation_tokens, 1_200);
    let line = serde_json::to_string(&built).expect("序列化");
    assert!(
        line.contains("\"cacheBreakReason\"")
            && line.contains("\"cachedInputTokens\"")
            && line.contains("\"sessionFingerprint\""),
        "落盘字段为 camelCase：{line}"
    );
    let decoded: PromptCacheSample = serde_json::from_str(&line).expect("回读");
    assert_eq!(decoded, built);
    assert!(!decoded.is_prefix_break(), "纯追加不属于前缀断裂");
}

/// 哈希只保留指纹：单行体量与形状记忆都不随会话长度线性膨胀。
#[test]
fn shape_fingerprints_are_short_and_stable() {
    let long_hash = "a".repeat(64);
    let full = shape(&[long_hash.as_str()], "tools");
    let compact = compact_shape(&full);
    assert_eq!(compact.model_hash.len(), HASH_FINGERPRINT_CHARS);
    assert_eq!(compact.message_hashes[0].len(), HASH_FINGERPRINT_CHARS);
    assert_eq!(compact_shape(&full), compact);
}

/// 工具表变化是真实断裂，必须升到告警等级；纯追加与精确重放不算断裂。
#[test]
fn prefix_break_classification_covers_tools_and_append() {
    assert!(!sample(CACHE_REASON_HISTORY_APPENDED).is_prefix_break());
    assert!(!sample(CACHE_REASON_EXACT_REPLAY).is_prefix_break());
    assert!(!sample(CACHE_REASON_FIRST_REQUEST).is_prefix_break());
    assert!(sample("tools_changed").is_prefix_break());
    assert!(sample("system_changed").is_prefix_break());
}

/// 换渠道等价于从零付前缀：形状判据给不出断裂，也必须升到告警等级。
#[test]
fn channel_switch_escalates_even_without_shape_break() {
    let mut switched = sample(CACHE_REASON_FIRST_REQUEST);
    assert!(!switched.needs_attention());
    switched.channel_switched = true;
    assert!(switched.needs_attention());
}

/// 同键连续请求才会互相比较：跨会话比较只会制造假断裂。
#[test]
fn shape_memory_is_partitioned_by_scope() {
    let mut state = TelemetryState::default();
    let first = compact_shape(&shape(&["a"], "tools"));
    let key_a = shape_key(
        "session-a",
        "provider",
        "model",
        ProviderStreamProtocol::OpenAiCompatible,
    );
    assert!(state.remember_and_take(&key_a, &first).is_none());
    let key_b = shape_key(
        "session-b",
        "provider",
        "model",
        ProviderStreamProtocol::OpenAiCompatible,
    );
    assert!(state.remember_and_take(&key_b, &first).is_none());
    assert_eq!(state.remember_and_take(&key_a, &first), Some(first));
}

/// 形状记忆按上限先进先出淘汰，长期运行不会随会话数线性膨胀。
#[test]
fn shape_memory_is_bounded() {
    let mut state = TelemetryState::default();
    let value = compact_shape(&shape(&["a"], "tools"));
    for index in 0..PROMPT_CACHE_SHAPE_MEMORY_CAP + 8 {
        state.remember_and_take(&format!("session-{index}"), &value);
    }
    assert_eq!(state.shapes.len(), PROMPT_CACHE_SHAPE_MEMORY_CAP);
    assert_eq!(state.order.len(), PROMPT_CACHE_SHAPE_MEMORY_CAP);
}

/// 当日配额耗尽后只停写并告警一次，不阻塞主流程也不无限增长。
#[test]
fn daily_quota_is_respected() {
    let mut state = TelemetryState::default();
    for _ in 0..PROMPT_CACHE_MAX_SAMPLES_PER_DAY {
        assert_eq!(state.reserve("2026-11-24"), QuotaOutcome::Granted);
    }
    assert_eq!(
        state.reserve("2026-11-24"),
        QuotaOutcome::ExhaustedFirstTime
    );
    assert_eq!(state.reserve("2026-11-24"), QuotaOutcome::Exhausted);
    assert_eq!(
        state.reserve("2026-11-25"),
        QuotaOutcome::Granted,
        "跨日重置配额"
    );
}

/// 落盘路径按日期分片，避免单文件无限增长。
#[test]
fn samples_are_sharded_by_date() {
    let directory = PathBuf::from("data");
    assert_eq!(
        logical_path(&directory, "2026-11-24"),
        PathBuf::from("data").join("samples-2026-11-24.jsonl")
    );
}

/// 比较结果取首个差异原因，供日志直接引用。
#[test]
fn comparison_reason_is_projected_into_sample() {
    let previous = compact_shape(&shape(&["a"], "tools"));
    let current = compact_shape(&shape(&["a"], "tools-v2"));
    let comparison = current.compare(Some(&previous));
    assert_eq!(
        comparison,
        ProviderVisibleCacheShapeComparison {
            reason: ProviderVisibleCacheBreakReason::ToolsChanged,
            common_prefix_messages: 1,
            previous_message_count: 1,
            current_message_count: 1,
            conversation_rewritten: false,
            message_prefix_changed: false,
        }
    );
    assert_eq!(reason_label(&comparison.reason), "tools_changed");
}
