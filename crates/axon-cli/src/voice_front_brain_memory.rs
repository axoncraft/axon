//! 语音前脑低延迟记忆召回：零网络阻塞，仅使用 L0 `palace` 缓存与本地侧车词法检索。

use std::path::Path;

use axon_config::AxonConfig;
use axon_memory::{MEMORY_GLOBAL_NAMESPACE_REF, MemoryHub, MemoryHybridQuery, MemoryHybridScope};

const VOICE_RECALL_LIMIT: usize = 3;
const VOICE_RECALL_MAX_TOKENS: usize = 320;

/// 为当前语音话语生成精简记忆提示（绝不发起远端 Embedding HTTP，保证低延迟）。
#[must_use]
pub(crate) fn recall_for_voice_turn(
    config_path: &Path,
    config: &AxonConfig,
    utterance: &str,
) -> Option<String> {
    let query_text = utterance.trim();
    if query_text.is_empty() {
        return None;
    }
    let hub = MemoryHub::shared_for_config(config_path, config).ok()?;
    let lib = hub.personal_library().ok()?;
    let hits = lib.search(
        &MemoryHybridQuery {
            query_text: query_text.to_owned(),
            query_embedding: None,
            limit: VOICE_RECALL_LIMIT,
            now_ms: axon_time::unix_now_ms(),
            scope: Some(MemoryHybridScope {
                user_ref: None,
                namespace_ref: MEMORY_GLOBAL_NAMESPACE_REF.to_owned(),
            }),
            kinds: None,
            time_range: None,
            max_tokens: Some(VOICE_RECALL_MAX_TOKENS),
            modality: None,
        },
        None,
        hub.vector_store(),
    );
    if hits.is_empty() {
        return None;
    }
    let mut lines = Vec::with_capacity(hits.len());
    for hit in hits {
        let summary = hit
            .record
            .record
            .source_trace
            .as_ref()
            .map(|t| t.summary.trim())
            .unwrap_or("");
        if summary.is_empty() {
            continue;
        }
        if let Some(anti) = hit
            .record
            .anti_pattern
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            lines.push(format!("- {summary}（避免：{anti}）"));
        } else {
            lines.push(format!("- {summary}"));
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_recall_returns_none_on_blank_utterance() {
        let dir = axon_test_support::test_temp_dir();
        let cfg_path = dir.path().join("config.toml");
        let cfg = AxonConfig::default();
        assert!(recall_for_voice_turn(&cfg_path, &cfg, "   ").is_none());
    }
}
