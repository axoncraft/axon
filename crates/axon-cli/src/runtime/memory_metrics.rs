//! Memory 认知遥测：按轮登记召回形状与自治反馈结果。
//!
//! Memory 召回、升降权、归档与遗忘都在生产路径上运行，但日志里只有结果，
//! 没有「召回了几条、注入了几条、这一轮升降权了几条、为什么」的量化面。
//! 缺了这层，任何「记忆变强了」的判断都没有读数支撑。
//!
//! 按 `thread-io-metrics` 同一范式补上：每轮至多两行 JSONL，按日期分片，
//! 上限 4 MiB，写入失败只告警、绝不影响主流程。
//!
//! 体量控制：
//! * 只落长度与短引用，不落查询正文、用户原话与记忆内容；
//! * 每进程每自然日样本数封顶，超出停写；
//! * 目录创建结果进程内缓存，避免每轮重复创建。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use axon_jsonl::ShardedJsonlStore;
use serde::{Deserialize, Serialize};

/// 样本目录名，与 `resource-metrics`、`thread-io-metrics` 并列。
pub(crate) const MEMORY_METRICS_DIR_NAME: &str = "memory-metrics";
const MEMORY_METRICS_FILE_PREFIX: &str = "samples-";
const MEMORY_METRICS_FILE_SUFFIX: &str = ".jsonl";
const MEMORY_METRICS_MAX_SHARD_BYTES: u64 = 4 * 1024 * 1024;
const MEMORY_METRICS_SHARD_STORE: ShardedJsonlStore =
    ShardedJsonlStore::with_max_shard_bytes(MEMORY_METRICS_MAX_SHARD_BYTES);

/// 单进程每自然日样本上限：单行约 300 字节，每日上限约 1.2 MiB。
const MEMORY_METRICS_MAX_SAMPLES_PER_DAY: u32 = 4_096;
/// 短引用长度：只用于跨行关联，不作完整性校验。
const SHORT_REF_CHARS: usize = 16;
/// 单行保留的命中引用上限。
const MAX_HIT_REFS: usize = 8;
/// 单行保留的纠错原因上限。
const MAX_CORRECTION_REASONS: usize = 8;

/// 一次 Memory 遥测样本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum MemoryMetricSample {
    /// 每轮召回一条。
    Recall(MemoryRecallSample),
    /// 每轮自治反馈一条。
    Governance(MemoryGovernanceSample),
    /// 每次写入一条。
    Write(MemoryWriteSample),
}

/// 召回形状样本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemoryRecallSample {
    /// 采样时刻（毫秒时间戳）。
    pub sampled_at_ms: u64,
    /// 进程标识。
    pub pid: u32,
    /// 召回状态：hybrid / text_fallback / core_fallback / skipped。
    pub status: String,
    /// 查询正文长度；只记长度，不记内容。
    pub query_chars: u32,
    /// 召回命中条数。
    pub hit_count: u32,
    /// 实际注入模型上下文的条数。
    pub prompt_injected_count: u32,
    /// 最高命中分，单位基点。
    pub top_score_basis_points: u16,
    /// 本次召回耗时（毫秒）。
    pub elapsed_ms: u64,
    /// 命中引用的短指纹，至多 8 条。
    pub hit_ref_fingerprints: Vec<String>,
    /// 召回作用域命名空间。
    pub namespace: String,
    /// 生效的召回 Token 预算；skipped 为 0。
    #[serde(default)]
    pub budget_tokens: u32,
    /// 入选卡片的 L1 摘要 Token 合计。
    #[serde(default)]
    pub budget_used_tokens: u32,
    /// 进入装箱的候选数（merge 去重、截断后）。
    #[serde(default)]
    pub candidate_count: u32,
    /// 因预算被丢弃的候选数。
    #[serde(default)]
    pub dropped_by_budget: u32,
    /// 被压缩摘要的候选数。
    #[serde(default)]
    pub compacted_count: u32,
    /// 压缩省下的 Token 估算。
    #[serde(default)]
    pub saved_tokens: u32,
}

/// 自治反馈样本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemoryGovernanceSample {
    /// 采样时刻（毫秒时间戳）。
    pub sampled_at_ms: u64,
    /// 进程标识。
    pub pid: u32,
    /// 治理结果状态：applied；失败时为 failed:<stage>。
    pub status: String,
    /// 本轮 run 是否正常完成。
    pub run_completed: bool,
    /// 本轮失败工具数。
    pub failed_tool_count: u32,
    /// 扫描记录数。
    pub scanned_records: u32,
    /// 本轮被采用的记忆数。
    pub adopted_hit_count: u32,
    /// 本轮降权候选数。
    pub downrank_hit_count: u32,
    /// 升权记录数。
    pub boosted: u32,
    /// 降权记录数。
    pub downranked: u32,
    /// 自动归档记录数。
    pub archived: u32,
    /// 自动遗忘记录数。
    pub forgotten: u32,
    /// 纠错原因标签，至多 8 条。
    pub correction_reasons: Vec<String>,
}

/// 写入质量样本：只落长度、状态与计数，不落任何正文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemoryWriteSample {
    /// 采样时刻（毫秒时间戳）。
    pub sampled_at_ms: u64,
    /// 进程标识。
    pub pid: u32,
    /// 状态：accepted|merged|revised|rejected_validation|similar_blocked|admission_rejected|error。
    pub status: String,
    /// 写入类型（与样本判别标签 `kind` 区分，序列化为 `memoryKind`）。
    pub memory_kind: String,
    /// 摘要 Token 数（estimate_l1_tokens 口径）。
    pub summary_tokens: u32,
    /// 标题字符数。
    pub title_chars: u32,
    /// 触发线索字符数。
    pub trigger_cue_chars: u32,
    /// 反模式字符数。
    #[serde(default)]
    pub anti_pattern_chars: u32,
    /// 标签个数。
    pub tag_count: u32,
    /// 是否合并了既有同内容卡。
    pub merged_existing: bool,
    /// 本次替代的旧卡数。
    pub superseded_count: u32,
    /// 最相似卡片的相似度（basis points，0 表示无）。
    #[serde(default)]
    pub similarity_bp: u16,
    /// 命名空间。
    pub namespace: String,
    /// 写入耗时（毫秒）。
    pub elapsed_ms: u64,
}

/// 登记一次召回样本；任何失败只告警。
pub(crate) fn record_recall(config_path: &Path, sample: MemoryRecallSample) {
    write_sample(config_path, &MemoryMetricSample::Recall(sample));
}

/// 登记一次自治反馈样本；任何失败只告警。
pub(crate) fn record_governance(config_path: &Path, sample: MemoryGovernanceSample) {
    write_sample(config_path, &MemoryMetricSample::Governance(sample));
}

/// 登记一次写入质量样本；任何失败只告警。
pub(crate) fn record_write(config_path: &Path, sample: MemoryWriteSample) {
    write_sample(config_path, &MemoryMetricSample::Write(sample));
}

/// 把命中引用截成短指纹；保留尾部标识，便于与库内记录关联。
pub(crate) fn short_ref(value: &str) -> String {
    let tail = value.rsplit(':').next().unwrap_or(value);
    tail.chars().take(SHORT_REF_CHARS).collect()
}

/// 截断引用列表，避免单行无限长。
pub(crate) fn limited_refs(values: &[String]) -> Vec<String> {
    values
        .iter()
        .take(MAX_HIT_REFS)
        .map(|value| short_ref(value))
        .collect()
}

/// 截断纠错原因列表，去重后保留至多 8 条。
pub(crate) fn limited_reasons(values: &[&str]) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .iter()
        .filter(|value| seen.insert(**value))
        .take(MAX_CORRECTION_REASONS)
        .map(|value| (*value).to_owned())
        .collect()
}

fn write_sample(config_path: &Path, sample: &MemoryMetricSample) {
    let Ok(data_dir) = crate::runtime_paths::runtime_axon_data_path_static(config_path) else {
        return;
    };
    if let Err(error) = append_sample(&data_dir, sample) {
        axon_logger::warning(&format!("Memory 遥测落盘失败：{error}"));
    }
}

/// 返回 Memory 遥测分片目录，供写出与回收共用同一口径。
pub(crate) fn metrics_directory(data_dir: &Path) -> PathBuf {
    data_dir.join(MEMORY_METRICS_DIR_NAME)
}

fn append_sample(data_dir: &Path, sample: &MemoryMetricSample) -> Result<(), String> {
    let directory = metrics_directory(data_dir);
    ensure_directory(&directory)?;
    let date = sample_date(sample_time_ms(sample));
    if !quota_allows(&date) {
        return Ok(());
    }
    let line = serde_json::to_string(sample).map_err(|error| format!("序列化采样失败：{error}"))?;
    MEMORY_METRICS_SHARD_STORE
        .append_line(logical_path(&directory, &date), line.as_bytes())
        .map_err(|error| format!("追加采样失败：{error}"))
}

/// 目录创建结果进程内缓存：同一目录只创建一次，避免每轮多一次系统调用。
fn ensure_directory(directory: &Path) -> Result<(), String> {
    static CREATED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let created = CREATED.get_or_init(|| Mutex::new(HashSet::new()));
    {
        let Ok(guard) = created.lock() else {
            // 锁中毒时退化为直接创建，不因遥测影响主流程。
            return std::fs::create_dir_all(directory)
                .map_err(|error| format!("创建 Memory 遥测目录失败：{error}"));
        };
        if guard.contains(directory) {
            return Ok(());
        }
    }
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("创建 Memory 遥测目录失败：{error}"))?;
    if let Ok(mut guard) = created.lock() {
        guard.insert(directory.to_path_buf());
    }
    Ok(())
}

fn sample_time_ms(sample: &MemoryMetricSample) -> u64 {
    match sample {
        MemoryMetricSample::Recall(recall) => recall.sampled_at_ms,
        MemoryMetricSample::Governance(governance) => governance.sampled_at_ms,
        MemoryMetricSample::Write(write) => write.sampled_at_ms,
    }
}

/// 同时跟踪的日期上限；跨日只需保留最近几个自然日。
const MAX_TRACKED_DATES: usize = 4;

/// 日配额判定：按日期分别计数，超限后静默停写。
///
/// 用映射而不是单个 `(date, count)`：并行测试与跨日回放会交替传入不同日期，
/// 单槽实现会被后来的日期重置计数，导致配额判定失真。
fn quota_allows(date: &str) -> bool {
    static STATE: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();
    let state = STATE.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(mut guard) = state.lock() else {
        return false;
    };
    quota_allows_in(&mut guard, date)
}

/// 配额判定主体：抽成纯函数，测试用独立映射验证淘汰语义，避免共享 `static` 互相污染。
fn quota_allows_in(counts: &mut HashMap<String, u32>, date: &str) -> bool {
    if counts.len() >= MAX_TRACKED_DATES && !counts.contains_key(date) {
        // 淘汰最旧日期而不是清空：清空会把当天的计数一起抹掉，配额可被绕过。
        if let Some(oldest) = counts.keys().min().cloned() {
            counts.remove(&oldest);
        }
    }
    let count = counts.entry(date.to_owned()).or_insert(0);
    if *count >= MEMORY_METRICS_MAX_SAMPLES_PER_DAY {
        return false;
    }
    *count = count.saturating_add(1);
    true
}

fn logical_path(directory: &Path, date: &str) -> PathBuf {
    directory.join(format!(
        "{MEMORY_METRICS_FILE_PREFIX}{date}{MEMORY_METRICS_FILE_SUFFIX}"
    ))
}

fn sample_date(timestamp_ms: u64) -> String {
    let timestamp_ms = i64::try_from(timestamp_ms).unwrap_or(i64::MAX);
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(timestamp_ms)
        .map(|value| value.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "unknown".to_owned())
}

/// 当前毫秒时间戳。
pub(crate) fn current_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| u64::try_from(value.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recall_sample() -> MemoryRecallSample {
        MemoryRecallSample {
            sampled_at_ms: 1_700_000_000_000,
            pid: 42,
            status: "hybrid".to_owned(),
            query_chars: 128,
            hit_count: 5,
            prompt_injected_count: 3,
            top_score_basis_points: 8_500,
            elapsed_ms: 37,
            hit_ref_fingerprints: vec!["6cb23e37a23a2893".to_owned()],
            namespace: "memory-scope:local".to_owned(),
            budget_tokens: 1_024,
            budget_used_tokens: 900,
            candidate_count: 8,
            dropped_by_budget: 2,
            compacted_count: 3,
            saved_tokens: 420,
        }
    }

    fn write_sample() -> MemoryWriteSample {
        MemoryWriteSample {
            sampled_at_ms: 1_700_000_000_000,
            pid: 42,
            status: "accepted".to_owned(),
            memory_kind: "knowledge".to_owned(),
            summary_tokens: 88,
            title_chars: 12,
            trigger_cue_chars: 20,
            anti_pattern_chars: 18,
            tag_count: 2,
            merged_existing: false,
            superseded_count: 0,
            similarity_bp: 6_500,
            namespace: "memory-scope:local".to_owned(),
            elapsed_ms: 5,
        }
    }

    fn governance_sample() -> MemoryGovernanceSample {
        MemoryGovernanceSample {
            sampled_at_ms: 1_700_000_000_000,
            pid: 42,
            status: "applied".to_owned(),
            run_completed: true,
            failed_tool_count: 0,
            scanned_records: 12,
            adopted_hit_count: 3,
            downrank_hit_count: 0,
            boosted: 3,
            downranked: 0,
            archived: 0,
            forgotten: 0,
            correction_reasons: Vec::new(),
        }
    }

    /// 样本按 camelCase 落盘并能原样回读，且带 kind 判别标签。
    #[test]
    fn samples_round_trip_through_json() {
        let recall = MemoryMetricSample::Recall(recall_sample());
        let line = serde_json::to_string(&recall).expect("序列化");
        assert!(
            line.contains("\"kind\":\"recall\"") && line.contains("\"topScoreBasisPoints\""),
            "落盘字段为 camelCase 且带 kind：{line}"
        );
        let decoded: MemoryMetricSample = serde_json::from_str(&line).expect("回读");
        assert_eq!(decoded, recall);

        let governance = MemoryMetricSample::Governance(governance_sample());
        let line = serde_json::to_string(&governance).expect("序列化");
        assert!(line.contains("\"kind\":\"governance\""), "{line}");
        let decoded: MemoryMetricSample = serde_json::from_str(&line).expect("回读");
        assert_eq!(decoded, governance);

        let write = MemoryMetricSample::Write(write_sample());
        let line = serde_json::to_string(&write).expect("序列化");
        assert!(
            line.contains("\"kind\":\"write\"")
                && line.contains("\"memoryKind\":\"knowledge\"")
                && line.contains("\"summaryTokens\""),
            "{line}"
        );
        let decoded: MemoryMetricSample = serde_json::from_str(&line).expect("回读");
        assert_eq!(decoded, write);
    }

    /// 旧召回 JSON 缺少预算字段时应按 0 反序列化。
    #[test]
    fn legacy_recall_sample_defaults_budget_fields_to_zero() {
        let legacy = r#"{"kind":"recall","sampledAtMs":1,"pid":2,"status":"hybrid","queryChars":3,"hitCount":4,"promptInjectedCount":4,"topScoreBasisPoints":5000,"elapsedMs":6,"hitRefFingerprints":[],"namespace":"n"}"#;
        let decoded: MemoryMetricSample = serde_json::from_str(legacy).expect("旧样本兼容");
        let MemoryMetricSample::Recall(recall) = decoded else {
            panic!("kind 判别应为 recall");
        };
        assert_eq!(recall.budget_tokens, 0);
        assert_eq!(recall.budget_used_tokens, 0);
        assert_eq!(recall.candidate_count, 0);
        assert_eq!(recall.dropped_by_budget, 0);
        assert_eq!(recall.compacted_count, 0);
        assert_eq!(recall.saved_tokens, 0);
    }

    /// 落盘路径按日期分片，避免单文件无限增长。
    #[test]
    fn samples_are_sharded_by_date() {
        let directory = PathBuf::from("data");
        assert_eq!(
            logical_path(&directory, "2026-12-14"),
            PathBuf::from("data").join("samples-2026-12-14.jsonl")
        );
    }

    /// 样本目录必须落在运行态 `data` 之下，与保留期回收同口径。
    #[test]
    fn sample_directory_lives_under_runtime_data() {
        let data_dir = PathBuf::from("axon-root").join(axon_config::AXON_RUNTIME_DATA_DIR);
        assert_eq!(
            metrics_directory(&data_dir),
            data_dir.join(MEMORY_METRICS_DIR_NAME)
        );
    }

    /// 引用截断只保留尾部标识且不超长。
    #[test]
    fn short_ref_keeps_tail_identifier() {
        let value = "memory-tool:6cb23e37a23a2893eda917b18a1a97b9";
        assert_eq!(short_ref(value), "6cb23e37a23a2893");
        assert_eq!(short_ref("plain"), "plain");
    }

    /// 引用与原因列表都必须截断，单行体量才可控。
    #[test]
    fn lists_are_truncated() {
        let refs = (0..20)
            .map(|index| format!("ref:{index}"))
            .collect::<Vec<_>>();
        assert_eq!(limited_refs(&refs).len(), MAX_HIT_REFS);
        let reasons = vec!["failedReplay", "failedReplay", "staleCommand"];
        assert_eq!(
            limited_reasons(&reasons),
            vec!["failedReplay", "staleCommand"]
        );
    }

    /// 日配额到顶后静默停写。
    #[test]
    fn quota_stops_writing_after_daily_cap() {
        let date = "1999-01-01";
        assert!(quota_allows(date));
        for _ in 1..MEMORY_METRICS_MAX_SAMPLES_PER_DAY {
            assert!(quota_allows(date));
        }
        assert!(!quota_allows(date));
        // 换日重置。
        assert!(quota_allows("1999-01-02"));
    }

    /// 日期槽位满时只淘汰最旧一条，不能把其它日期的计数一起清零。
    #[test]
    fn eviction_keeps_other_day_counters() {
        let mut counts = HashMap::new();
        let saturated = "2002-05-01";
        for _ in 0..MEMORY_METRICS_MAX_SAMPLES_PER_DAY {
            assert!(quota_allows_in(&mut counts, saturated));
        }
        assert!(!quota_allows_in(&mut counts, saturated), "到顶后应停写");

        // 第二条日期填到只差一次到顶，用来观察淘汰是否误伤其它日期。
        let near_cap = "2002-05-02";
        for _ in 0..(MEMORY_METRICS_MAX_SAMPLES_PER_DAY - 1) {
            assert!(quota_allows_in(&mut counts, near_cap));
        }
        assert!(quota_allows_in(&mut counts, "2002-05-03"));
        assert!(quota_allows_in(&mut counts, "2002-05-04"));

        // 第 5 个日期触发淘汰：最旧的 `2002-05-01` 被移除。
        assert!(quota_allows_in(&mut counts, "2002-05-05"));
        // 淘汰实现若退化成 `clear()`，`near_cap` 计数会被清零，下面第二次就会误判为可写。
        assert!(quota_allows_in(&mut counts, near_cap));
        assert!(
            !quota_allows_in(&mut counts, near_cap),
            "淘汰不应重置其它日期的计数"
        );
        // 被淘汰的日期重新从 0 计数。
        assert!(quota_allows_in(&mut counts, saturated));
    }

    /// 目录写不进去时只返回错误，不 panic。
    #[test]
    fn unwritable_directory_reports_error_without_panic() {
        let root = axon_test_support::test_temp_root().join("memory_metrics_unwritable");
        std::fs::create_dir_all(&root).expect("建根目录");
        // 用一个文件占住目录名，create_dir_all 必然失败。
        let blocker = root.join(MEMORY_METRICS_DIR_NAME);
        std::fs::write(&blocker, b"block").expect("占位");
        let error = append_sample(&root, &MemoryMetricSample::Recall(recall_sample()));
        assert!(error.is_err(), "目录被占时应返回错误");
        let _ = std::fs::remove_dir_all(root);
    }

    /// 端到端：真实写入当日分片并被逐行解析回来，证明落盘链路可用。
    #[test]
    fn samples_reach_disk_and_parse_back() {
        let root = axon_test_support::test_temp_root().join("memory_metrics_e2e");
        std::fs::create_dir_all(&root).expect("建根目录");
        append_sample(&root, &MemoryMetricSample::Recall(recall_sample())).expect("写召回样本");
        append_sample(&root, &MemoryMetricSample::Governance(governance_sample()))
            .expect("写治理样本");
        let date = sample_date(1_700_000_000_000);
        // 分片存储会给逻辑路径追加 `.NNNNNN` 序号，读回时按前缀匹配实际文件。
        let prefix = format!("{MEMORY_METRICS_FILE_PREFIX}{date}");
        let content = std::fs::read_dir(metrics_directory(&root))
            .expect("列目录")
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(prefix.as_str())
            })
            .map(|entry| std::fs::read_to_string(entry.path()).expect("读回分片"))
            .collect::<String>();
        let lines = content.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 2, "两次登记应产生两行");
        let first: MemoryMetricSample = serde_json::from_str(lines[0]).expect("解析首行");
        let second: MemoryMetricSample = serde_json::from_str(lines[1]).expect("解析次行");
        assert!(matches!(first, MemoryMetricSample::Recall(_)));
        assert!(matches!(second, MemoryMetricSample::Governance(_)));
        let _ = std::fs::remove_dir_all(root);
    }

    /// 入口级闭环：从 `record_recall` 进，按配置文件路径解析出 `data/memory-metrics`，
    /// 真实落盘一行。这条覆盖「调用点 → 目录解析 → 分片写入」的完整链路。
    #[test]
    fn record_recall_resolves_data_dir_from_config_path() {
        let root = axon_test_support::test_temp_root().join("memory_metrics_entry");
        std::fs::create_dir_all(&root).expect("建根目录");
        // 非默认配置路径时，运行根取配置文件所在目录。
        let config_path = root.join("axon.toml");
        std::fs::write(&config_path, b"").expect("占位配置");
        record_recall(&config_path, recall_sample());
        let directory = root
            .join(axon_config::AXON_RUNTIME_DATA_DIR)
            .join(MEMORY_METRICS_DIR_NAME);
        // 分片存储会同时留下 `.lock` 等辅助文件，只统计样本分片。
        let written = std::fs::read_dir(&directory)
            .expect("遥测目录应已创建")
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.starts_with(MEMORY_METRICS_FILE_PREFIX)
                    && name.ends_with(MEMORY_METRICS_FILE_SUFFIX)
            })
            .count();
        assert_eq!(written, 1, "应恰好产生一个当日样本分片");
        let _ = std::fs::remove_dir_all(root);
    }
}
