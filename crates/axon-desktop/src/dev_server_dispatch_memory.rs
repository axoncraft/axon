//! 开发调试桥的长期记忆命令分派（从 `dev_server_dispatch.rs` 拆分以守住 700 行上限）。

use serde_json::Value;

/// 处理 `memory_*` 调试桥命令；非记忆命令返回 `None`。
pub(crate) fn dispatch_memory_command(
    command: &str,
    args: &Value,
) -> Option<Result<Value, String>> {
    let as_str = |key: &str| -> Result<String, String> {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("参数 {key} 缺失或类型错误"))
    };
    let optional_string =
        |key: &str| -> Option<String> { args.get(key).and_then(Value::as_str).map(str::to_owned) };
    let result = match command {
        "memory_list" => crate::automation::memory_list(
            optional_string("memoryKind"),
            optional_string("scope"),
            optional_string("status"),
            args.get("limit")
                .and_then(Value::as_u64)
                .and_then(|value| usize::try_from(value).ok()),
            args.get("cursorUpdatedAtMs").and_then(Value::as_u64),
            optional_string("cursorMemoryId"),
            optional_string("q").or_else(|| optional_string("query")),
        ),
        "memory_stats" => {
            crate::automation::memory_stats(optional_string("scope"), optional_string("status"))
        }
        "memory_scopes" => crate::automation::memory_scopes(),
        "memory_get" => as_str("memoryId").and_then(|id| crate::automation::memory_get(id)),
        "memory_write" => args
            .get("input")
            .cloned()
            .ok_or_else(|| "参数 input 缺失".to_owned())
            .and_then(crate::automation::memory_write),
        "memory_update" => {
            let mut input = args.get("input").cloned().unwrap_or_else(|| args.clone());
            if let Some(fields) = input.as_object_mut() {
                fields.remove("memoryId");
            }
            as_str("memoryId").and_then(|id| crate::automation::memory_update(id, input))
        }
        "memory_forget" => as_str("memoryId").and_then(crate::automation::memory_forget),
        "memory_archive" => as_str("memoryId").and_then(crate::automation::memory_archive),
        "memory_unarchive" => as_str("memoryId").and_then(crate::automation::memory_unarchive),
        "memory_consolidate" => crate::automation::memory_consolidate(),
        "memory_remove" => as_str("memoryId").and_then(crate::automation::memory_remove),
        _ => return None,
    };
    Some(result)
}
