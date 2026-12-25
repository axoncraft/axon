use clap::Args;
use serde_json::{Value, json};

use crate::{CliRunResult, OutputFormat, management_commands::cli_error};

use super::render::render_value;
use super::{MEMORY_STATUS_READY, MemoryCliContext, view::record_json};

/// `axon memory inspect` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemoryInspectCommand {
    /// 卡片 ID。
    pub memory_id: u64,
}

pub(super) fn run_memory_inspect(
    format: OutputFormat,
    context: &MemoryCliContext,
    command: &MemoryInspectCommand,
) -> CliRunResult {
    if command.memory_id == 0 {
        return cli_error("memory_id 必须是正整数");
    }
    let now = super::now_ms();
    let Some((lib, record)) = context
        .orchestrator
        .find_card_anywhere(command.memory_id, now)
    else {
        return cli_error(format!("未找到记忆卡片: {}", command.memory_id));
    };
    let lineage = lib.get_detail(command.memory_id).map(|(_, l)| l);
    let lineage_json = json!({
        "supersedes": lineage.as_ref().map(|l| {
            l.supersedes.iter().map(|c| {
                json!({
                    "memoryId": c.card_id.to_string(),
                    "uri": c.uri,
                    "title": if c.title.is_empty() { Value::Null } else { json!(c.title) },
                    "summary": c.summary,
                    "archived": c.archived,
                    "updatedAtMs": c.updated_at_ms,
                })
            }).collect::<Vec<_>>()
        }).unwrap_or_default(),
        "supersededBy": lineage.as_ref().and_then(|l| l.superseded_by.as_ref()).map(|c| json!({
            "memoryId": c.card_id.to_string(),
            "uri": c.uri,
            "title": if c.title.is_empty() { Value::Null } else { json!(c.title) },
            "summary": c.summary,
            "archived": c.archived,
            "updatedAtMs": c.updated_at_ms,
        })),
    });
    let mut view = record_json(&record);
    if let Some(map) = view.as_object_mut() {
        map.insert("body".to_owned(), Value::String(record.body.clone()));
        map.insert(
            "libraryRoot".to_owned(),
            Value::String(lib.library_root.to_string_lossy().into_owned()),
        );
    }
    render_value(
        format,
        &json!({
            "status": MEMORY_STATUS_READY,
            "record": view,
            "lineage": lineage_json,
        }),
    )
}
