//! 情绪认知遥测：按轮登记评估器判定与规则层建议。
//!
//! 情绪链路目前有两段事实：评估器给出 `userAffect`（落进 `affect_sequence`），
//! 规则层给出精力建议并影响人格状态。但「评估器到底给了什么标签、置信度多少、
//! 这些标签有没有真的改变表达」在日志里查不到，因此无法判断这条链路是否值得维护。
//!
//! 按 `thread-io-metrics` 同一范式补上：每轮人格结算至多一行 JSONL，按日期分片，
//! 上限 4 MiB，写入失败只告警、绝不影响主流程。
//!
//! 只落标签与计数，不落用户原话、不落推断依据正文。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use axon_jsonl::ShardedJsonlStore;
use serde::{Deserialize, Serialize};

/// 样本目录名，与 `thread-io-metrics`、`memory-metrics` 并列。
pub(crate) const AFFECT_METRICS_DIR_NAME: &str = "affect-metrics";
const AFFECT_METRICS_FILE_PREFIX: &str = "samples-";
const AFFECT_METRICS_FILE_SUFFIX: &str = ".jsonl";
const AFFECT_METRICS_MAX_SHARD_BYTES: u64 = 4 * 1024 * 1024;
const AFFECT_METRICS_SHARD_STORE: ShardedJsonlStore =
    ShardedJsonlStore::with_max_shard_bytes(AFFECT_METRICS_MAX_SHARD_BYTES);

/// 单进程每自然日样本上限：单行约 300 字节，每日上限约 1.2 MiB。
const AFFECT_METRICS_MAX_SAMPLES_PER_DAY: u32 = 4_096;
/// 序列尾部保留条数。
const AFFECT_SEQUENCE_TAIL: usize = 2;

/// 一次人格结算的情绪采样。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AffectSample {
    /// 采样时刻（毫秒时间戳）。
    pub sampled_at_ms: u64,
    /// 进程标识。
    pub pid: u32,
    /// 本轮终态：completed / failed / interrupted。
    pub final_status: String,
    /// 结算结果：applied / alreadyApplied / unchanged / failed。
    pub settlement: String,
    /// 评估器给出的用户状态标签；空串表示未评估。
    pub affect_label: String,
    /// 评估器给出的用户疲劳度标签；空串表示未评估。
    pub fatigue_label: String,
    /// 用户状态序列长度。
    pub affect_sequence_len: u32,
    /// 序列尾部标签，至多 2 条。
    pub affect_sequence_tail: Vec<String>,
    /// 规则层给出的精力建议：light / normal / heavy；空串表示未介入。
    pub rule_fatigue: String,
    /// 规则层给出的可读原因。
    pub rule_cause: String,
    /// 本轮最终采用的疲劳档：low / normal / high；空串表示未写入。
    pub resolved_fatigue: String,
    /// 是否因为评估器给了疲劳档而跳过规则层。
    pub resolved_from_model: bool,
    /// 表达漂移程度，单位基点。
    pub persona_drift_bp: u16,
}

/// 登记一次人格结算样本；任何失败只告警。
pub(crate) fn record(config_path: &Path, sample: AffectSample) {
    let Ok(data_dir) = crate::runtime_paths::runtime_axon_data_path_static(config_path) else {
        return;
    };
    if let Err(error) = append_sample(&data_dir, &sample) {
        axon_logger::warning(&format!("情绪遥测落盘失败：{error}"));
    }
}

/// 取序列尾部；只保留最近两条，避免单行随会话变长。
pub(crate) fn sequence_tail(sequence: Option<&[String]>) -> Vec<String> {
    let Some(sequence) = sequence else {
        return Vec::new();
    };
    let start = sequence.len().saturating_sub(AFFECT_SEQUENCE_TAIL);
    sequence[start..].to_vec()
}

/// 返回情绪遥测分片目录，供写出与回收共用同一口径。
pub(crate) fn metrics_directory(data_dir: &Path) -> PathBuf {
    data_dir.join(AFFECT_METRICS_DIR_NAME)
}

fn append_sample(data_dir: &Path, sample: &AffectSample) -> Result<(), String> {
    let directory = metrics_directory(data_dir);
    ensure_directory(&directory)?;
    let date = sample_date(sample.sampled_at_ms);
    if !quota_allows(&date) {
        return Ok(());
    }
    let line = serde_json::to_string(sample).map_err(|error| format!("序列化采样失败：{error}"))?;
    AFFECT_METRICS_SHARD_STORE
        .append_line(logical_path(&directory, &date), line.as_bytes())
        .map_err(|error| format!("追加采样失败：{error}"))
}

/// 目录创建结果进程内缓存：同一目录只创建一次，避免每轮多一次系统调用。
fn ensure_directory(directory: &Path) -> Result<(), String> {
    static CREATED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let created = CREATED.get_or_init(|| Mutex::new(HashSet::new()));
    {
        let Ok(guard) = created.lock() else {
            return std::fs::create_dir_all(directory)
                .map_err(|error| format!("创建情绪遥测目录失败：{error}"));
        };
        if guard.contains(directory) {
            return Ok(());
        }
    }
    std::fs::create_dir_all(directory).map_err(|error| format!("创建情绪遥测目录失败：{error}"))?;
    if let Ok(mut guard) = created.lock() {
        guard.insert(directory.to_path_buf());
    }
    Ok(())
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
    if *count >= AFFECT_METRICS_MAX_SAMPLES_PER_DAY {
        return false;
    }
    *count = count.saturating_add(1);
    true
}

fn logical_path(directory: &Path, date: &str) -> PathBuf {
    directory.join(format!(
        "{AFFECT_METRICS_FILE_PREFIX}{date}{AFFECT_METRICS_FILE_SUFFIX}"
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

    fn sample() -> AffectSample {
        AffectSample {
            sampled_at_ms: 1_700_000_000_000,
            pid: 42,
            final_status: "completed".to_owned(),
            settlement: "applied".to_owned(),
            affect_label: "frustrated".to_owned(),
            fatigue_label: "high".to_owned(),
            affect_sequence_len: 3,
            affect_sequence_tail: vec!["neutral".to_owned(), "frustrated".to_owned()],
            rule_fatigue: "normal".to_owned(),
            rule_cause: "近 30 分钟 6 轮，节奏密集".to_owned(),
            resolved_fatigue: "high".to_owned(),
            resolved_from_model: true,
            persona_drift_bp: 120,
        }
    }

    /// 样本按 camelCase 落盘并能原样回读。
    #[test]
    fn samples_round_trip_through_json() {
        let sample = sample();
        let line = serde_json::to_string(&sample).expect("序列化");
        assert!(
            line.contains("\"affectLabel\"") && line.contains("\"ruleFatigue\""),
            "落盘字段为 camelCase：{line}"
        );
        let decoded: AffectSample = serde_json::from_str(&line).expect("回读");
        assert_eq!(decoded, sample);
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
            data_dir.join(AFFECT_METRICS_DIR_NAME)
        );
    }

    /// 序列尾部只保留最近两条，且空序列不 panic。
    #[test]
    fn sequence_tail_keeps_last_two() {
        assert!(sequence_tail(None).is_empty());
        let sequence = vec![
            "a".to_owned(),
            "b".to_owned(),
            "c".to_owned(),
            "d".to_owned(),
        ];
        assert_eq!(sequence_tail(Some(&sequence)), vec!["c", "d"]);
        let short = vec!["only".to_owned()];
        assert_eq!(sequence_tail(Some(&short)), vec!["only"]);
    }

    /// 目录写不进去时只返回错误，不 panic。
    #[test]
    fn unwritable_directory_reports_error_without_panic() {
        let root = axon_test_support::test_temp_root().join("affect_metrics_unwritable");
        std::fs::create_dir_all(&root).expect("建根目录");
        let blocker = root.join(AFFECT_METRICS_DIR_NAME);
        std::fs::write(&blocker, b"block").expect("占位");
        let error = append_sample(&root, &sample());
        assert!(error.is_err(), "目录被占时应返回错误");
        let _ = std::fs::remove_dir_all(root);
    }

    /// 日配额到顶后静默停写，换日重置。
    #[test]
    fn quota_stops_writing_after_daily_cap() {
        let date = "1998-02-03";
        assert!(quota_allows(date));
        for _ in 1..AFFECT_METRICS_MAX_SAMPLES_PER_DAY {
            assert!(quota_allows(date));
        }
        assert!(!quota_allows(date));
        assert!(quota_allows("1998-02-04"));
    }

    /// 日期槽位满时只淘汰最旧一条，不能把其它日期的计数一起清零。
    #[test]
    fn eviction_keeps_other_day_counters() {
        let mut counts = HashMap::new();
        let saturated = "2001-03-01";
        for _ in 0..AFFECT_METRICS_MAX_SAMPLES_PER_DAY {
            assert!(quota_allows_in(&mut counts, saturated));
        }
        assert!(!quota_allows_in(&mut counts, saturated), "到顶后应停写");

        // 第二条日期填到只差一次到顶，用来观察淘汰是否误伤其它日期。
        let near_cap = "2001-03-02";
        for _ in 0..(AFFECT_METRICS_MAX_SAMPLES_PER_DAY - 1) {
            assert!(quota_allows_in(&mut counts, near_cap));
        }
        assert!(quota_allows_in(&mut counts, "2001-03-03"));
        assert!(quota_allows_in(&mut counts, "2001-03-04"));

        // 第 5 个日期触发淘汰：最旧的 `2001-03-01` 被移除。
        assert!(quota_allows_in(&mut counts, "2001-03-05"));
        // 淘汰实现若退化成 `clear()`，`near_cap` 计数会被清零，下面第二次就会误判为可写。
        assert!(quota_allows_in(&mut counts, near_cap));
        assert!(
            !quota_allows_in(&mut counts, near_cap),
            "淘汰不应重置其它日期的计数"
        );
        // 被淘汰的日期重新从 0 计数。
        assert!(quota_allows_in(&mut counts, saturated));
    }

    /// 端到端：真实写入当日分片并被解析回来，证明落盘链路可用。
    #[test]
    fn samples_reach_disk_and_parse_back() {
        let root = axon_test_support::test_temp_root().join("affect_metrics_e2e");
        std::fs::create_dir_all(&root).expect("建根目录");
        append_sample(&root, &sample()).expect("写情绪样本");
        let date = sample_date(sample().sampled_at_ms);
        // 分片存储会给逻辑路径追加 `.NNNNNN` 序号，读回时按前缀匹配实际文件。
        let prefix = format!("{AFFECT_METRICS_FILE_PREFIX}{date}");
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
        assert_eq!(lines.len(), 1, "一次登记应产生一行");
        let decoded: AffectSample = serde_json::from_str(lines[0]).expect("解析");
        assert_eq!(decoded.affect_label, "frustrated");
        let _ = std::fs::remove_dir_all(root);
    }
}
