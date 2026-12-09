//! 基础配置权威 IPC 命令与数据模型：转发至 `axon-client-core`。

use std::collections::HashMap;

pub use axon_client_core::config::{
    ConfigKeySpecDto, ConfigReadResponse, ConfigValidateResponse, ConfigWriteResponse, ModelDto,
    ProviderDto, VoiceAudioPayload, execute_apply_values_at, execute_config_read_at,
    execute_config_validate, execute_config_write_at, execute_reset_key_at,
    execute_validate_values_at, synthesize,
};

/// Tauri IPC 命令：读取基础配置。
///
/// # Errors
///
/// 网关不可达、凭据不匹配或后台服务版本过旧（缺该路由）。
#[tauri::command(async)]
pub fn config_read() -> Result<ConfigReadResponse, String> {
    axon_client_core::config::config_read()
}

/// Tauri IPC 命令：校验配置（纯内存，不落盘）。
#[tauri::command(async)]
pub fn config_validate(toml_content: String) -> ConfigValidateResponse {
    axon_client_core::config::config_validate(toml_content)
}

/// Tauri IPC 命令：校验并写入配置（文本模式）。
///
/// # Errors
///
/// 配置校验未通过（后台拒绝落盘）、网关不可达或后台服务版本过旧。
#[tauri::command(async)]
pub fn config_write(toml_content: String) -> Result<ConfigWriteResponse, String> {
    let result = axon_client_core::config::config_write(toml_content)?;
    crate::location::invalidate_status_cache();
    Ok(result)
}

/// Tauri IPC 命令：批量应用配置键值并落盘（按值模式）。
///
/// # Errors
///
/// 某个键的取值不合法、网关不可达或后台服务版本过旧。
#[tauri::command(async)]
pub fn config_apply_values(values: HashMap<String, String>) -> Result<ConfigWriteResponse, String> {
    let result = axon_client_core::config::config_apply_values(values)?;
    crate::location::invalidate_status_cache();
    Ok(result)
}

/// Tauri IPC 命令：把单个配置项恢复为内置默认值。
///
/// # Errors
///
/// 未知配置键、网关不可达或后台服务版本过旧。
#[tauri::command(async)]
pub fn config_reset_key(key: String) -> Result<ConfigWriteResponse, String> {
    let result = axon_client_core::config::config_reset_key(key)?;
    crate::location::invalidate_status_cache();
    Ok(result)
}

/// Tauri IPC 命令：对一批待应用变更做纯内存试算校验，不落盘。
#[tauri::command(async)]
pub fn config_validate_values(values: HashMap<String, String>) -> ConfigValidateResponse {
    axon_client_core::config::config_validate_values(values)
}

/// 合成一段朗读音频，由 Rust 侧带网关凭据发起请求。
///
/// # Errors
///
/// 参数为空、网关不可达、语音提供方未就绪或合成失败。
#[tauri::command]
pub async fn voice_tts(text: String) -> Result<VoiceAudioPayload, String> {
    tauri::async_runtime::spawn_blocking(move || axon_client_core::config::synthesize(text))
        .await
        .map_err(|error| format!("朗读任务失败：{error}"))?
}

/// 语音提供方状态：唤醒语音之前先确认语音是否就绪。
///
/// # Errors
///
/// 网关不可达或鉴权失败。
#[tauri::command(async)]
pub fn voice_runtime_status() -> Result<serde_json::Value, String> {
    axon_client_core::config::voice_runtime_status()
}
