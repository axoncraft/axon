//! 人格状态只读透传。
//!
//! 桌面端不直连运行态数据库：人格状态一律经网关读取，本模块只做一次薄透传。

use serde_json::Value;

use crate::gateway;

/// 读取已持久化的人格状态摘要。
///
/// # Errors
///
/// 网关不可达、未授权或响应不是合法 JSON 时返回中文诊断。
pub fn persona_summary() -> Result<Value, String> {
    gateway::get_json("/persona/summary")
}

/// 读取形象资产（默认 `art-halfbody.png` 的 Base64 视图）。
///
/// 只经网关读取，桌面端不直接访问运行态文件；标识为空时由调用方选择默认形象。
///
/// # Errors
///
/// 网关不可达、未授权或形象尚未放置时返回中文诊断。
pub fn persona_portrait() -> Result<Value, String> {
    gateway::get_json("/persona/portrait/art-halfbody.png")
}

/// 列出网关人格目录下的可用图片文件名（`.png` / `.webp`）。
///
/// # Errors
///
/// 网关不可达、未授权或响应不是合法 JSON 时返回中文诊断。
pub fn persona_assets() -> Result<Value, String> {
    gateway::get_json("/persona/assets")
}

/// 按安全文件名读取人格目录下的指定形象资产（`.png` / `.webp` 的 Base64 视图）。
///
/// # Errors
///
/// 文件名不合法、网关不可达、未授权或资产不存在时返回中文诊断。
pub fn persona_portrait_file(file: &str) -> Result<Value, String> {
    let trimmed = file.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        return Err("形象文件名不合法".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.ends_with(".png") && !lower.ends_with(".webp") {
        return Err("仅支持读取 PNG 或 WebP 形象资产".to_owned());
    }
    gateway::get_json(&format!("/persona/portrait/{trimmed}"))
}
