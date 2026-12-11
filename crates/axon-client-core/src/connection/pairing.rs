//! 移动端/跨端二维码解析、一次性配对兑换与自动建档。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axon_tunnel_protocol::{TunnelPairingInfo, decode_public_key_b64, verify_fingerprint};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::endpoint::{self, CloudAddress};
use super::multi_probe::{dedup_normalized, probe_candidates_within};
use super::probe::{Deadline, ProbeFailure, classify_transport_failure};
use super::profile::{CredentialSource, EndpointSpec};
use super::runtime;
use super::secret_store::{self, PendingCredential, SecretStoreStatus};
use super::views::{self, ConnectionSnapshot};
use crate::transport::{
    GatewayTransport as _, TransportError, TunnelClientConfig, TunnelTransport,
};

/// 标准配对二维码 URI 前缀。
pub const PAIRING_URI_PREFIX: &str = "axon://pair/v1?payload=";
/// 默认配对兑换总预算。
const PAIRING_BUDGET: Duration = Duration::from_millis(6_000);
const PAIR_REDEEM_PATH: &str = "/gateway/v1/pair/redeem";
const PAIR_TOKEN_PREFIX: &str = "axon_pair_";

/// 解析后的二维码配对载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingQrPayload {
    /// 配对协议版本（当前固定为 1）。
    pub v: u32,
    /// 可选主机名称。
    #[serde(default)]
    pub name: Option<String>,
    /// 候选网关 HTTP 地址列表（如局域网 IP + 公网域名）。
    #[serde(default)]
    pub endpoints: Vec<String>,
    /// 一次性配对明文 Token。
    pub pair_token: String,
    /// 过期时间（Unix 毫秒）。
    pub expires_at_ms: u64,
    /// 可选的零配置内网穿透接入信息（Noise_IK 公钥/指纹与中继地址）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<TunnelPairingInfo>,
}

/// 兑换并探测后的连接结果（凭据被包装在 [`PendingCredential`] 内）。
pub struct RedeemedPairing {
    /// 建议使用的档案名称。
    pub profile_label: String,
    /// 实际连通并胜出的主 HTTP 根地址。
    pub http_base: String,
    /// 校正后的 WebSocket 根地址。
    pub ws_base: String,
    /// 规范化后的全部候选 HTTP 地址列表。
    pub candidate_http_bases: Vec<String>,
    /// 签发出的受限普通 Key 明文（自动清零封装）。
    pub credential: PendingCredential,
    /// 通过穿透渠道兑换并核验后需要落盘的穿透参数。
    pub tunnel: Option<TunnelPairingInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedeemKeyResponse {
    plaintext: String,
}

/// 解析配对二维码内容（支持 `axon://pair/v1?payload=...` 或原始 JSON）。
///
/// # Errors
///
/// 二维码格式无效、版本不支持、Token 前缀不合法、候选地址全部无效或已过期时返回中文原因。
pub fn parse_pairing_qr(raw: &str) -> Result<PairingQrPayload, String> {
    parse_pairing_qr_at(raw, unix_now_ms())
}

/// 按给定当前毫秒时间戳解析配对二维码载荷，便于精确验证过期边界。
///
/// # Errors
///
/// 格式、字段或过期时间校验失败时返回中文原因。
pub fn parse_pairing_qr_at(raw: &str, now_ms: u64) -> Result<PairingQrPayload, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("配对二维码内容为空".to_owned());
    }
    let json_text = if let Some(encoded) = trimmed.strip_prefix(PAIRING_URI_PREFIX) {
        let encoded_clean = encoded.split('&').next().unwrap_or(encoded).trim();
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded_clean)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(encoded_clean))
            .map_err(|_| "配对二维码编码格式无效".to_owned())?;
        String::from_utf8(bytes).map_err(|_| "配对二维码编码不是合法 UTF-8".to_owned())?
    } else if trimmed.starts_with('{') {
        trimmed.to_owned()
    } else {
        return Err("不支持的配对二维码格式，请扫描 Axon 提供的配对二维码".to_owned());
    };

    let payload: PairingQrPayload = serde_json::from_str(&json_text)
        .map_err(|error| format!("配对二维码内容无法解析：{error}"))?;
    if payload.v != 1 {
        return Err(format!("不支持的配对二维码版本：{}", payload.v));
    }
    if !payload.pair_token.trim().starts_with(PAIR_TOKEN_PREFIX) {
        return Err("配对二维码缺少合法的配对 Token".to_owned());
    }
    let valid_endpoints = dedup_normalized(&payload.endpoints);
    let validated_tunnel = match payload.tunnel {
        Some(tunnel) => Some(validate_tunnel_pairing_info(tunnel)?),
        None => None,
    };
    if valid_endpoints.is_empty() && validated_tunnel.is_none() {
        return Err("配对二维码缺少可用的网关候选地址或穿透配置".to_owned());
    }
    if payload.expires_at_ms <= now_ms {
        return Err("配对二维码已过期，请在主机端重新生成".to_owned());
    }
    Ok(PairingQrPayload {
        v: payload.v,
        name: payload
            .name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty()),
        endpoints: valid_endpoints
            .into_iter()
            .map(|addr| addr.http_base)
            .collect(),
        pair_token: payload.pair_token.trim().to_owned(),
        expires_at_ms: payload.expires_at_ms,
        tunnel: validated_tunnel,
    })
}

fn validate_tunnel_pairing_info(info: TunnelPairingInfo) -> Result<TunnelPairingInfo, String> {
    let relay_urls: Vec<String> = info
        .relay_urls
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if relay_urls.is_empty() {
        return Err("配对二维码中的穿透中继地址列表为空".to_owned());
    }
    let host_public_key = info.host_public_key.trim().to_owned();
    let fingerprint = info.fingerprint.trim().to_owned();
    let pub_bytes = decode_public_key_b64(&host_public_key)
        .map_err(|_| "配对二维码中的穿透宿主公钥格式非法".to_owned())?;
    if verify_fingerprint(&pub_bytes, &fingerprint).is_err() {
        return Err("配对二维码中的穿透公钥与指纹不一致".to_owned());
    }
    let node_id = if info.node_id.trim().is_empty() {
        axon_tunnel_protocol::node_id_of_public_key(&pub_bytes)
    } else {
        info.node_id.trim().to_owned()
    };
    Ok(TunnelPairingInfo {
        relay_urls,
        node_id,
        host_public_key,
        fingerprint,
    })
}

/// 配对兑换时客户端可上报的设备事实。
///
/// 三项各自独立、都属「尽力提供」：设备名决定 Key 标签，设备标签与设备型号分别写进
/// 兑换请求体。缺省或空白即视为未上报，请求体里不出现对应键，绝不互相回填。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PairDeviceInfo<'a> {
    /// 设备名：界面可覆盖，缺省时回落到宿主注入的真实机型。
    pub name: Option<&'a str>,
    /// 设备标签：独立上报，不取设备名的值。
    pub tag: Option<&'a str>,
    /// 设备型号：独立上报。
    pub model: Option<&'a str>,
}

/// 按多候选回退策略向主机兑换受限普通 Key，直连失败或未提供直连地址时自动回落零配置穿透。
///
/// 只上报设备名；需要同时上报设备标签与型号时改用 [`redeem_pairing_qr_with_device`]。
///
/// # Errors
///
/// 配对 Token 被拒、TLS / TOFU 校验失败或所有直连与穿透通道均不可达时返回中文原因。
pub fn redeem_pairing_qr(
    payload: &PairingQrPayload,
    device_name: Option<&str>,
    budget: Duration,
) -> Result<RedeemedPairing, String> {
    redeem_pairing_qr_with_device(
        payload,
        PairDeviceInfo {
            name: device_name,
            ..PairDeviceInfo::default()
        },
        budget,
    )
}

/// 按多候选回退策略兑换受限普通 Key，并随兑换请求体上报设备名、设备标签与设备型号。
///
/// 设备标签与型号只写进请求体，不参与本地建档与凭据存储。
///
/// # Errors
///
/// 与 [`redeem_pairing_qr`] 一致。
pub fn redeem_pairing_qr_with_device(
    payload: &PairingQrPayload,
    device: PairDeviceInfo<'_>,
    budget: Duration,
) -> Result<RedeemedPairing, String> {
    // 一次用户兑换动作一个幂等键：候选重试、直连转穿透都复用它，服务端据此回放同一签发结果。
    let request_id = uuid::Uuid::new_v4().to_string();
    let candidates = dedup_normalized(&payload.endpoints);
    if candidates.is_empty() && payload.tunnel.is_none() {
        return Err("配对二维码缺少可用的网关候选地址".to_owned());
    }
    let candidate_http_bases: Vec<String> = candidates
        .iter()
        .map(|item| item.http_base.clone())
        .collect();
    let profile_label = payload
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or("远程主机")
        .to_owned();

    let deadline = Deadline::after(budget);
    if !candidates.is_empty() {
        match redeem_and_probe_direct(
            &candidates,
            &candidate_http_bases,
            payload.tunnel.as_ref(),
            &payload.pair_token,
            &request_id,
            device,
            &profile_label,
            deadline,
        ) {
            Ok(outcome) => return Ok(outcome),
            Err(DirectRedeemError::Terminal(err)) => return Err(err),
            Err(DirectRedeemError::Unreachable(direct_err)) => {
                if let Some(tunnel) = payload.tunnel.as_ref() {
                    return redeem_via_tunnel(
                        tunnel,
                        &payload.pair_token,
                        &request_id,
                        device,
                        &profile_label,
                        candidate_http_bases,
                        deadline.remaining().unwrap_or(budget),
                    );
                }
                return Err(direct_err);
            }
        }
    }

    if let Some(tunnel) = payload.tunnel.as_ref() {
        return redeem_via_tunnel(
            tunnel,
            &payload.pair_token,
            &request_id,
            device,
            &profile_label,
            candidate_http_bases,
            budget,
        );
    }
    Err("配对二维码缺少可用的网关候选地址".to_owned())
}

enum DirectRedeemError {
    Unreachable(String),
    Terminal(String),
}

fn redeem_and_probe_direct(
    candidates: &[CloudAddress],
    candidate_http_bases: &[String],
    tunnel: Option<&TunnelPairingInfo>,
    pair_token: &str,
    request_id: &str,
    device: PairDeviceInfo<'_>,
    profile_label: &str,
    deadline: Deadline,
) -> Result<RedeemedPairing, DirectRedeemError> {
    let redeemed = redeem_across_candidates(candidates, pair_token, request_id, device, deadline)?;
    // 兑换已成功的候选优先探测，不再重打排在前面但已证实不可达的候选地址。
    let mut probe_order = Vec::with_capacity(candidate_http_bases.len());
    probe_order.push(redeemed.0.http_base.clone());
    for base in candidate_http_bases {
        if base != &redeemed.0.http_base {
            probe_order.push(base.clone());
        }
    }
    let probe_outcome = probe_candidates_within(&probe_order, Some(redeemed.1.expose()), deadline);
    let (http_base, ws_base) = if let Some(winner) = probe_outcome.winner {
        (winner.http_base, winner.ws_base)
    } else if let Some(failure) = probe_outcome.failure {
        // 到这一步一次性配对码已在服务端消费，不能再拿同一枚配对码去走穿透回退。
        return Err(DirectRedeemError::Terminal(failure.message()));
    } else {
        (redeemed.0.http_base, redeemed.0.ws_base)
    };
    Ok(RedeemedPairing {
        profile_label: profile_label.to_owned(),
        http_base,
        ws_base,
        candidate_http_bases: candidate_http_bases.to_vec(),
        credential: redeemed.1,
        tunnel: tunnel.cloned(),
    })
}

/// 把客户端身份与应用信息写进配对请求体。
///
/// 设备名优先取调用方显式值（界面可覆盖），否则回落到宿主注入的真实机型；
/// 平台固定取宿主操作系统标识，供密钥列表展示来源。
///
/// 设备标签与设备型号各自独立上报：只写非空值，未上报时请求体里不出现该键，
/// 不写 `null`、也不写空串，更不拿设备名回填。
fn attach_client_fields(
    body: &mut serde_json::Value,
    device_name: Option<&str>,
    device_tag: Option<&str>,
    device_model: Option<&str>,
) {
    let identity = crate::identity::client_identity();
    let device = device_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or(identity.device_model);
    if let Some(device) = device {
        body["deviceName"] = serde_json::Value::String(device);
    }
    if let Some(tag) = trim_non_empty(device_tag) {
        body["deviceTag"] = serde_json::Value::String(tag.to_owned());
    }
    if let Some(model) = trim_non_empty(device_model) {
        body["deviceModel"] = serde_json::Value::String(model.to_owned());
    }
    body["platform"] = serde_json::Value::String(std::env::consts::OS.to_owned());
    if let Some(version) = identity.os_version {
        body["osVersion"] = serde_json::Value::String(version);
    }
    if let Some(version) = identity.app_version {
        body["appVersion"] = serde_json::Value::String(version);
    }
}

/// 裁掉两端空白；空白串按「未上报」处理，返回 `None`。
fn trim_non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

fn redeem_via_tunnel(
    tunnel: &TunnelPairingInfo,
    pair_token: &str,
    request_id: &str,
    device: PairDeviceInfo<'_>,
    profile_label: &str,
    lan_candidates: Vec<String>,
    budget: Duration,
) -> Result<RedeemedPairing, String> {
    let validated = validate_tunnel_pairing_info(tunnel.clone())?;
    let mut body = serde_json::json!({ "pairToken": pair_token, "requestId": request_id });
    attach_client_fields(&mut body, device.name, device.tag, device.model);
    let body_json = body.to_string();
    let client = TunnelTransport::new(TunnelClientConfig {
        host_public_key: validated.host_public_key.clone(),
        host_fingerprint: validated.fingerprint.clone(),
        relay_urls: validated.relay_urls.clone(),
        p2p_enabled: true,
        udp_reflect_addr: None,
    });
    let base = format!("{}{}", endpoint::TUNNEL_SCHEME_PREFIX, validated.node_id);
    let redeem_url = format!("{base}{PAIR_REDEEM_PATH}");
    let redeem_budget = budget.max(Duration::from_secs(3));
    let (status, text) = client
        .post_json(&redeem_url, None, &body_json, redeem_budget)
        .map_err(|e| match e {
            TransportError::Timeout { message, .. }
            | TransportError::Unreachable { message, .. }
            | TransportError::BodyRead { message } => message,
        })?;
    if status == 401 || status == 403 {
        return Err("配对码无效、已过期或已被使用，请重新扫码".to_owned());
    }
    if status != 200 {
        return Err(format!("穿透配对接口返回状态码 {status}"));
    }
    let pending = parse_redeem_payload(&text)?;

    let meta_url = format!("{base}/api/v1/meta");
    let (meta_status, _) = client
        .get(&meta_url, Some(pending.expose()), redeem_budget)
        .map_err(|e| match e {
            TransportError::Timeout { message, .. }
            | TransportError::Unreachable { message, .. }
            | TransportError::BodyRead { message } => message,
        })?;
    if meta_status != 200 {
        return Err(format!(
            "穿透配对已签发凭据，但校验网关接口失败（HTTP {meta_status}）"
        ));
    }

    Ok(RedeemedPairing {
        profile_label: profile_label.to_owned(),
        http_base: base.clone(),
        ws_base: base,
        candidate_http_bases: lan_candidates,
        credential: pending,
        tunnel: Some(validated),
    })
}

/// 解析兑换回执并校验明文非空；供直连与穿透两条路径共用。
fn parse_redeem_payload(text: &str) -> Result<PendingCredential, String> {
    let parsed: RedeemKeyResponse =
        serde_json::from_str(text).map_err(|error| format!("配对回执无法识别：{error}"))?;
    let pending = PendingCredential::new(parsed.plaintext);
    if pending.is_empty() {
        return Err("网关返回了空的普通 Key".to_owned());
    }
    Ok(pending)
}

fn redeem_across_candidates(
    candidates: &[CloudAddress],
    pair_token: &str,
    request_id: &str,
    device: PairDeviceInfo<'_>,
    deadline: Deadline,
) -> Result<(CloudAddress, PendingCredential), DirectRedeemError> {
    let mut body = serde_json::json!({ "pairToken": pair_token, "requestId": request_id });
    attach_client_fields(&mut body, device.name, device.tag, device.model);
    let body_bytes = serde_json::to_vec(&body)
        .map_err(|error| DirectRedeemError::Terminal(format!("构造配对请求失败：{error}")))?;

    let mut cert_failure: Option<ProbeFailure> = None;
    let mut last_unreachable: Option<ProbeFailure> = None;

    for (idx, addr) in candidates.iter().enumerate() {
        let Some(remaining) = deadline.remaining() else {
            break;
        };
        let slots = u32::try_from(candidates.len() - idx).unwrap_or(1).max(1);
        let slot_timeout = (remaining / slots)
            .max(Duration::from_millis(300))
            .min(remaining);
        let url = format!("{}{PAIR_REDEEM_PATH}", addr.http_base.trim_end_matches('/'));
        match endpoint::http_agent(slot_timeout)
            .post(&url)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .send(&body_bytes)
        {
            Ok(response) => {
                let status = response.status().as_u16();
                let text = response.into_body().read_to_string().unwrap_or_default();
                if status == 200 {
                    match parse_redeem_payload(&text) {
                        Ok(pending) => return Ok((addr.clone(), pending)),
                        Err(parse_error) => {
                            // 服务端已按 requestId 签发但回执损坏：用同一幂等键再取一次。
                            if let Some(retry_remaining) = deadline.remaining() {
                                let retry_timeout = retry_remaining
                                    .max(Duration::from_millis(300))
                                    .min(retry_remaining);
                                let retry_pending = endpoint::http_agent(retry_timeout)
                                    .post(&url)
                                    .header("content-type", "application/json")
                                    .header("accept", "application/json")
                                    .send(&body_bytes)
                                    .ok()
                                    .filter(|retry| retry.status().as_u16() == 200)
                                    .and_then(|retry| {
                                        let retry_text =
                                            retry.into_body().read_to_string().unwrap_or_default();
                                        parse_redeem_payload(&retry_text).ok()
                                    });
                                if let Some(pending) = retry_pending {
                                    return Ok((addr.clone(), pending));
                                }
                            }
                            return Err(DirectRedeemError::Terminal(parse_error));
                        }
                    }
                }
                if status == 401 || status == 403 {
                    return Err(DirectRedeemError::Terminal(
                        "配对码无效、已过期或已被使用，请重新扫码".to_owned(),
                    ));
                }
                last_unreachable = Some(ProbeFailure::Unreachable(format!(
                    "配对接口返回状态码 {status}"
                )));
            }
            Err(error) => {
                let classified = classify_transport_failure(&error);
                if matches!(classified, ProbeFailure::CertificateInvalid(_)) {
                    cert_failure.get_or_insert(classified);
                } else {
                    last_unreachable.get_or_insert(classified);
                }
            }
        }
    }

    if let Some(failure) = cert_failure {
        return Err(DirectRedeemError::Terminal(failure.message()));
    }
    if let Some(failure) = last_unreachable {
        return Err(DirectRedeemError::Unreachable(failure.message()));
    }
    Err(DirectRedeemError::Unreachable(
        "配对请求超时：所有候选地址均不可达".to_owned(),
    ))
}

/// 扫描二维码并完成兑换、凭据库安全落盘与多候选云端建档。
///
/// 只上报设备名；需要同时上报设备标签与型号时改用
/// [`connection_pair_from_qr_with_device`]。
///
/// # Errors
///
/// 二维码解析失败、兑换失败或凭据库/状态文件写入失败时返回中文原因。
pub fn connection_pair_from_qr(
    qr_raw: &str,
    device_name: Option<&str>,
    profile_label: Option<&str>,
) -> Result<ConnectionSnapshot, String> {
    connection_pair_from_qr_with_device(
        qr_raw,
        PairDeviceInfo {
            name: device_name,
            ..PairDeviceInfo::default()
        },
        profile_label,
    )
}

/// 扫描二维码并完成兑换、凭据库安全落盘与多候选云端建档，兑换时上报设备三字段。
///
/// 设备标签与型号只进兑换请求体，不参与本地建档与凭据存储。
///
/// # Errors
///
/// 与 [`connection_pair_from_qr`] 一致。
pub fn connection_pair_from_qr_with_device(
    qr_raw: &str,
    device: PairDeviceInfo<'_>,
    profile_label: Option<&str>,
) -> Result<ConnectionSnapshot, String> {
    let payload = parse_pairing_qr(qr_raw)?;
    let redeemed = redeem_pairing_qr_with_device(&payload, device, PAIRING_BUDGET)?;

    let label = profile_label
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&redeemed.profile_label)
        .to_owned();

    let (credential, new_key_id, session_secret) = match secret_store::status() {
        SecretStoreStatus::Available => {
            let key_id = uuid::Uuid::new_v4().to_string();
            redeemed.credential.persist(&key_id)?;
            (
                CredentialSource::Keychain {
                    key_id: key_id.clone(),
                },
                Some(key_id),
                None,
            )
        }
        SecretStoreStatus::Unavailable { .. } => {
            let secret = redeemed.credential.expose().to_owned();
            (CredentialSource::SessionOnly, None, Some(secret))
        }
    };

    let http_base = redeemed.http_base;
    let ws_base = redeemed.ws_base;
    let candidates = redeemed.candidate_http_bases;
    let tunnel = redeemed.tunnel;
    let update_result = runtime().update_document(|document| {
        let old_key_id = if let Some(tunnel_info) = tunnel.as_ref() {
            document
                .profiles
                .values()
                .find_map(|section| match &section.meta.spec {
                    EndpointSpec::Tunnel {
                        host_fingerprint, ..
                    } if host_fingerprint == &tunnel_info.fingerprint => {
                        section.meta.credential.keychain_key().map(str::to_owned)
                    }
                    _ => None,
                })
        } else {
            document
                .profiles
                .values()
                .find_map(|section| match &section.meta.spec {
                    EndpointSpec::Cloud {
                        http_base: existing,
                        ..
                    } if existing == &http_base => {
                        section.meta.credential.keychain_key().map(str::to_owned)
                    }
                    _ => None,
                })
        };

        let profile_id = if let Some(tunnel_info) = tunnel.clone() {
            document.upsert_tunnel_profile(
                &label,
                EndpointSpec::tunnel(
                    tunnel_info.host_public_key,
                    tunnel_info.fingerprint,
                    tunnel_info.relay_urls,
                    candidates.clone(),
                    true,
                    None,
                ),
                credential.clone(),
            )
        } else {
            document.upsert_cloud_profile_with_candidates(
                &label,
                &http_base,
                &ws_base,
                candidates.clone(),
                credential.clone(),
            )
        };
        document.client.last_profile_id = Some(profile_id);
        document.client.onboarding_version = super::store::ONBOARDING_VERSION;
        Ok(old_key_id)
    });
    match update_result {
        Ok(Some(old_id)) if new_key_id.as_deref() != Some(old_id.as_str()) => {
            let _ = secret_store::delete(&old_id);
        }
        Ok(_) => {}
        Err(error) => {
            if let Some(ref key_id) = new_key_id {
                let _ = secret_store::delete(key_id);
            }
            return Err(error);
        }
    }
    crate::transport::clear_cached_tunnel_client();
    runtime().set_session_secret(session_secret);
    Ok(views::snapshot())
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "pairing_tests.rs"]
mod tests;
