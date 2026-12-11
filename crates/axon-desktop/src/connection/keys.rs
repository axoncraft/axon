//! 密钥管理卡片的数据面：经 `axon-client-core` 转发的桌面端 IPC 壳。

pub use axon_client_core::connection::keys::{
    CreatePairingInput, IssuedKeyView, KeyView, PairingSessionView, TunnelPairingView,
    TunnelStatusView,
};

/// 列出全部未吊销的 Key。
///
/// # Errors
///
/// 网关不可达、非 2xx 回执（403 归为「需要超管凭据」），或回执形状不符合契约。
#[tauri::command]
pub fn connection_keys_list() -> Result<Vec<KeyView>, String> {
    axon_client_core::connection::keys::connection_keys_list()
}

/// 签发一把新 Key：明文只在回执里出现一次。
///
/// # Errors
///
/// 标签为空白、网关不可达、非 2xx 回执（403 归为「需要超管凭据」），或回执形状不符。
#[tauri::command]
pub fn connection_keys_create(label: String) -> Result<IssuedKeyView, String> {
    axon_client_core::connection::keys::connection_keys_create(label)
}

/// 原地修改一把 Key 的用途标签：身份、指纹与鉴权摘要原样保留。
///
/// # Errors
///
/// 标识为空或含非法字符、标签为空白、网关不可达、非 2xx 回执（403 归为「需要超管
/// 凭据」），或回执没有确认改名。
#[tauri::command]
pub fn connection_keys_rename(id: String, label: String) -> Result<(), String> {
    axon_client_core::connection::keys::connection_keys_rename(id, label)
}

/// 吊销一把 Key：对下一次鉴权立即生效。
///
/// # Errors
///
/// 标识为空或含非法字符、网关不可达、非 2xx 回执（403 归为「需要超管凭据」），
/// 或回执没有确认吊销。
#[tauri::command]
pub fn connection_keys_revoke(id: String) -> Result<(), String> {
    axon_client_core::connection::keys::connection_keys_revoke(id)
}

/// 生成一次性移动端扫码配对会话。
///
/// # Errors
///
/// 网关不可达、非超管凭据或配对服务未就绪时返回中文原因。
#[tauri::command]
pub fn connection_keys_create_pair(
    input: Option<CreatePairingInput>,
) -> Result<PairingSessionView, String> {
    axon_client_core::connection::keys::create_pairing_session(input.unwrap_or_default())
}

/// 读取当前连接后端的零配置内网穿透运行态。
///
/// # Errors
///
/// 网关不可达、鉴权失败或回执格式不合法时返回中文原因。
#[tauri::command]
pub fn connection_tunnel_status() -> Result<TunnelStatusView, String> {
    axon_client_core::connection::keys::connection_tunnel_status()
}
