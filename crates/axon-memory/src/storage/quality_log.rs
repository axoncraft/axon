//! 运行时质量观测 JSONL 存储（替代原 SQLite `memory_runtime_quality` 表）。

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use axon_domain::{AxonError, AxonResult, ratio_basis_points};
use serde::{Deserialize, Serialize};

use crate::storage::fs_atomic::atomic_write_bytes;

/// 单个主代理 turn 的质量观测记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRuntimeQualityObservation {
    /// turn 级稳定幂等键。
    pub observation_id: String,
    /// Provider 缓存读取 token。
    pub cache_read_input_tokens: u64,
    /// Provider 完整输入 token。
    pub complete_input_tokens: u64,
    /// 实际启动的深反思数量。
    pub reflection_attempts: u64,
    /// 已入池但未触发批处理的反思数量。
    pub reflection_deferred: u64,
    /// 实际产生 Memory 或 Skill 材料的反思数量。
    pub reflection_yields: u64,
    /// 已完成的语义显著性评估数量。
    pub semantic_assessments: u64,
    /// 被拒绝的错误 Memory 评估数量。
    pub false_memory_rejections: u64,
    /// 观测时间毫秒。
    pub recorded_at_ms: u64,
}

/// 聚合后的运行时质量指标。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRuntimeQualityReport {
    /// 幂等观测数量。
    pub observation_count: u64,
    /// Provider 缓存读取 token 总量。
    pub cache_read_input_tokens: u64,
    /// Provider 完整输入 token 总量。
    pub complete_input_tokens: u64,
    /// Provider Prompt Cache 命中率（basis points）。
    pub cache_hit_basis_points: u16,
    /// 深反思启动数量。
    pub reflection_attempts: u64,
    /// 入池待跑反思数量。
    pub reflection_deferred: u64,
    /// 深反思有效产出数量。
    pub reflection_yields: u64,
    /// 深反思有效产出率（basis points）。
    pub reflection_yield_basis_points: u16,
    /// 语义显著性评估数量。
    pub semantic_assessments: u64,
    /// 拒绝的错误 Memory 评估数量。
    pub false_memory_rejections: u64,
    /// 错误 Memory 评估拒绝率（basis points）。
    pub false_memory_rejection_basis_points: u16,
}

/// 质量观测存储句柄（绑定到单个 `<axon_root>/data/memory-quality/observations.jsonl`）。
#[derive(Debug, Clone)]
pub struct MemoryRuntimeQualityStore {
    path: PathBuf,
}

fn write_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

impl MemoryRuntimeQualityStore {
    /// 按运行配置打开（根目录取 `resolve_memory_axon_root(config.config_path)` 或 `AXON_RUNTIME_ROOT`）。
    pub fn open(config: &crate::MemoryConfigPaths) -> AxonResult<Self> {
        Ok(Self::open_for_root(&config.axon_root))
    }

    /// 按 axon_root 打开质量观测存储。
    #[must_use]
    pub fn open_for_root(axon_root: &Path) -> Self {
        Self {
            path: axon_root
                .join("data")
                .join("memory-quality")
                .join("observations.jsonl"),
        }
    }

    /// 观测文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 按 `observation_id` 顺序追加观测（O(1)）；文件超过 4096 行时才触发一次去重压缩。
    pub fn record_observation(
        &self,
        observation: &MemoryRuntimeQualityObservation,
    ) -> AxonResult<()> {
        const COMPACT_LINE_THRESHOLD: usize = 4_096;
        if observation.observation_id.trim().is_empty() || observation.recorded_at_ms == 0 {
            return Err(AxonError::memory_persistence("Memory 质量观测参数无效"));
        }
        let _guard = write_lock()
            .lock()
            .map_err(|_| AxonError::memory_persistence("quality log lock poisoned"))?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AxonError::memory_persistence(format!("创建质量目录失败: {e}")))?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| AxonError::memory_persistence(format!("打开质量观测日志失败: {e}")))?;
        let _file_lock = crate::storage::fs_atomic::FileWriteLock::acquire(
            self.path.parent().unwrap_or_else(|| Path::new(".")),
            "quality-log",
        )?;
        let line = serde_json::to_string(observation)
            .map_err(|e| AxonError::memory_persistence(format!("序列化质量观测失败: {e}")))?;
        writeln!(file, "{line}")
            .map_err(|e| AxonError::memory_persistence(format!("追加质量观测失败: {e}")))?;
        drop(file);
        if std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
            > (COMPACT_LINE_THRESHOLD as u64) * 192
        {
            let map = self.read_map()?;
            let mut body = String::new();
            for item in map.values() {
                if let Ok(row) = serde_json::to_string(item) {
                    body.push_str(&row);
                    body.push('\n');
                }
            }
            atomic_write_bytes(&self.path, body.as_bytes())?;
        }
        Ok(())
    }

    /// 聚合全部观测。
    pub fn report(&self) -> AxonResult<MemoryRuntimeQualityReport> {
        let _guard = write_lock()
            .lock()
            .map_err(|_| AxonError::memory_persistence("quality log lock poisoned"))?;
        let map = self.read_map()?;
        let mut report = MemoryRuntimeQualityReport {
            observation_count: map.len() as u64,
            ..MemoryRuntimeQualityReport::default()
        };
        for item in map.values() {
            report.cache_read_input_tokens = report
                .cache_read_input_tokens
                .saturating_add(item.cache_read_input_tokens);
            report.complete_input_tokens = report
                .complete_input_tokens
                .saturating_add(item.complete_input_tokens);
            report.reflection_attempts = report
                .reflection_attempts
                .saturating_add(item.reflection_attempts);
            report.reflection_deferred = report
                .reflection_deferred
                .saturating_add(item.reflection_deferred);
            report.reflection_yields = report
                .reflection_yields
                .saturating_add(item.reflection_yields);
            report.semantic_assessments = report
                .semantic_assessments
                .saturating_add(item.semantic_assessments);
            report.false_memory_rejections = report
                .false_memory_rejections
                .saturating_add(item.false_memory_rejections);
        }
        report.cache_hit_basis_points =
            ratio_basis_points(report.cache_read_input_tokens, report.complete_input_tokens);
        report.reflection_yield_basis_points =
            ratio_basis_points(report.reflection_yields, report.reflection_attempts);
        report.false_memory_rejection_basis_points =
            ratio_basis_points(report.false_memory_rejections, report.semantic_assessments);
        Ok(report)
    }

    fn read_map(&self) -> AxonResult<BTreeMap<String, MemoryRuntimeQualityObservation>> {
        let mut map = BTreeMap::new();
        if let Ok(text) = std::fs::read_to_string(&self.path) {
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                if let Ok(item) = serde_json::from_str::<MemoryRuntimeQualityObservation>(line) {
                    map.insert(item.observation_id.clone(), item);
                }
            }
        }
        Ok(map)
    }
}

/// 便捷追加一行 JSON（供外部兼容直写 JSONL 的场景）。
pub fn append_jsonl_line(path: &Path, value: &impl Serialize) -> AxonResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AxonError::memory_persistence(format!("创建目录失败: {e}")))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| AxonError::memory_persistence(format!("打开文件失败: {e}")))?;
    let line = serde_json::to_string(value)
        .map_err(|e| AxonError::memory_persistence(format!("序列化失败: {e}")))?;
    writeln!(file, "{line}")
        .map_err(|e| AxonError::memory_persistence(format!("写入文件失败: {e}")))
}
