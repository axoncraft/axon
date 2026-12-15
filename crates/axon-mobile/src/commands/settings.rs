//! 移动端对齐桌面端的全局设置 IPC 转发层（经网关访问远端配置、模型、语音、定价与文档）。

use std::collections::HashMap;

use axon_client_core::catalog::{ModelInput, ProviderInput};
use axon_client_core::config::{ConfigValidateResponse, ConfigWriteResponse};
use axon_client_core::connection::keys::{IssuedKeyView, KeyView};
use axon_client_core::discovery::DiscoverModelsResponse;
use axon_client_core::documents::{DocumentTextDto, McpServerDto, McpServerInput};
use axon_client_core::voice_config::{VoiceChannelInput, VoiceConfigDto, VoiceModelInput};
use serde_json::{Value, json};

use crate::android_tls;

/// 校验完整 TOML 配置文本。
#[tauri::command(async)]
pub fn config_validate(toml_content: String) -> ConfigValidateResponse {
    android_tls::wait_ready();
    axon_client_core::config::config_validate(toml_content)
}

/// 写入完整 TOML 配置文本。
///
/// # Errors
///
/// 配置校验未通过或网关不可达时返回错误。
#[tauri::command(async)]
pub fn config_write(toml_content: String) -> Result<ConfigWriteResponse, String> {
    android_tls::wait_ready();
    let res = axon_client_core::config::config_write(toml_content)?;
    crate::commands::location::invalidate_status_cache();
    crate::background_push::sync_android_policy("config_changed");
    Ok(res)
}

/// 批量应用扁平配置键值并落盘。
///
/// # Errors
///
/// 某键取值不合法或网关不可达时返回错误。
#[tauri::command(async)]
pub fn config_apply_values(values: HashMap<String, String>) -> Result<ConfigWriteResponse, String> {
    android_tls::wait_ready();
    let res = axon_client_core::config::config_apply_values(values)?;
    crate::commands::location::invalidate_status_cache();
    crate::background_push::sync_android_policy("config_changed");
    Ok(res)
}

/// 把单个配置键恢复为内置默认值。
///
/// # Errors
///
/// 未知配置键或网关不可达时返回错误。
#[tauri::command(async)]
pub fn config_reset_key(key: String) -> Result<ConfigWriteResponse, String> {
    android_tls::wait_ready();
    let res = axon_client_core::config::config_reset_key(key)?;
    crate::commands::location::invalidate_status_cache();
    crate::background_push::sync_android_policy("config_changed");
    Ok(res)
}

/// 纯内存试算校验一批待应用配置键值。
#[tauri::command(async)]
pub fn config_validate_values(values: HashMap<String, String>) -> ConfigValidateResponse {
    android_tls::wait_ready();
    axon_client_core::config::config_validate_values(values)
}

/// 保存或更新一个模型供应商档案及其名下模型清单。
///
/// # Errors
///
/// 入参不合法或网关写入失败时返回错误。
#[tauri::command(async)]
pub fn provider_profile_upsert(
    input: ProviderInput,
    models: Vec<ModelInput>,
    original_name: Option<String>,
) -> Result<ConfigWriteResponse, String> {
    android_tls::wait_ready();
    axon_client_core::catalog::provider_profile_upsert(input, models, original_name)
}

/// 删除指定模型供应商档案及其名下全部模型。
///
/// # Errors
///
/// 供应商不存在或网关写入失败时返回错误。
#[tauri::command(async)]
pub fn provider_profile_remove(name: String) -> Result<ConfigWriteResponse, String> {
    android_tls::wait_ready();
    axon_client_core::catalog::provider_profile_remove(name)
}

/// 探测供应商可用的上游模型清单。
///
/// # Errors
///
/// 上游不可达或未鉴权时返回错误。
#[tauri::command(async)]
pub fn discover_models(
    provider: Option<String>,
    base_url: Option<String>,
    protocol: Option<String>,
    api_key_env: Option<String>,
) -> Result<DiscoverModelsResponse, String> {
    android_tls::wait_ready();
    axon_client_core::discovery::discover_models(provider, base_url, protocol, api_key_env)
}

/// 列出全部模型定价规则。
///
/// # Errors
///
/// 网关不可达时返回错误。
#[tauri::command(async)]
pub fn pricing_rules() -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::pricing::pricing_rules()
}

/// 保存或更新一条模型定价规则。
///
/// # Errors
///
/// 规则不合法或网关写入失败时返回错误。
#[tauri::command(async)]
pub fn pricing_save_rule(payload: Value) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::pricing::pricing_save_rule(payload)
}

/// 读取每日自动费率同步状态。
///
/// # Errors
///
/// 网关不可达时返回错误。
#[tauri::command(async)]
pub fn pricing_auto_sync() -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::pricing::pricing_auto_sync()
}

/// 开关每日自动费率同步任务。
///
/// # Errors
///
/// 网关写入失败时返回错误。
#[tauri::command(async)]
pub fn pricing_set_auto_sync(enabled: bool) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::pricing::pricing_set_auto_sync(enabled)
}

/// 按 ID 删除一条模型定价规则。
///
/// # Errors
///
/// 网关写入失败时返回错误。
#[tauri::command(async)]
pub fn pricing_delete_rule(rule_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::pricing::pricing_delete_rule(rule_id)
}

/// 立即从 models.dev 同步费率。
///
/// # Errors
///
/// 上游同步失败或网关不可达时返回错误。
#[tauri::command(async)]
pub fn pricing_sync() -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::pricing::pricing_sync()
}

/// 按当前规则重算历史成本。
///
/// # Errors
///
/// 网关重算失败时返回错误。
#[tauri::command(async)]
pub fn pricing_recalculate() -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::pricing::pricing_recalculate()
}

/// 读取脱敏后的整段 `[voice]` 配置。
///
/// # Errors
///
/// 网关不可达时返回错误。
#[tauri::command(async)]
pub fn voice_config_read() -> Result<VoiceConfigDto, String> {
    android_tls::wait_ready();
    axon_client_core::voice_config::voice_config_read()
}

/// 整段写入 `[voice]` 配置。
///
/// # Errors
///
/// 配置不合法或网关写入失败时返回错误。
#[tauri::command(async)]
pub fn voice_config_apply(input: VoiceConfigDto) -> Result<ConfigWriteResponse, String> {
    android_tls::wait_ready();
    axon_client_core::voice_config::voice_config_apply(input)
}

/// 保存或更新语音供应商档案与名下语音模型。
///
/// # Errors
///
/// 入参不合法或网关写入失败时返回错误。
#[tauri::command(async)]
pub fn voice_channel_profile_upsert(
    input: VoiceChannelInput,
    models: Vec<VoiceModelInput>,
    original_name: Option<String>,
) -> Result<ConfigWriteResponse, String> {
    android_tls::wait_ready();
    axon_client_core::voice_config::voice_channel_profile_upsert(input, models, original_name)
}

/// 删除语音供应商及其名下模型。
///
/// # Errors
///
/// 渠道不存在或网关写入失败时返回错误。
#[tauri::command(async)]
pub fn voice_channel_profile_remove(name: String) -> Result<ConfigWriteResponse, String> {
    android_tls::wait_ready();
    axon_client_core::voice_config::voice_channel_profile_remove(name)
}

/// 查询远端环境变量密钥是否已设置。
///
/// # Errors
///
/// 变量名不合法或网关不可达时返回错误。
#[tauri::command(async)]
pub fn secret_status_of(key: String) -> Result<bool, String> {
    android_tls::wait_ready();
    axon_client_core::secrets::secret_status_of(key)
}

/// 写入或更新远端环境变量密钥。
///
/// # Errors
///
/// 变量名或密钥不合法时返回错误。
#[tauri::command(async)]
pub fn secret_set(key: String, value: String) -> Result<(), String> {
    android_tls::wait_ready();
    axon_client_core::secrets::secret_set(key, value)?;
    crate::commands::location::invalidate_status_cache();
    Ok(())
}

/// 清除远端环境变量密钥。
///
/// # Errors
///
/// 变量名不合法或网关不可达时返回错误。
#[tauri::command(async)]
pub fn secret_clear(key: String) -> Result<(), String> {
    android_tls::wait_ready();
    axon_client_core::secrets::secret_clear(key)?;
    crate::commands::location::invalidate_status_cache();
    Ok(())
}

/// 列出远端已配置 MCP 服务器。
///
/// # Errors
///
/// 网关不可达时返回错误。
#[tauri::command(async)]
pub fn mcp_list() -> Result<Vec<McpServerDto>, String> {
    android_tls::wait_ready();
    axon_client_core::documents::mcp_list()
}

/// 新增或更新一台 MCP 服务器。
///
/// # Errors
///
/// 入参不合法或网关写入失败时返回错误。
#[tauri::command(async)]
pub fn mcp_upsert(input: McpServerInput, original_name: Option<String>) -> Result<(), String> {
    android_tls::wait_ready();
    axon_client_core::documents::mcp_upsert(input, original_name)
}

/// 移除一台 MCP 服务器。
///
/// # Errors
///
/// 服务器不存在或网关写入失败时返回错误。
#[tauri::command(async)]
pub fn mcp_remove(name: String) -> Result<(), String> {
    android_tls::wait_ready();
    axon_client_core::documents::mcp_remove(name)
}

/// 以完整 JSON 对象写入或更新一台 MCP 服务器。
///
/// # Errors
///
/// JSON 不合法或网关写入失败时返回错误。
#[tauri::command(async)]
pub fn mcp_upsert_raw(name: String, entry_json: String) -> Result<(), String> {
    android_tls::wait_ready();
    axon_client_core::documents::mcp_upsert_raw(name, entry_json)
}

/// 移除（删除）远端技能目录。
///
/// # Errors
///
/// 技能不存在或网关操作失败时返回错误。
#[tauri::command(async)]
pub fn skills_remove(id: String) -> Result<(), String> {
    android_tls::wait_ready();
    axon_client_core::documents::skills_remove(id)
}

/// 读取人设或行为准则文档（移动端走网关只读与写回）。
///
/// # Errors
///
/// 不支持的文档标识或网关不可达时返回错误。
#[tauri::command(async)]
pub fn document_read(id: String) -> Result<DocumentTextDto, String> {
    android_tls::wait_ready();
    axon_client_core::documents::document_read(id)
}

/// 写入人设或行为准则文档。
///
/// # Errors
///
/// 文档标识或正文不合法时返回错误。
#[tauri::command(async)]
pub fn document_write(id: String, content: String) -> Result<(), String> {
    android_tls::wait_ready();
    axon_client_core::documents::document_write(id, content)
}

/// 读取宿主人格状态摘要。
///
/// # Errors
///
/// 网关不可达时返回错误。
#[tauri::command(async)]
pub fn persona_summary() -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::persona::persona_summary()
}

/// 读取宿主形象资产。
///
/// # Errors
///
/// 网关不可达或尚无形象资产时返回错误。
#[tauri::command(async)]
pub fn persona_portrait() -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::persona::persona_portrait()
}

/// 列出网关人格目录下的可用图片文件名（`.png` / `.webp`）。
///
/// # Errors
///
/// 网关不可达或响应非法时返回错误。
#[tauri::command(async)]
pub fn persona_assets() -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::persona::persona_assets()
}

/// 按安全文件名读取人格目录下的指定形象资产（`.png` / `.webp`）。
///
/// # Errors
///
/// 文件名不合法、网关不可达或资产不存在时返回错误。
#[tauri::command(async)]
pub fn persona_portrait_file(file: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::persona::persona_portrait_file(&file)
}

/// 返回空本地文档目录（移动端不提供本地编辑器打开动作）。
#[tauri::command(async)]
pub fn document_catalog() -> Vec<Value> {
    Vec::new()
}

/// 返回移动端应用版本与发布渠道元信息。
#[tauri::command(async)]
pub fn system_info() -> Result<Value, String> {
    let repo_url = env!("CARGO_PKG_REPOSITORY");
    let trimmed_repo = repo_url.trim_end_matches('/');
    let repo_slug = trimmed_repo
        .split("://")
        .nth(1)
        .and_then(|rest| rest.strip_prefix("github.com/"))
        .unwrap_or(trimmed_repo);
    let (releases_url, issues_url) = if trimmed_repo.is_empty() {
        (String::new(), String::new())
    } else {
        (
            format!("{trimmed_repo}/releases"),
            format!("{trimmed_repo}/issues"),
        )
    };
    Ok(json!({
        "app_version": env!("CARGO_PKG_VERSION"),
        "daemon_installed": false,
        "daemon_running": true,
        "daemon_detail": "经远端网关连接",
        "daemon_state": "remote",
        "daemon_health": Value::Null,
        "daemon_health_error": "",
        "github": {
            "repo": repo_slug,
            "repository_url": repo_url,
            "releases_url": releases_url,
            "issues_url": issues_url,
            "license": env!("CARGO_PKG_LICENSE"),
        }
    }))
}

/// 列出远端网关已签发的设备密钥。
///
/// # Errors
///
/// 网关不可达、需要超管凭据或回执格式不合法时返回错误。
#[tauri::command(async)]
pub fn connection_keys_list() -> Result<Vec<KeyView>, String> {
    android_tls::wait_ready();
    axon_client_core::connection::keys::connection_keys_list()
}

/// 签发一把新的网关设备密钥（明文只在此回执中出现一次）。
///
/// # Errors
///
/// 标签为空、需要超管凭据或网关拒绝时返回错误。
#[tauri::command(async)]
pub fn connection_keys_create(label: String) -> Result<IssuedKeyView, String> {
    android_tls::wait_ready();
    axon_client_core::connection::keys::connection_keys_create(label)
}

/// 吊销一把已签发的网关设备密钥。
///
/// # Errors
///
/// 标识非法、需要超管凭据或网关不可达时返回错误。
#[tauri::command(async)]
pub fn connection_keys_revoke(id: String) -> Result<(), String> {
    android_tls::wait_ready();
    axon_client_core::connection::keys::connection_keys_revoke(id)
}
