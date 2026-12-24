use std::fmt::Write as _;

use serde::Serialize;

use crate::{CliRunResult, OutputFormat, management_commands::json_result};

pub(super) fn render_value<T: Serialize>(format: OutputFormat, value: &T) -> CliRunResult {
    match format {
        OutputFormat::Json => json_result(value),
        OutputFormat::Text => {
            let mut stdout = serde_json::to_string_pretty(value).unwrap_or_default();
            stdout.push('\n');
            CliRunResult {
                exit_code: 0,
                stdout,
                stderr: String::new(),
            }
        }
    }
}

pub(super) fn render_search_text(hits: &[serde_json::Value]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "memory search hits={}", hits.len());
    for hit in hits {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}",
            hit.get("memoryId")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("-"),
            hit.get("scope")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("-"),
            hit.get("scoreBasisPoints")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
            hit.get("summary")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
        );
    }
    out
}
