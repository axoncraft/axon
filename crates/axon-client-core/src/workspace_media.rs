//! 云档案媒体：网关 Range 地址、分块拉取与本地代理目标。
//!
//! 直连档案的播放器可以直接向 `/api/v1/media` 发 Range；隧道档案没有可直连的
//! HTTP 地址，改由本机回环代理解析 Range 后逐块调用 `/api/v1/media/chunk`。

use super::workspace_files_gateway::{
    FileSource, failure_message, file_source, get, parse_reply, preview_target, query_string,
};

/// 媒体分块回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaChunk {
    /// 本次分块在文件中的起始偏移。
    pub offset: u64,
    /// 请求的分块长度（服务端可能按上限截断）。
    pub length: usize,
    /// 文件总字节数。
    pub total_bytes: u64,
    /// 由扩展名判定的 MIME 类型。
    pub mime: String,
    /// 是否已到文件末尾。
    pub eof: bool,
    /// 本块原始字节。
    pub data: Vec<u8>,
}

/// 云档案下媒体播放地址：拼出带查询串凭据的 `/api/v1/media` URL。
///
/// 本机档案返回 `None`，由桌面端自定义协议接管；云档案直连返回完整 URL，
/// 移动端 `<video>` 直接按 Range 拉取，不再把整段字节读进 JS 堆。隧道档案
/// 同样返回 `None`，由移动端本地回环代理接管。
///
/// # Errors
///
/// 路径无法映射成内容路由的入参，或云档案缺少网关凭据。
pub fn attachment_media_url(path: &str) -> Result<Option<String>, String> {
    if file_source(crate::connection::active_is_cloud()) == FileSource::Local {
        return Ok(None);
    }
    let (root, name) = preview_target(path)?;
    let token = crate::connection::endpoint::api_token()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "云档案缺少网关凭据，无法生成媒体地址".to_string())?;
    let base = crate::connection::runtime().endpoints().http_base;
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        // 隧道端点只有 Noise/WS 通道，`<video>` 拿不到可直连的 HTTP 基地址。
        return Ok(None);
    }
    let query =
        query_string(&[("root", &root), ("path", &name), ("token", &token)]).unwrap_or_default();
    Ok(Some(format!(
        "{}/api/v1/media?{query}",
        base.trim_end_matches('/')
    )))
}

/// 经网关读取一段媒体字节；直连与隧道共用同一条 JSON 分块通道。
///
/// # Errors
///
/// 网关不可达、凭据不匹配、目标不是可播放媒体、偏移越界或回执不是合法 base64。
pub fn fetch_media_chunk(
    root: &str,
    name: &str,
    offset: u64,
    limit: usize,
) -> Result<MediaChunk, String> {
    let offset_text = offset.to_string();
    let limit_text = limit.to_string();
    let (status, body) = get(
        "/api/v1/media/chunk",
        &[
            ("root", root),
            ("path", name),
            ("offset", &offset_text),
            ("limit", &limit_text),
        ],
    )?;
    if !(200..300).contains(&status) {
        return Err(failure_message(status, &body));
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ChunkReply {
        offset: u64,
        length: usize,
        total_bytes: u64,
        mime: String,
        eof: bool,
        data_base64: String,
    }
    let reply: ChunkReply = crate::config_gateway::decode(parse_reply(&body)?)?;
    use base64::Engine as _;
    let data = base64::engine::general_purpose::STANDARD
        .decode(reply.data_base64.trim())
        .map_err(|error| format!("媒体分块不是合法的 base64：{error}"))?;
    Ok(MediaChunk {
        offset: reply.offset,
        length: reply.length,
        total_bytes: reply.total_bytes,
        mime: reply.mime,
        eof: reply.eof,
        data,
    })
}

/// 把媒体绝对路径拆成 `(父目录, 文件名)`，供本地回环代理拼查询串。
///
/// # Errors
///
/// 路径不是绝对路径、缺少父目录或文件名，或含上级跳转段。
pub fn media_target(path: &str) -> Result<(String, String), String> {
    preview_target(path)
}
