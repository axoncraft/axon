//! 输入区附件的桌面端 IPC 壳：本机文件选择器留在本模块，其余逻辑委派给 `axon-client-core`。

pub use axon_client_core::conversation::attachment::{
    ATTACHMENT_SCHEME, MediaChunk, MediaChunkError, RangeSpec, StagedAttachment, adopt,
    is_trusted_protocol_origin, media_mime_for_path, parse_range, path_from_scheme_uri,
    percent_decode, read_media_chunk, read_preview, read_preview_data_url, read_preview_range,
    resolve_media, safe_name,
};

/// 落地一个粘贴或上传的附件（切片入参版本，供调试桥调用）。
///
/// # Errors
///
/// 解码失败、超过上限或网关上传失败时返回错误消息。
pub fn stage(name: &str, data_base64: &str) -> Result<StagedAttachment, String> {
    axon_client_core::conversation::attachment::attachment_stage(
        name.to_owned(),
        data_base64.to_owned(),
    )
}

/// Tauri IPC 命令：把图片附件读成数据地址。
///
/// # Errors
///
/// 文件不可读或经网关拉取失败时返回错误消息。
#[tauri::command(async)]
pub fn attachment_preview(path: String) -> Result<String, String> {
    axon_client_core::conversation::attachment::attachment_preview(path)
}

/// Tauri IPC 命令：云档案下的媒体播放地址；本机档案返回 `None`。
///
/// # Errors
///
/// 路径无法映射成网关内容路由，或云档案缺少凭据。
#[tauri::command(async)]
pub fn attachment_media_url(path: String) -> Result<Option<String>, String> {
    axon_client_core::conversation::attachment::attachment_media_url(path)
}

/// Tauri IPC 命令：落地一个粘贴进来的附件。
///
/// # Errors
///
/// 解码失败、超过上限或网关上传失败时返回错误消息。
#[tauri::command(async)]
pub fn attachment_stage(name: String, data_base64: String) -> Result<StagedAttachment, String> {
    axon_client_core::conversation::attachment::attachment_stage(name, data_base64)
}

/// Tauri IPC 命令：选择本地文件并直接落地为附件。
///
/// # Errors
///
/// 打开文件对话框失败、文件不可读或上传网关失败时返回错误消息。
#[tauri::command(async)]
pub fn attachment_pick() -> Result<Vec<StagedAttachment>, String> {
    let selected = crate::process::pick_files(None)?;
    selected
        .into_iter()
        .map(|path| adopt(&path))
        .collect::<Result<Vec<_>, _>>()
}
