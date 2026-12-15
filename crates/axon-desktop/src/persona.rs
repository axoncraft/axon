//! 人格状态只读透传的桌面端 IPC 壳。

use serde_json::Value;

/// 读取已持久化的人格状态摘要。
///
/// # Errors
///
/// 网关不可达、未授权或响应不是合法 JSON 时返回中文诊断。
#[tauri::command(async)]
pub fn persona_summary() -> Result<Value, String> {
    axon_client_core::persona::persona_summary()
}

/// 读取默认形象资产（`art-halfbody.png` 的 Base64 视图）。
///
/// # Errors
///
/// 网关不可达、未授权或形象尚未放置时返回中文诊断。
#[tauri::command(async)]
pub fn persona_portrait() -> Result<Value, String> {
    axon_client_core::persona::persona_portrait()
}

/// 列出网关人格目录下的可用图片文件名（`.png` / `.webp`）。
///
/// # Errors
///
/// 网关不可达、未授权或响应不是合法 JSON 时返回中文诊断。
#[tauri::command(async)]
pub fn persona_assets() -> Result<Value, String> {
    axon_client_core::persona::persona_assets()
}

/// 按安全文件名读取人格目录下的指定形象资产（`.png` / `.webp` 的 Base64 视图）。
///
/// # Errors
///
/// 文件名不合法、网关不可达或资产不存在时返回中文诊断。
#[tauri::command(async)]
pub fn persona_portrait_file(file: String) -> Result<Value, String> {
    axon_client_core::persona::persona_portrait_file(&file)
}

/// 浏览器调试桥的分派入口：与 Tauri 命令共用同一份真实网关实现。
pub(crate) fn dispatch_dev_command(command: &str, args: &Value) -> Option<Result<Value, String>> {
    match command {
        "persona_summary" => Some(persona_summary()),
        "persona_portrait" => Some(persona_portrait()),
        "persona_assets" => Some(persona_assets()),
        "persona_portrait_file" => {
            let file = args
                .get("file")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Some(persona_portrait_file(file))
        }
        _ => None,
    }
}
