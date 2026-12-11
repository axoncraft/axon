//! 密钥管理卡片的数据面：经网关 `/api/v1/keys` 列出、签发、改名与吊销 Gateway 多 Key。
//!
//! 三条边界：
//!
//! 1. **身份由网关判**。管理面只接受超管凭据，普通 Key 一律 403；桌面端不自己判断
//!    「当前档案是不是超管」，只按回执分档给文案（403 是权限问题，401 是凭据问题）。
//! 2. **明文只在签发回执里**。列表回执只有标签、两个时间与指纹前 6 位，本模块不回传、
//!    也不缓存明文；签发回执照原样交给界面，显示一次即丢。
//! 3. **不落后端一份模型**。字段名与网关逐字对齐（`createdAtMs` / `lastUsedAtMs`），
//!    这里只做反序列化与错误分档，不重新命名。

use std::fmt::Write as _;

use qrcode::{Color, QrCode};
use serde::{Deserialize, Serialize};

use crate::gateway;

/// 管理面路径；网关客户端负责补 `/api/v1` 前缀。
const KEYS_PATH: &str = "/keys";
/// 403 的中文说明。
///
/// 普通 Key 的凭据本身有效，缺的是权限级别，因此不能沿用网关那套「凭据缺失或不匹配」
/// 的说法：那句话会让人去改凭据，而真正要做的是换成全局 token。
const FORBIDDEN_MESSAGE: &str = "需要超管凭据：密钥管理只接受全局 token，当前档案用的是普通 Key";
/// 单 Key 操作命中 404 `key_not_found` 时的中文说明。
///
/// 这里必须排在网关的通用 404 之前：通用分支把 404 解释成「后台不含该路由、版本过旧」，
/// 而改名与吊销的 404 是「这把 Key 已经不在了」，照那句提示去升级后台只会白费力气。
const KEY_NOT_FOUND_MESSAGE: &str = "Key 不存在或已吊销：列表只显示未吊销的 Key，请刷新后重试";

/// 一把 Key 的展示形态；不含明文与摘要。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KeyView {
    /// Key 标识。
    pub id: String,
    /// Key 标签。
    pub label: String,
    /// 创建时间（毫秒）。
    pub created_at_ms: u64,
    /// 最后一次用于鉴权的时间（毫秒）；从未使用为 `None`。
    pub last_used_at_ms: Option<u64>,
    /// 指纹前 6 位十六进制字符。
    pub fingerprint: String,
    /// 客户端信息；CLI 签发或客户端未上报时为 `None`。
    #[serde(default)]
    pub client: Option<KeyClientView>,
    /// 配对签发时记录的设备小标签；未上报或 CLI 签发时为 `None`。
    #[serde(default)]
    pub device_tag: Option<String>,
    /// 配对签发时记录的硬件型号；未上报或 CLI 签发时为 `None`。
    #[serde(default)]
    pub device_model: Option<String>,
}

/// 配对签发时客户端上报的设备信息；三个字段都可能缺省。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KeyClientView {
    /// 平台标识（`android` / `ios` / 桌面平台）。
    #[serde(default)]
    pub platform: Option<String>,
    /// 系统版本号。
    #[serde(default)]
    pub os_version: Option<String>,
    /// App 版本号。
    #[serde(default)]
    pub app_version: Option<String>,
}

/// 签发回执：明文只在这一份回执里出现一次。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IssuedKeyView {
    /// Key 标识。
    pub id: String,
    /// Key 标签。
    pub label: String,
    /// 明文；离开这份回执后无法再查看。
    pub plaintext: String,
    /// 创建时间（毫秒）。
    pub created_at_ms: u64,
}

/// 列表载荷。
#[derive(Debug, Deserialize)]
struct KeyListPayload {
    /// Key 清单。
    keys: Vec<KeyView>,
}

/// 列出全部未吊销的 Key。
///
/// # Errors
///
/// 网关不可达、非 2xx 回执（403 归为「需要超管凭据」），或回执形状不符合契约。
pub fn connection_keys_list() -> Result<Vec<KeyView>, String> {
    let (status, body) = gateway::get_raw(KEYS_PATH)?;
    let value = decode(status, &body)?;
    serde_json::from_value::<KeyListPayload>(value)
        .map(|payload| payload.keys)
        .map_err(|error| format!("密钥列表格式无法识别：{error}"))
}

/// 签发一把新 Key：明文只在回执里出现一次。
///
/// # Errors
///
/// 标签为空白、网关不可达、非 2xx 回执（403 归为「需要超管凭据」），或回执形状不符。
pub fn connection_keys_create(label: String) -> Result<IssuedKeyView, String> {
    let label = label.trim();
    if label.is_empty() {
        return Err("请填写 Key 的用途标签：标签用于在审计里认出这把 Key".to_owned());
    }
    let (status, body) = gateway::post_raw(KEYS_PATH, &serde_json::json!({ "label": label }))?;
    let value = decode(status, &body)?;
    serde_json::from_value(value).map_err(|error| format!("签发回执格式无法识别：{error}"))
}

/// 一次性扫码配对会话生成参数。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CreatePairingInput {
    /// 预期的设备 Key 标签前缀。
    #[serde(default)]
    pub label: Option<String>,
    /// 过期时长（秒，30..=900）。
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    /// 显式候选端点列表。
    #[serde(default)]
    pub endpoints: Vec<String>,
    /// 展示用的主机名。
    #[serde(default)]
    pub host_name: Option<String>,
}

/// 配对二维码内附带的零配置穿透接入信息（只含公钥/指纹与中继地址）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TunnelPairingView {
    /// 可用 Relay WebSocket 地址列表。
    pub relay_urls: Vec<String>,
    /// 宿主机稳定节点标识。
    pub node_id: String,
    /// 宿主机静态 X25519 公钥（标准 Base64）。
    pub host_public_key: String,
    /// 公钥完整 SHA-256 指纹（`sha256:...`）。
    pub fingerprint: String,
}

/// Daemon 零配置内网穿透当前运行态快照（对应 `GET /api/v1/tunnel/status`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStatusView {
    /// 是否开启 `remote.tunnel.enabled`。
    pub enabled: bool,
    /// 当前运行态阶段（`disabled` / `connecting` / `connected` / `degraded`）。
    pub state: String,
    /// 本机节点 ID。
    pub node_id: Option<String>,
    /// 本机静态 X25519 公钥。
    pub public_key: Option<String>,
    /// 本机静态公钥完整指纹。
    pub fingerprint: Option<String>,
    /// 短指纹（前 16 位十六进制）。
    pub short_fingerprint: Option<String>,
    /// 已配置 Relay WebSocket 地址列表。
    #[serde(default)]
    pub relay_urls: Vec<String>,
    /// 当前活跃连接的 Relay 地址。
    pub active_relay_url: Option<String>,
    /// 是否启用了并行 UDP P2P 打洞。
    pub p2p_enabled: bool,
    /// 当前在线的加密客户端隧道会话数。
    pub active_sessions: usize,
    /// 当前已升级为 UDP P2P 直连的会话数。
    pub p2p_sessions: usize,
    /// 最近一次错误说明。
    pub last_error: Option<String>,
}

/// 生成的一次性扫码配对回执。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PairingSessionView {
    /// 配对标识。
    pub pair_id: String,
    /// 一次性配对 Token。
    pub pair_token: String,
    /// 过期时间戳（Unix 毫秒）。
    pub expires_at_ms: u64,
    /// 候选端点列表。
    pub endpoints: Vec<String>,
    /// 二维码载荷 URI。
    pub qr_uri: String,
    /// 当启用零配置内网穿透时附带的穿透配置。
    #[serde(default)]
    pub tunnel: Option<TunnelPairingView>,
    /// 二维码 SVG `viewBox` 边长（模块数，含 2 格静区）。
    #[serde(default)]
    pub qr_width: u32,
    /// 二维码 SVG `<path>` 的 `d` 矢量路径数据。
    #[serde(default)]
    pub qr_path: String,
}

/// 把任意文本编码为含 2 格静区的单路径 SVG 矢量数据，返回 `(viewBox边长, pathData)`。
#[must_use]
pub fn render_qr_svg_path(content: &str) -> (u32, String) {
    let Ok(code) = QrCode::new(content.as_bytes()) else {
        return (0, String::new());
    };
    let quiet = 2usize;
    let side = code.width();
    let colors = code.to_colors();
    let mut path = String::with_capacity(side * side * 8);
    for (idx, color) in colors.iter().enumerate() {
        if *color == Color::Dark {
            let x = (idx % side) + quiet;
            let y = (idx / side) + quiet;
            let _ = write!(path, "M{x} {y}h1v1h-1z");
        }
    }
    let total = u32::try_from(side + quiet * 2).unwrap_or(0);
    (total, path)
}

/// 读取当前 Daemon 零配置内网穿透运行态。
///
/// # Errors
///
/// 网关不可达、鉴权失败或回执格式不合法时返回中文原因。
pub fn connection_tunnel_status() -> Result<TunnelStatusView, String> {
    let (status, body) = gateway::get_raw("/tunnel/status")?;
    let value = decode(status, &body)?;
    serde_json::from_value(value).map_err(|error| format!("穿透状态格式无法识别：{error}"))
}

/// 超管生成一次性移动端扫码配对码。
///
/// # Errors
///
/// 网关不可达、非超管凭据（403）或回执格式不合法时返回中文原因。
pub fn create_pairing_session(input: CreatePairingInput) -> Result<PairingSessionView, String> {
    let mut body = serde_json::Map::new();
    if let Some(label) = input
        .label
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        body.insert("label".to_owned(), serde_json::Value::String(label));
    }
    if let Some(ttl) = input.ttl_secs {
        body.insert("ttlSecs".to_owned(), serde_json::Value::from(ttl));
    }
    if !input.endpoints.is_empty() {
        body.insert(
            "endpoints".to_owned(),
            serde_json::Value::from(input.endpoints),
        );
    }
    if let Some(host_name) = input
        .host_name
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        body.insert("hostName".to_owned(), serde_json::Value::String(host_name));
    }
    let (status, raw) = gateway::post_raw(
        &format!("{KEYS_PATH}/pair"),
        &serde_json::Value::Object(body),
    )?;
    let value = decode(status, &raw)?;
    let mut parsed: PairingSessionView =
        serde_json::from_value(value).map_err(|error| format!("配对回执格式无法识别：{error}"))?;
    let (qr_width, qr_path) = render_qr_svg_path(&parsed.qr_uri);
    parsed.qr_width = qr_width;
    parsed.qr_path = qr_path;
    Ok(parsed)
}

/// 修改一把 Key 的用途标签：只改 `label`，身份与鉴权摘要原样保留。
///
/// 改名是在用设备无需重新配对的唯一途径：`id`、指纹、创建时间与鉴权摘要都不动，
/// 因此这里既不走「吊销重建」，也不把标签拼进任何鉴权载荷。
///
/// # Errors
///
/// 标识为空或含非法字符、标签为空白、网关不可达、非 2xx 回执（403 归为「需要超管
/// 凭据」），或回执没有确认改名。
pub fn connection_keys_rename(id: String, label: String) -> Result<(), String> {
    let id = normalize_key_id(&id)?;
    let label = label.trim();
    if label.is_empty() {
        return Err("请填写新的用途标签：标签用于在审计里认出这把 Key".to_owned());
    }
    let (status, body) = gateway::patch_raw(
        &format!("{KEYS_PATH}/{id}"),
        &serde_json::json!({ "label": label }),
    )?;
    let value = decode(status, &body)?;
    confirm_flag(&value, "renamed", "网关未确认改名结果")
}

/// 吊销一把 Key：对下一次鉴权立即生效。
///
/// # Errors
///
/// 标识为空或含非法字符、网关不可达、非 2xx 回执（403 归为「需要超管凭据」），
/// 或回执没有确认吊销。
pub fn connection_keys_revoke(id: String) -> Result<(), String> {
    let id = normalize_key_id(&id)?;
    let (status, body) = gateway::delete_raw(&format!("{KEYS_PATH}/{id}"))?;
    let value = decode(status, &body)?;
    confirm_flag(&value, "revoked", "网关未确认吊销结果")
}

/// 归一化并校验路径参数里的 Key 标识。
///
/// 路径参数只放行最保守的字符集：标识由后端生成，形如 UUID，只含字母、数字与连字符。
/// 放行其它字符等于让调用方往路径里塞 `..`、斜杠或查询串。
fn normalize_key_id(id: &str) -> Result<&str, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("Key 标识不能为空".to_owned());
    }
    if !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-') {
        return Err(format!("Key 标识非法：{id}"));
    }
    Ok(id)
}

/// 只认网关回执里明确为 `true` 的确认位；缺字段、类型不符与 `false` 同档视为未确认。
fn confirm_flag(value: &serde_json::Value, flag: &str, message: &str) -> Result<(), String> {
    match value.get(flag).and_then(serde_json::Value::as_bool) {
        Some(true) => Ok(()),
        _ => Err(message.to_owned()),
    }
}

/// 按状态码分档解码：403 单独归为权限问题，其余交给网关的统一口径。
fn decode(status: u16, body: &str) -> Result<serde_json::Value, String> {
    if status == 403 {
        return Err(FORBIDDEN_MESSAGE.to_owned());
    }
    if status == 404 && is_key_not_found(body) {
        return Err(KEY_NOT_FOUND_MESSAGE.to_owned());
    }
    gateway::decode_json(status, body)
}

/// 回执是否是单 Key 操作的 `key_not_found`。
fn is_key_not_found(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(serde_json::Value::as_str)
                .map(|code| code == "key_not_found")
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{FORBIDDEN_MESSAGE, KEY_NOT_FOUND_MESSAGE, confirm_flag, decode, normalize_key_id};

    #[test]
    fn forbidden_is_reported_as_missing_super_admin_not_as_a_bad_credential() {
        let message = decode(403, r#"{"error":"forbidden"}"#).expect_err("403 必须失败");
        assert_eq!(message, FORBIDDEN_MESSAGE);
        assert!(message.contains("超管"), "{message}");
    }

    #[test]
    fn unauthorized_keeps_the_credential_advice() {
        // 401 是凭据真的不对（过期、写错），与 403 的修复动作不同，不能并成一句话。
        let message = decode(401, r#"{"error":"unauthorized"}"#).expect_err("401 必须失败");
        assert!(message.contains("凭据"), "{message}");
        assert!(!message.contains("超管"), "{message}");
    }

    #[test]
    fn missing_key_is_not_reported_as_an_old_gateway() {
        let message = decode(404, r#"{"error":"key_not_found"}"#).expect_err("404 必须失败");
        assert_eq!(message, KEY_NOT_FOUND_MESSAGE);
        assert!(message.contains("不存在或已吊销"), "{message}");
        assert!(!message.contains("版本"), "{message}");
    }

    #[test]
    fn key_id_validation_trims_and_rejects_path_injection() {
        assert_eq!(
            normalize_key_id("  0f8c2a7e-1b34-4c55-9d06-2a7e1b34c556  ").expect("合法标识"),
            "0f8c2a7e-1b34-4c55-9d06-2a7e1b34c556"
        );
        for invalid in ["", "   ", "../keys", "abc?x=1", "abc/def", "abc def"] {
            assert!(
                normalize_key_id(invalid).is_err(),
                "非法标识必须拒绝：{invalid:?}"
            );
        }
    }

    #[test]
    fn rename_and_revoke_require_an_explicit_true_flag() {
        assert!(confirm_flag(&json!({ "renamed": true }), "renamed", "未确认").is_ok());
        for value in [
            json!({}),
            json!({ "renamed": false }),
            json!({ "renamed": "true" }),
        ] {
            assert_eq!(
                confirm_flag(&value, "renamed", "未确认"),
                Err("未确认".to_owned()),
                "只有布尔 true 才算确认：{value}"
            );
        }
    }

    #[test]
    fn key_list_payload_keeps_device_fields_from_gateway_summary() {
        // 网关列表投影带 deviceTag/deviceModel：客户端模型必须原样保留，界面才有字段可渲染。
        let payload: super::KeyListPayload = serde_json::from_str(
            r#"{"keys":[{"id":"k1","label":"平板","createdAtMs":1,"lastUsedAtMs":null,
                "fingerprint":"abc123","client":null,"deviceTag":"phone-pgt-an00",
                "deviceModel":"PGT-AN00"}]}"#,
        )
        .expect("列表载荷可反序列化");
        let key = payload.keys.into_iter().next().expect("一条记录");
        assert_eq!(key.device_tag.as_deref(), Some("phone-pgt-an00"));
        assert_eq!(key.device_model.as_deref(), Some("PGT-AN00"));

        // 旧版网关不带这两个键时按未上报处理，不影响列表解析。
        let legacy: super::KeyListPayload = serde_json::from_str(
            r#"{"keys":[{"id":"k2","label":"旧版","createdAtMs":1,"lastUsedAtMs":null,
                "fingerprint":"def456","client":null}]}"#,
        )
        .expect("旧版载荷可反序列化");
        let key = legacy.keys.into_iter().next().expect("一条记录");
        assert_eq!(key.device_tag, None);
        assert_eq!(key.device_model, None);
    }

    #[test]
    fn render_qr_svg_path_emits_valid_vector_modules() {
        let (width, path) = super::render_qr_svg_path("axon://pair/v1?payload=test");
        assert!(width >= 25, "width={width}");
        assert!(path.starts_with('M'), "{path}");
        assert!(path.contains("h1v1h-1z"), "{path}");
    }
}
