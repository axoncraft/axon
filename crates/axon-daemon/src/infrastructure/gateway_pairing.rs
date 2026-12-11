//! Gateway 一次性扫码配对会话：短时配对码生成、原子核销与普通 Key 签发。
//!
//! 安全边界：
//! 1. 配对存储文件（`data/gateway/pairing-tokens.json`）在生成配对码时只存每条配对码独立的盐与
//!    PBKDF2 摘要，不写明文；仅在签发成功且配对码尚未过期时短期保留签发明文用于重试回放，
//!    过期即抹除。Unix 下以 0600 权限原子写盘。
//! 2. 一次性明文（`axon_pair_<id>_<secret>`）只在生成配对码时出现一次；承载它的回执结构不实现 `Debug`。
//! 3. 核销在写锁内先重载磁盘并完成常数时间比对与消费标记落盘，确保单次有效、防并发重放；
//!    同一 `requestId` 的重试按原签发结果回放，避免产生无人持有的孤儿 Key。
//!    且 CLI `axon gateway pair` 生成的配对码对运行中的守护进程立即可见。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::gateway_keys::KeyClientInfo;

use super::gateway_keys::gateway_keys_primitives::{
    base64_decode, base64_encode, base64_encode_url, enforce_private_permissions, now_ms,
    pbkdf2_hmac_sha256, write_private_file,
};
use super::gateway_keys::{HASH_BYTES, MAX_PAIRING_ITERATIONS, SALT_BYTES, SECRET_BYTES};
use super::{
    GatewayKeyError, GatewayKeyStore, IssuedKey, KEY_HASH_ALGO, KEY_HASH_ITERATIONS, KeyOrigin,
    constant_time_equal,
};

/// 配对存储文件相对运行时根的默认路径。
pub const DEFAULT_PAIRING_STORE_RELATIVE_PATH: &str = "data/gateway/pairing-tokens.json";
/// 配对二维码 URI 前缀。
pub const PAIRING_URI_PREFIX: &str = "axon://pair/v1?payload=";
/// 配对 Token 明文前缀。
pub const PLAINTEXT_PAIR_PREFIX: &str = "axon_pair_";
/// 配对默认有效期（秒）。
pub const DEFAULT_PAIRING_TTL_SECS: u64 = 300;
/// 允许的最短有效期（秒）。
pub const MIN_PAIRING_TTL_SECS: u64 = 30;
/// 允许的最长有效期（秒）。
pub const MAX_PAIRING_TTL_SECS: u64 = 900;
/// 未过期配对记录上限。
const MAX_PENDING_PAIRINGS: usize = 16;
/// 已消费记录保留时长（24 小时），超过即随写入清理。
const CONSUMED_RETENTION_MS: u64 = 24 * 60 * 60 * 1_000;
/// 配对存储结构版本。
const PAIRING_STORE_VERSION: u32 = 1;
/// 二维码载荷版本号。
const PAIRING_PAYLOAD_VERSION: u32 = 1;

/// 一次配对操作失败。
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GatewayPairingError {
    /// 配对存储文件或目录不可用。
    #[error("配对存储不可用：{0}")]
    Storage(String),
    /// 存储文件格式损坏。
    #[error("配对存储文件格式无效")]
    Malformed,
    /// 随机源或摘要派生失败。
    #[error("配对摘要派生失败")]
    Derivation,
    /// 配对 Token 无效、已过期或已被消费。
    #[error("pairing_token_invalid")]
    InvalidOrExpired,
    /// 兑换签发普通 Key 失败。
    #[error("签发普通 Key 失败：{0}")]
    KeyIssue(#[from] GatewayKeyError),
}

/// 已签发的一次性配对会话；不实现 `Debug`，防止误打明文入日志。
pub struct IssuedPairingSession {
    /// 配对标识。
    pub pair_id: String,
    /// 一次性配对明文。
    pub pair_token: String,
    /// 过期时间戳（Unix 毫秒）。
    pub expires_at_ms: u64,
    /// 预设的设备 Key 标签（若兑换时指定了 `deviceName`，则优先按设备名派生）。
    pub label: String,
}

/// 配对兑换时客户端上报的设备事实。
///
/// 三项各自独立、都是「尽力提供」的可选项：缺省即按未上报处理，不互相回填。
/// 设备名只用于派生 Key 标签，设备标签与设备型号分别落进 Key 记录的同名字段。
#[derive(Debug, Clone, Copy, Default)]
pub struct PairingDevice<'a> {
    /// 设备名：仅参与 Key 标签派生，不写入设备标签字段。
    pub name: Option<&'a str>,
    /// 设备标签：只写 Key 记录的 `deviceTag`。
    pub tag: Option<&'a str>,
    /// 设备型号：只写 Key 记录的 `deviceModel`。
    pub model: Option<&'a str>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairingRecord {
    id: String,
    label: String,
    salt: String,
    hash: String,
    hash_algo: String,
    iterations: u32,
    created_at_ms: u64,
    expires_at_ms: u64,
    #[serde(default)]
    consumed_at_ms: Option<u64>,
    #[serde(default)]
    issued_key_id: Option<String>,
    /// 签发时的客户端幂等键；重试携带同一个值才允许回放。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issue_request_id: Option<String>,
    /// 签发时的最终 Key 标签（可能来自 deviceName），回放回执按原值返回。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issued_label: Option<String>,
    /// 签发明文：只保留到配对码过期，用于重试回放；过期即抹除。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issued_plaintext: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairingStoreFile {
    version: u32,
    #[serde(default)]
    pairings: Vec<PairingRecord>,
}

/// 一次性配对 Token 存储句柄。
pub struct GatewayPairingStore {
    path: PathBuf,
    inner: RwLock<Vec<PairingRecord>>,
}

impl GatewayPairingStore {
    /// 打开或初始化运行时根下的配对存储。
    pub fn open(runtime_root: &Path) -> Result<Arc<Self>, GatewayPairingError> {
        let path = runtime_root.join(DEFAULT_PAIRING_STORE_RELATIVE_PATH);
        let records = read_pairing_file(&path)?;
        Ok(Arc::new(Self {
            path,
            inner: RwLock::new(records),
        }))
    }

    /// 创建一次短期一次性配对会话。
    pub fn create(
        &self,
        ttl_secs: Option<u64>,
        label: Option<&str>,
    ) -> Result<IssuedPairingSession, GatewayPairingError> {
        let now = now_ms();
        let ttl = ttl_secs
            .unwrap_or(DEFAULT_PAIRING_TTL_SECS)
            .clamp(MIN_PAIRING_TTL_SECS, MAX_PAIRING_TTL_SECS);
        let expires_at_ms = now.saturating_add(ttl.saturating_mul(1_000));
        let clean_label = label
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("axon-app")
            .to_owned();

        let id = uuid::Uuid::new_v4().to_string();
        let salt = axon_crypto::random_bytes::<SALT_BYTES>()
            .map_err(|_| GatewayPairingError::Derivation)?;
        let secret = axon_crypto::random_bytes::<SECRET_BYTES>()
            .map_err(|_| GatewayPairingError::Derivation)?;
        let mut hash = [0_u8; HASH_BYTES];
        pbkdf2_hmac_sha256(&secret, &salt, KEY_HASH_ITERATIONS, &mut hash)
            .map_err(|_| GatewayPairingError::Derivation)?;
        let pair_token = format!(
            "{PLAINTEXT_PAIR_PREFIX}{id}_{}",
            base64_encode_url(secret.as_slice())
        );

        let record = PairingRecord {
            id: id.clone(),
            label: clean_label.clone(),
            salt: base64_encode(salt.as_slice()),
            hash: base64_encode(hash.as_slice()),
            hash_algo: KEY_HASH_ALGO.to_owned(),
            iterations: KEY_HASH_ITERATIONS,
            created_at_ms: now,
            expires_at_ms,
            consumed_at_ms: None,
            issued_key_id: None,
            issue_request_id: None,
            issued_label: None,
            issued_plaintext: None,
        };

        let _file_lock = acquire_pairing_lock(&self.path)?;
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // 写前重载一次磁盘：CLI 与守护进程可能各自打开同一份文件，必须保留双方写入的未过期会话。
        *guard = read_pairing_file(&self.path)?;
        prune_records(&mut guard, now);
        enforce_pending_limit(&mut guard);
        guard.push(record);
        write_pairing_file(&self.path, &guard)?;

        Ok(IssuedPairingSession {
            pair_id: id,
            pair_token,
            expires_at_ms,
            label: clean_label,
        })
    }

    /// 核销一次性配对明文并经共享 Key 存储签发一把受限普通 Key。
    ///
    /// `device` 承载客户端上报的设备名、设备标签与设备型号：三者互不回填，
    /// 设备名只决定 Key 标签，设备标签与型号独立落盘。
    pub fn redeem(
        &self,
        pair_token: &str,
        key_store: &GatewayKeyStore,
        device: PairingDevice<'_>,
        client: Option<&KeyClientInfo>,
        peer: Option<&str>,
    ) -> Result<IssuedKey, GatewayPairingError> {
        self.redeem_at(pair_token, key_store, device, client, peer, now_ms())
    }

    /// 带客户端幂等键的兑换：同一次兑换的失败重试回放原签发结果，不再重复签发孤儿 Key。
    ///
    /// `request_id` 为 `None` 时行为与 [`Self::redeem`] 完全一致（一次性消费，重试返回 401）。
    pub fn redeem_with_request_id(
        &self,
        pair_token: &str,
        key_store: &GatewayKeyStore,
        device: PairingDevice<'_>,
        client: Option<&KeyClientInfo>,
        peer: Option<&str>,
        request_id: Option<&str>,
    ) -> Result<IssuedKey, GatewayPairingError> {
        self.redeem_at_with_request_id(
            pair_token,
            key_store,
            device,
            client,
            peer,
            request_id,
            now_ms(),
        )
    }

    /// 按显式当前时间执行一次性配对核销，供精确边界测试与生产入口共用。
    pub fn redeem_at(
        &self,
        pair_token: &str,
        key_store: &GatewayKeyStore,
        device: PairingDevice<'_>,
        client: Option<&KeyClientInfo>,
        peer: Option<&str>,
        now: u64,
    ) -> Result<IssuedKey, GatewayPairingError> {
        self.redeem_at_with_request_id(pair_token, key_store, device, client, peer, None, now)
    }

    /// 按显式当前时间执行一次性配对核销；`request_id` 用于同一次兑换的幂等回放。
    pub fn redeem_at_with_request_id(
        &self,
        pair_token: &str,
        key_store: &GatewayKeyStore,
        device: PairingDevice<'_>,
        client: Option<&KeyClientInfo>,
        peer: Option<&str>,
        request_id: Option<&str>,
        now: u64,
    ) -> Result<IssuedKey, GatewayPairingError> {
        let request_id = request_id.map(str::trim).filter(|value| !value.is_empty());
        let token = pair_token.trim();
        let (id, encoded_secret) = token
            .strip_prefix(PLAINTEXT_PAIR_PREFIX)
            .and_then(|rest| rest.split_once('_'))
            .ok_or(GatewayPairingError::InvalidOrExpired)?;
        let secret = base64_decode(encoded_secret).ok_or(GatewayPairingError::InvalidOrExpired)?;

        let _file_lock = acquire_pairing_lock(&self.path)?;
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = read_pairing_file(&self.path)?;

        let Some(index) = guard.iter().position(|record| record.id == id) else {
            return Err(GatewayPairingError::InvalidOrExpired);
        };
        if guard[index].expires_at_ms <= now {
            // 过期记录无法再回放：顺手抹掉盘上的签发明文，不等下一次写操作。
            if guard[index].issued_plaintext.is_some() {
                guard[index].issued_plaintext = None;
                let _ = write_pairing_file(&self.path, &guard);
            }
            return Err(GatewayPairingError::InvalidOrExpired);
        }
        let record = &guard[index];
        if record.hash_algo != KEY_HASH_ALGO
            || record.iterations == 0
            || record.iterations > MAX_PAIRING_ITERATIONS
        {
            return Err(GatewayPairingError::InvalidOrExpired);
        }
        let salt = base64_decode(&record.salt).ok_or(GatewayPairingError::InvalidOrExpired)?;
        let hash = base64_decode(&record.hash).ok_or(GatewayPairingError::InvalidOrExpired)?;
        if hash.is_empty() || hash.len() > 64 {
            return Err(GatewayPairingError::InvalidOrExpired);
        }
        let mut derived = vec![0_u8; hash.len()];
        pbkdf2_hmac_sha256(&secret, &salt, record.iterations, &mut derived)
            .map_err(|_| GatewayPairingError::Derivation)?;
        if !constant_time_equal(&derived, &hash) {
            return Err(GatewayPairingError::InvalidOrExpired);
        }

        // 已消费：只有同一 requestId 的重试才允许回放原签发结果，其余一律按已用处理。
        if record.consumed_at_ms.is_some() {
            return replay_consumed_record(record, request_id);
        }

        let key_label = resolve_issued_key_label(&record.label, device.name);
        // 先将一次性配对码标记为已消费并落盘，再签发普通 Key：防止签发成功后落盘失败导致配对码可被重放。
        if let Some(slot) = guard.get_mut(index) {
            slot.consumed_at_ms = Some(now);
        }
        prune_records(&mut guard, now);
        write_pairing_file(&self.path, &guard)?;

        let origin = KeyOrigin::http(&format!("pairing:{id}"), peer);
        // 设备标签只记客户端独立上报的 deviceTag，不拿 deviceName 顶替：设备名是 Key 标签的
        // 来源，把它复制成设备标签等于伪造一个客户端没上报过的字段。
        // 设备型号单独成字段，密钥列表据此识别机型，不必从标签里猜。
        let issued = match key_store.create_as_with_device(
            &key_label,
            &origin,
            client,
            device.tag,
            device.model,
        ) {
            Ok(issued) => issued,
            Err(error) => {
                // 签发失败：把消费标记回滚，允许用户用同一枚码重试；回滚失败保持 fail-closed。
                if let Some(slot) = guard.iter_mut().find(|slot| slot.id == id) {
                    slot.consumed_at_ms = None;
                    slot.issue_request_id = None;
                    slot.issued_label = None;
                    slot.issued_plaintext = None;
                    let _ = write_pairing_file(&self.path, &guard);
                }
                return Err(GatewayPairingError::KeyIssue(error));
            }
        };
        if let Some(slot) = guard.iter_mut().find(|slot| slot.id == id) {
            slot.issued_key_id = Some(issued.id.clone());
            slot.issued_label = Some(issued.label.clone());
            slot.issue_request_id = request_id.map(str::to_owned);
            slot.issued_plaintext = Some(issued.plaintext.clone());
            // 回填写盘失败不回滚已签发的 Key：明文已在本次回执里，客户端拿到即可；
            // 落盘失败只影响重试回放，代价可控。
            let _ = write_pairing_file(&self.path, &guard);
        }
        Ok(issued)
    }
}

/// 已消费配对码的幂等回放：仅同一 `requestId` 且配对码未过期时返回原签发结果。
fn replay_consumed_record(
    record: &PairingRecord,
    request_id: Option<&str>,
) -> Result<IssuedKey, GatewayPairingError> {
    let (Some(request_id), Some(stored_request_id)) =
        (request_id, record.issue_request_id.as_deref())
    else {
        return Err(GatewayPairingError::InvalidOrExpired);
    };
    if request_id != stored_request_id {
        return Err(GatewayPairingError::InvalidOrExpired);
    }
    let (Some(id), Some(label), Some(plaintext)) = (
        record.issued_key_id.as_deref(),
        record.issued_label.as_deref(),
        record.issued_plaintext.as_deref(),
    ) else {
        return Err(GatewayPairingError::InvalidOrExpired);
    };
    Ok(IssuedKey {
        id: id.to_owned(),
        label: label.to_owned(),
        plaintext: plaintext.to_owned(),
    })
}

fn resolve_issued_key_label(preset_label: &str, device_name: Option<&str>) -> String {
    // 客户端上报的设备名就是最终标签：不再加 `axon-app-` 之类的前缀，
    // 否则同一台设备会在密钥列表里出现两套名字。
    device_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map_or_else(|| preset_label.to_owned(), str::to_owned)
}

fn prune_records(records: &mut Vec<PairingRecord>, now: u64) {
    // 明文只在配对码有效期内可回放；过期即抹除，不让它跟着 24 小时保留期继续躺在盘上。
    for record in records.iter_mut() {
        if record.expires_at_ms <= now {
            record.issued_plaintext = None;
        }
    }
    records.retain(|record| match record.consumed_at_ms {
        Some(consumed) => now.saturating_sub(consumed) <= CONSUMED_RETENTION_MS,
        None => record.expires_at_ms > now,
    });
}

fn enforce_pending_limit(records: &mut Vec<PairingRecord>) {
    let active_indices: Vec<usize> = records
        .iter()
        .enumerate()
        .filter_map(|(idx, record)| record.consumed_at_ms.is_none().then_some(idx))
        .collect();
    if active_indices.len() >= MAX_PENDING_PAIRINGS {
        let drop_count = active_indices.len() - MAX_PENDING_PAIRINGS + 1;
        let to_remove: HashSet<usize> = active_indices.into_iter().take(drop_count).collect();
        let mut pos = 0_usize;
        records.retain(|_| {
            let keep = !to_remove.contains(&pos);
            pos += 1;
            keep
        });
    }
}

struct PairingLockGuard {
    file: File,
}

impl Drop for PairingLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn acquire_pairing_lock(path: &Path) -> Result<PairingLockGuard, GatewayPairingError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            GatewayPairingError::Storage(format!("{}：{error}", parent.display()))
        })?;
    }
    let lock_path = path.with_extension("lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| {
            GatewayPairingError::Storage(format!("{}：{error}", lock_path.display()))
        })?;
    enforce_private_permissions(&lock_path);
    file.lock().map_err(|error| {
        GatewayPairingError::Storage(format!("{}：{error}", lock_path.display()))
    })?;
    Ok(PairingLockGuard { file })
}

fn read_pairing_file(path: &Path) -> Result<Vec<PairingRecord>, GatewayPairingError> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut file = File::open(path)
        .map_err(|error| GatewayPairingError::Storage(format!("{}：{error}", path.display())))?;
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|error| GatewayPairingError::Storage(format!("{}：{error}", path.display())))?;
    enforce_private_permissions(path);
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let parsed: PairingStoreFile =
        serde_json::from_str(&text).map_err(|_| GatewayPairingError::Malformed)?;
    if parsed.version != PAIRING_STORE_VERSION {
        return Err(GatewayPairingError::Malformed);
    }
    Ok(parsed.pairings)
}

fn write_pairing_file(path: &Path, records: &[PairingRecord]) -> Result<(), GatewayPairingError> {
    let payload = PairingStoreFile {
        version: PAIRING_STORE_VERSION,
        pairings: records.to_vec(),
    };
    let json = serde_json::to_vec_pretty(&payload).map_err(|_| GatewayPairingError::Malformed)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            GatewayPairingError::Storage(format!("{}：{error}", parent.display()))
        })?;
    }
    let temp = path.with_extension(format!(
        "json.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    if let Err(error) = write_private_file(&temp, &json) {
        let _ = fs::remove_file(&temp);
        return Err(GatewayPairingError::Storage(error.to_string()));
    }
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(GatewayPairingError::Storage(format!(
            "{}：{error}",
            path.display()
        )));
    }
    enforce_private_permissions(path);
    Ok(())
}

/// 编码标准配对二维码载荷（`axon://pair/v1?payload=<base64url>`）。
pub fn encode_pairing_qr_uri(
    host_name: Option<&str>,
    endpoints: &[String],
    pair_token: &str,
    expires_at_ms: u64,
) -> Result<String, GatewayPairingError> {
    encode_pairing_qr_uri_with_tunnel(host_name, endpoints, pair_token, expires_at_ms, None)
}

/// 编码含可选零配置内网穿透参数的标准配对二维码载荷（`axon://pair/v1?payload=<base64url>`）。
pub fn encode_pairing_qr_uri_with_tunnel(
    host_name: Option<&str>,
    endpoints: &[String],
    pair_token: &str,
    expires_at_ms: u64,
    tunnel: Option<&serde_json::Value>,
) -> Result<String, GatewayPairingError> {
    let mut payload = json!({
        "v": PAIRING_PAYLOAD_VERSION,
        "endpoints": endpoints,
        "pairToken": pair_token,
        "expiresAtMs": expires_at_ms,
    });
    if let Some(name) = host_name.map(str::trim).filter(|value| !value.is_empty()) {
        payload["name"] = serde_json::Value::String(name.to_owned());
    }
    if let Some(tunnel_value) = tunnel {
        payload["tunnel"] = tunnel_value.clone();
    }
    let raw = serde_json::to_vec(&payload).map_err(|_| GatewayPairingError::Malformed)?;
    Ok(format!("{PAIRING_URI_PREFIX}{}", base64_encode_url(&raw)))
}

/// 根据 `http_bind` 与调用方显式候选推导扫码使用的 HTTP 候选端点列表。
#[must_use]
pub fn detect_pairing_endpoints(http_bind: &str, explicit_endpoints: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for endpoint in explicit_endpoints {
        let trimmed = endpoint.trim().trim_end_matches('/').to_owned();
        if !trimmed.is_empty() && seen.insert(trimmed.clone()) {
            result.push(trimmed);
        }
    }
    if result.is_empty() {
        let trimmed_bind = http_bind.trim();
        let port = trimmed_bind
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse::<u16>().ok())
            .unwrap_or(3143);
        let is_wildcard = trimmed_bind.starts_with("0.0.0.0:")
            || trimmed_bind.starts_with("[::]:")
            || trimmed_bind.starts_with("::");
        if is_wildcard {
            if let Some(lan_ip) = detect_primary_lan_ipv4() {
                let lan_url = format!("http://{lan_ip}:{port}");
                if seen.insert(lan_url.clone()) {
                    result.push(lan_url);
                }
            }
            if result.is_empty() {
                result.push(format!("http://127.0.0.1:{port}"));
            }
        } else if let Ok(addr) = trimmed_bind.parse::<SocketAddr>() {
            let formatted = match addr.ip() {
                IpAddr::V6(ip) => format!("http://[{ip}]:{}", addr.port()),
                IpAddr::V4(ip) => format!("http://{ip}:{}", addr.port()),
            };
            result.push(formatted);
        } else if !trimmed_bind.is_empty() {
            result.push(format!("http://{trimmed_bind}"));
        }
    }
    result
}

/// 判断 IPv4 地址是否为真正可供局域网手机连接的主机网卡地址（排除代理虚拟网卡与链路本地段）。
#[must_use]
pub fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_benchmark_or_tun = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19);
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !ip.is_link_local()
        && !is_benchmark_or_tun
}

/// 探测本机主出接口的局域网非回环 IPv4（先经 UDP 选路；若被 TUN 虚拟网卡接管，则回退主机名地址解析并优先选出真实私网 LAN 地址）。
#[must_use]
pub fn detect_primary_lan_ipv4() -> Option<Ipv4Addr> {
    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
        for target in [
            "192.168.1.1:80",
            "192.168.0.1:80",
            "10.255.255.254:80",
            "172.16.0.1:80",
            "192.0.2.1:80",
        ] {
            if socket.connect(target).is_ok()
                && let Ok(SocketAddr::V4(local)) = socket.local_addr()
            {
                let ip = *local.ip();
                if is_usable_lan_ipv4(ip) {
                    return Some(ip);
                }
            }
        }
    }
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok();
    let host_name = host.filter(|name| !name.trim().is_empty())?;
    let addrs = (host_name.trim(), 0).to_socket_addrs().ok()?;
    let candidates: Vec<Ipv4Addr> = addrs
        .filter_map(|addr| match addr {
            SocketAddr::V4(v4) => Some(*v4.ip()),
            SocketAddr::V6(_) => None,
        })
        .collect();
    pick_preferred_lan_ipv4(&candidates)
}

/// 从一组候选 IPv4 中选出最适合移动端局域网直连的地址：排除 TUN/链路本地段，优先 `192.168.*` 与 `10.*`。
#[must_use]
pub fn pick_preferred_lan_ipv4(candidates: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    let rank = |ip: Ipv4Addr| -> u8 {
        let [a, b, _, _] = ip.octets();
        if a == 192 && b == 168 {
            0
        } else if a == 10 {
            1
        } else if a == 172 && (16..=31).contains(&b) {
            2
        } else {
            3
        }
    };
    candidates
        .iter()
        .copied()
        .filter(|ip| is_usable_lan_ipv4(*ip))
        .min_by_key(|ip| rank(*ip))
}

#[cfg(test)]
#[path = "gateway_pairing_tests.rs"]
mod gateway_pairing_tests;
