//! 多候选地址探测与回退：按顺序探测同一主机档案的多个可达入口。
//!
//! 规则：
//! 1. 同一主机常同时具备 LAN IP 与公网域名（或备用端口）；规范化并去重后按顺序探测；
//! 2. 任一候选同时通过 HTTP `/api/v1/meta` 与 WS `/gateway/v1/ws` 握手即立刻胜出返回；
//! 3. 命中 `401/403`（凭据被拒）**立即短路**，绝不拿着无效凭据继续打后续地址；
//! 4. TLS 证书错误优先级高于网络不可达，绝不把证书故障掩盖成「连不上」。

use std::time::Duration;

use super::endpoint;
use super::probe::{
    Deadline, ProbeFailure, ProbeOutcome, ProbeReady, WsProbeOutcome, budget_exhausted,
    probe_within, resolve_ws_base_within,
};
use super::views;

/// 多候选探测的胜出端点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiProbeSuccess {
    /// 胜出的 HTTP 根地址。
    pub http_base: String,
    /// 解析校正后的 WebSocket 根地址。
    pub ws_base: String,
    /// HTTP + status 探活结论。
    pub ready: Box<ProbeReady>,
}

/// 多候选探测汇总结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiProbeOutcome {
    /// 首个完整就绪的端点；全部失败时为 `None`。
    pub winner: Option<MultiProbeSuccess>,
    /// 全部失败时的最高优先级分类错误。
    pub failure: Option<ProbeFailure>,
    /// 按顺序实际尝试过的规范化 HTTP 候选地址列表。
    pub attempted: Vec<String>,
}

/// 对候选地址列表执行多路探测与自动回退。
#[must_use]
pub fn probe_candidates(
    candidates: &[String],
    token: Option<&str>,
    budget: Duration,
) -> MultiProbeOutcome {
    probe_candidates_within(candidates, token, Deadline::after(budget))
}

/// 在给定总截止时间内对候选地址列表执行探测与回退。
#[must_use]
pub(crate) fn probe_candidates_within(
    candidates: &[String],
    token: Option<&str>,
    deadline: Deadline,
) -> MultiProbeOutcome {
    let normalized = dedup_normalized(candidates);
    if normalized.is_empty() {
        return MultiProbeOutcome {
            winner: None,
            failure: Some(ProbeFailure::Unreachable(
                "未提供任何后端候选地址".to_owned(),
            )),
            attempted: Vec::new(),
        };
    }

    let mut attempted = Vec::with_capacity(normalized.len());
    let mut cert_failure: Option<ProbeFailure> = None;
    let mut protocol_failure: Option<ProbeFailure> = None;
    let mut last_unreachable: Option<ProbeFailure> = None;

    for (idx, item) in normalized.iter().enumerate() {
        let Some(remaining) = deadline.remaining() else {
            if cert_failure.is_none() && protocol_failure.is_none() && last_unreachable.is_none() {
                last_unreachable = Some(budget_exhausted());
            }
            break;
        };
        let remaining_slots = u32::try_from(normalized.len() - idx).unwrap_or(1).max(1);
        let slot_budget = (remaining / remaining_slots).max(Duration::from_millis(150));
        let slot_deadline = Deadline::after(slot_budget.min(remaining));

        attempted.push(item.http_base.clone());
        match probe_within(&item.http_base, token, slot_deadline) {
            ProbeOutcome::Ready(ready) => {
                let (ws_base, ws_outcome) =
                    resolve_ws_base_within(&item.http_base, token, &item.ws_base, slot_deadline);
                match ws_outcome {
                    WsProbeOutcome::Ready => {
                        return MultiProbeOutcome {
                            winner: Some(MultiProbeSuccess {
                                http_base: item.http_base.clone(),
                                ws_base,
                                ready,
                            }),
                            failure: None,
                            attempted,
                        };
                    }
                    WsProbeOutcome::CredentialRejected { status } => {
                        return MultiProbeOutcome {
                            winner: None,
                            failure: Some(ProbeFailure::CredentialRejected { status }),
                            attempted,
                        };
                    }
                    WsProbeOutcome::CertificateInvalid(reason) => {
                        cert_failure.get_or_insert(ProbeFailure::CertificateInvalid(reason));
                    }
                    other => {
                        let msg = views::ws_probe_view(&other).message;
                        last_unreachable = Some(ProbeFailure::Unreachable(msg));
                    }
                }
            }
            ProbeOutcome::Failed(failure @ ProbeFailure::CredentialRejected { .. }) => {
                // 401/403 凭据不匹配立即短路，防止继续重试触发审计报警或锁账号。
                return MultiProbeOutcome {
                    winner: None,
                    failure: Some(failure),
                    attempted,
                };
            }
            ProbeOutcome::Failed(failure @ ProbeFailure::CertificateInvalid(_)) => {
                cert_failure.get_or_insert(failure);
            }
            ProbeOutcome::Failed(failure @ ProbeFailure::ProtocolUnsupported(_)) => {
                protocol_failure.get_or_insert(failure);
            }
            ProbeOutcome::Failed(other) => {
                last_unreachable.get_or_insert(other);
            }
        }
    }

    MultiProbeOutcome {
        winner: None,
        failure: cert_failure.or(protocol_failure).or(last_unreachable),
        attempted,
    }
}

/// 对候选列表做地址规范化并保序去重。
#[must_use]
pub fn dedup_normalized(candidates: &[String]) -> Vec<endpoint::CloudAddress> {
    let mut result: Vec<endpoint::CloudAddress> = Vec::new();
    for raw in candidates {
        let Ok(parsed) = endpoint::normalize_cloud_address(raw) else {
            continue;
        };
        if !result
            .iter()
            .any(|existing| existing.http_base == parsed.http_base)
        {
            result.push(parsed);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::thread;

    fn closed_port_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定测试端口");
        let addr = listener.local_addr().expect("取得地址");
        drop(listener);
        format!("http://{addr}")
    }

    fn spawn_meta_and_ws_server(expected_token: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定测试端口");
        let addr = listener.local_addr().expect("取得地址");
        thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0_u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let authed = req.lines().any(|line| {
                    line.eq_ignore_ascii_case(&format!("authorization: Bearer {expected_token}"))
                });
                if !authed {
                    let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = stream.write_all(resp.as_bytes());
                    continue;
                }
                if first_line.contains("/api/v1/meta") {
                    let body = r#"{"protocolVersion":1,"capabilities":{"files":true,"dirs":true,"attachments":true,"config":true,"secrets":true,"providers":true,"mcp":true,"skills":true,"documents":true,"system_status":true,"service_control":false,"terminal":false},"serverTimeMs":1760000000000,"uploadLimitBytes":67108864,"superAdmin":false}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else if first_line.contains("/api/v1/system/status") {
                    let body = format!(
                        r#"{{"serverTimeMs":1760000000050,"buildVersion":"0.0.2","httpPort":{},"webSocketPort":{}}}"#,
                        addr.port(),
                        addr.port()
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else if first_line.contains("/gateway/v1/ws") {
                    let resp = "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn falls_back_from_unreachable_lan_to_second_candidate_with_single_port_ws() {
        let bad_lan = closed_port_url();
        let good = spawn_meta_and_ws_server("axon_key_ok");
        let outcome = probe_candidates(
            &[bad_lan.clone(), good.clone()],
            Some("axon_key_ok"),
            Duration::from_secs(4),
        );
        let winner = outcome.winner.expect("第二候选必须回退胜出");
        assert_eq!(winner.http_base, good);
        assert_eq!(outcome.attempted, vec![bad_lan, good]);
    }

    #[test]
    fn credential_rejection_short_circuits_without_probing_second_candidate() {
        let first = spawn_meta_and_ws_server("axon_key_right");
        let second = closed_port_url();
        let outcome = probe_candidates(
            &[first.clone(), second],
            Some("axon_key_wrong"),
            Duration::from_secs(4),
        );
        assert!(outcome.winner.is_none());
        assert_eq!(
            outcome.failure,
            Some(ProbeFailure::CredentialRejected { status: 401 })
        );
        assert_eq!(outcome.attempted, vec![first]);
    }

    #[test]
    fn self_signed_https_candidate_keeps_certificate_classification() {
        axon_rustls_provider::ensure_rustls_crypto_provider();
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 TLS 测试端口");
        let addr = listener.local_addr().expect("地址");
        let cert =
            rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).expect("自签证书");
        let pkcs8 = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
        let provider = rustls::crypto::CryptoProvider::get_default()
            .expect("rustls crypto provider 已安装")
            .clone();
        let cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS 协议版本")
            .with_no_client_auth()
            .with_single_cert(vec![cert.cert.der().clone()], pkcs8.into())
            .expect("TLS 配置");
        thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept()
                && let Ok(conn) = rustls::ServerConnection::new(Arc::new(cfg))
            {
                let mut tls = rustls::StreamOwned::new(conn, stream);
                let mut buf = [0_u8; 512];
                let _ = tls.read(&mut buf);
            }
        });

        let dead_lan = closed_port_url();
        let untrusted_https = format!("https://{addr}");
        let outcome = probe_candidates(&[dead_lan, untrusted_https], None, Duration::from_secs(4));
        assert!(outcome.winner.is_none());
        assert!(
            matches!(outcome.failure, Some(ProbeFailure::CertificateInvalid(_))),
            "TLS 不受信候选必须保留 CertificateInvalid，实际：{:?}",
            outcome.failure
        );
    }
}
