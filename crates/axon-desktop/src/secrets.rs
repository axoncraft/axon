//! 密钥的可视化管理：桌面端 IPC 转发层。

/// Tauri IPC 命令：查询某个环境变量是否已经配置密钥。
///
/// # Errors
///
/// 变量名不合法、网关不可达、凭据不匹配或后台服务版本过旧。
#[tauri::command(async)]
pub fn secret_status_of(key: String) -> Result<bool, String> {
    axon_client_core::secrets::secret_status_of(key)
}

/// Tauri IPC 命令：写入或更新一个密钥。
///
/// # Errors
///
/// 变量名不合法、密钥为空、网关不可达、凭据不匹配或后台服务版本过旧。
#[tauri::command(async)]
pub fn secret_set(key: String, value: String) -> Result<(), String> {
    axon_client_core::secrets::secret_set(key, value)?;
    crate::location::invalidate_status_cache();
    Ok(())
}

/// Tauri IPC 命令：清除一个密钥。
///
/// # Errors
///
/// 变量名不合法、网关不可达、凭据不匹配或后台服务版本过旧。
#[tauri::command(async)]
pub fn secret_clear(key: String) -> Result<(), String> {
    axon_client_core::secrets::secret_clear(key)?;
    crate::location::invalidate_status_cache();
    Ok(())
}
