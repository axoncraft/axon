//! Gateway 多 Key 存储：只存哈希、可热更新、逐次审计。
//!
//! 三条不可退让的口径：
//!
//! 1. 明文只在 [`GatewayKeyStore::create`] 的回执里出现一次。落盘内容只有每把 Key 独立的盐
//!    与 PBKDF2-HMAC-SHA256 摘要，日志、错误文案与 `Debug` 输出里都不出现明文与摘要。
//! 2. 明文自带 Key 的 `id`。`id` 与 `label` 不是秘密，却能把一次校验收敛为一次派生；否则
//!    每来一个请求都要对整表做 PBKDF2。
//! 3. 校验命中后的 `last_used_at` 不在请求路径上落盘：命中时只改内存并置脏标记，之后最多
//!    每 [`LAST_USED_FLUSH_INTERVAL_MS`] 毫秒批量写回一次，拿不到写锁就直接跳过本次落盘。
//!    取舍：进程在两次落盘之间被杀会丢掉最后若干次使用时间，换来鉴权路径不被磁盘 IO
//!    拖慢。`created_at` 与 `revoked_at` 属于安全语义，一律立即落盘。
//!
//! 4. 存储文件是**跨进程**共享的：`axon gateway key create` 在 CLI 进程里直接改写同一份
//!    文件。因此每次鉴权、列表与写入之前都先比对一次文件指纹（修改时间 + 长度），发现别的
//!    进程改过就重载。否则守护进程会把启动时的快照一直用到退出：新签发的 Key 永远查不到
//!    （一律 401），吊销也要等到重启才生效。写入前同样先比对，避免旧快照覆盖掉别进程的记录。
//!
//! 文件权限：Unix 上创建即 0600，读盘时再兜底收紧一次。Windows 没有 `std` 层的等价位
//! （ACL 不在 `std` 能力面内），该平台的差异在注释与交付说明里如实登记，不做假装。

#[path = "gateway_keys_primitives.rs"]
pub(super) mod gateway_keys_primitives;

#[path = "gateway_keys_audit.rs"]
mod gateway_keys_audit;

#[path = "gateway_keys_cache.rs"]
mod gateway_keys_cache;

use gateway_keys_cache::KeyVerifyCache;

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use gateway_keys_primitives::{
    FileStamp, base64_decode, base64_encode, base64_encode_url, enforce_private_permissions,
    file_stamp, fingerprint, now_ms, pbkdf2_hmac_sha256, write_private_file,
};
use serde::{Deserialize, Serialize};

/// 存储文件相对运行时根的默认位置。
pub const DEFAULT_KEY_STORE_RELATIVE_PATH: &str = "data/gateway/auth-keys.json";
/// Key 审计日志相对运行时根的位置。
const AUDIT_LOG_RELATIVE_PATH: &str = "data/logs/gateway-keys-audit.jsonl";
/// 存储格式版本。
const STORE_VERSION: u32 = 1;
/// 摘要算法标识；固定字符串，读盘时按它判定该条记录是否可用。
pub const KEY_HASH_ALGO: &str = "pbkdf2-hmac-sha256";
/// PBKDF2 迭代次数。
pub const KEY_HASH_ITERATIONS: u32 = 200_000;
/// 可信迭代次数的上界：防止被篡改的存储文件把一次鉴权拖成 CPU 事故。
const MAX_TRUSTED_ITERATIONS: u32 = 10_000_000;
/// 每把 Key 独立盐的字节数。
pub(super) const SALT_BYTES: usize = 16;
/// 明文秘密部分的字节数。
pub(super) const SECRET_BYTES: usize = 32;
/// 摘要输出字节数。
pub(super) const HASH_BYTES: usize = 32;
/// 明文前缀；后面依次是 Key 的 `id` 与秘密部分，用下划线分隔。
const PLAINTEXT_PREFIX: &str = "axon_key_";
/// 指纹长度（十六进制字符数）。
const FINGERPRINT_CHARS: usize = 6;
/// `last_used_at` 批量落盘的最小间隔（毫秒）。
const LAST_USED_FLUSH_INTERVAL_MS: u64 = 60_000;
/// 读盘失败后的重试间隔（毫秒）：一个读不动的文件不能把每个请求都拖进读盘。
const RELOAD_RETRY_INTERVAL_MS: u64 = 1_000;
/// 审计日志里 CLI 场景的来源名。
const AUDIT_SOURCE_CLI: &str = "cli";
/// 审计日志里超管的身份名。
const AUDIT_ACTOR_SUPER_ADMIN: &str = "superadmin";
/// 可信迭代次数的上界：防止被篡改的存储文件把一次鉴权拖成 CPU 事故。
pub(super) const MAX_PAIRING_ITERATIONS: u32 = MAX_TRUSTED_ITERATIONS;

/// 多 Key 存储错误。
///
/// 错误文案只带 `id`、`label` 与路径，绝不带明文与摘要。
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GatewayKeyError {
    /// 密钥存储的目录或文件不可用。
    #[error("Key 存储不可用：{0}")]
    Storage(String),
    /// 存储文件内容不是可识别的格式。
    #[error("Key 存储文件格式无效")]
    Malformed,
    /// 标签为空。
    #[error("Key 标签不能为空")]
    EmptyLabel,
    /// 指定的 Key 不存在。
    #[error("未找到指定的 Key：{0}")]
    UnknownKey(String),
    /// 指定的 Key 已吊销。
    #[error("Key 已被吊销：{0}")]
    AlreadyRevoked(String),
    /// 随机源或派生参数不可用。
    #[error("Key 派生参数不可用")]
    Derivation,
    /// 审计日志无法追加。
    #[error("Key 审计日志写入失败：{0}")]
    Audit(String),
}

/// 审计用的发起方信息；`source` 区分 CLI 与 HTTP，`actor` 是发起方身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyOrigin {
    /// 发起来源，例如 `cli` 与 `http`。
    pub source: String,
    /// 发起方身份，例如 `superadmin`。
    pub actor: String,
    /// 对端地址（尽力而为）：直连时取传输层来源，经反代时取转发头；
    /// 两者都拿不到就是 `None`，审计行写 `null`，绝不伪造一个地址。
    pub peer: Option<String>,
}

impl KeyOrigin {
    /// CLI 场景：来源 `cli`，发起方是超管，没有对端地址。
    #[must_use]
    pub fn cli() -> Self {
        Self {
            source: AUDIT_SOURCE_CLI.to_owned(),
            actor: AUDIT_ACTOR_SUPER_ADMIN.to_owned(),
            peer: None,
        }
    }

    /// HTTP 场景：来源与发起方由调用方给出；对端地址可为空。
    #[must_use]
    pub fn http(actor: &str, peer: Option<&str>) -> Self {
        Self {
            source: "http".to_owned(),
            actor: actor.to_owned(),
            peer: peer.map(str::to_owned),
        }
    }
}

/// 签发结果。
///
/// 不实现 `Debug`：这里带着明文，任何格式化输出都等于把明文写进日志。
pub struct IssuedKey {
    /// Key 标识（不是秘密）。
    pub id: String,
    /// Key 标签（不是秘密）。
    pub label: String,
    /// 明文；只在本次回执里出现一次。
    pub plaintext: String,
}

/// 列表项：只回标签、时间与指纹前 6 位，不回摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeySummary {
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
    pub client: Option<KeyClientInfo>,
}

/// 校验命中的 Key 身份；不含明文与摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyIdentity {
    /// Key 标识。
    pub id: String,
    /// Key 标签。
    pub label: String,
}

/// 客户端信息：配对签发时由客户端上报，用于在密钥列表里识别来源设备。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyClientInfo {
    /// 平台标识（`android` / `ios` / 桌面平台）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// 系统版本号。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    /// App 版本号。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
}

impl KeyClientInfo {
    /// 三个字段都没有时视为「客户端未上报」。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.platform.is_none() && self.os_version.is_none() && self.app_version.is_none()
    }
}

/// 一条 Key 记录；字段名按 `camelCase` 落盘。
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyRecord {
    /// Key 标识。
    id: String,
    /// Key 标签。
    label: String,
    /// 本条 Key 独立的盐（base64）。
    salt: String,
    /// PBKDF2 摘要（base64）。
    hash: String,
    /// 摘要算法标识。
    hash_algo: String,
    /// 派生迭代次数。
    iterations: u32,
    /// 创建时间（毫秒）。
    created_at_ms: u64,
    /// 最后一次用于鉴权的时间（毫秒）。
    #[serde(default)]
    last_used_at_ms: Option<u64>,
    /// 吊销时间（毫秒）；吊销后不再参与鉴权。
    #[serde(default)]
    revoked_at_ms: Option<u64>,
    /// 客户端信息（配对签发时记录）。
    #[serde(default)]
    client: Option<KeyClientInfo>,
}

/// 存储文件。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyStoreFile {
    version: u32,
    #[serde(default)]
    keys: Vec<KeyRecord>,
}

/// 内存中的 Key 表。
struct KeyStore {
    records: Vec<KeyRecord>,
}

impl KeyStore {
    /// 空表。
    fn empty() -> Self {
        Self {
            records: Vec::new(),
        }
    }

    /// 可落盘的快照。
    fn snapshot(&self) -> KeyStoreFile {
        KeyStoreFile {
            version: STORE_VERSION,
            keys: self.records.clone(),
        }
    }

    /// 按 `id` 找未吊销记录的副本。
    fn active_record(&self, id: &str) -> Option<KeyRecord> {
        self.records
            .iter()
            .find(|record| record.id == id && record.revoked_at_ms.is_none())
            .cloned()
    }
}

/// 多 Key 存储句柄：热更新、可跨线程共享。
///
/// 内部 `Arc<RwLock<KeyStore>>` 之外的字段都是元数据：脏标记、上次落盘时间、磁盘指纹与读盘
/// 失败时刻。它们合起来就是「有界地批量写 `last_used_at`」与「发现别的进程改写」的全部状态，
/// 两条路径都不需要额外串行化。
pub struct GatewayKeyStore {
    path: PathBuf,
    audit_path: PathBuf,
    inner: RwLock<KeyStore>,
    /// 内存快照对应的磁盘指纹；与磁盘不一致就说明文件被别的进程改过。
    stamp: RwLock<Option<FileStamp>>,
    last_used_dirty: AtomicBool,
    last_flush_ms: AtomicU64,
    /// 上次读盘失败的毫秒时刻；`0` 表示没有待恢复的失败。
    last_failed_reload_ms: AtomicU64,
    /// 已验签 Key 的进程内无明文缓存，避免每个 HTTP 请求重复执行 20 万次 PBKDF2。
    verify_cache: KeyVerifyCache,
}

impl GatewayKeyStore {
    /// 打开（必要时视为空库）Key 存储。
    ///
    /// `runtime_root` 是后端运行时根，存储固定落在其下的 [`DEFAULT_KEY_STORE_RELATIVE_PATH`]。
    pub fn open(runtime_root: &Path) -> Result<Arc<Self>, GatewayKeyError> {
        let store = Self {
            path: runtime_root.join(DEFAULT_KEY_STORE_RELATIVE_PATH),
            audit_path: runtime_root.join(AUDIT_LOG_RELATIVE_PATH),
            inner: RwLock::new(KeyStore::empty()),
            stamp: RwLock::new(None),
            last_used_dirty: AtomicBool::new(false),
            last_flush_ms: AtomicU64::new(now_ms()),
            last_failed_reload_ms: AtomicU64::new(0),
            verify_cache: KeyVerifyCache::new(),
        };
        // 先取指纹再读内容：读盘期间若又被改写，下一次请求会因指纹不符再重载一次；
        // 反过来先读后取指纹，会把上一轮内容错当成最新。
        let stamp = file_stamp(&store.path);
        let loaded = store.read_store_file()?;
        *store.write_store() = loaded;
        store.set_stamp(stamp);
        Ok(Arc::new(store))
    }

    /// 存储文件路径；仅供日志与诊断，不含任何秘密。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 从磁盘重新载入。
    ///
    /// 供进程外改动（运维直接替换文件、另一进程写入）后同步；进程内的 `create`/`revoke`
    /// 直接改内存并立即落盘，不需要重新载入，因此热更新不依赖重启。
    pub fn reload(&self) -> Result<(), GatewayKeyError> {
        let stamp = file_stamp(&self.path);
        let loaded = self.read_store_file()?;
        *self.write_store() = loaded;
        self.verify_cache.clear();
        self.last_used_dirty.store(false, Ordering::Release);
        self.set_stamp(stamp);
        Ok(())
    }

    /// 磁盘指纹与内存快照不同源时重新载入；返回本次是否执行了重载。
    ///
    /// 失败语义：解析失败时**保留**上一份可用快照（一个坏文件不该把所有 Key 一起判死），
    /// 也不更新指纹；两次失败重试之间至少间隔 [`RELOAD_RETRY_INTERVAL_MS`]，避免把每个请求
    /// 都拖进读盘。
    fn reload_if_changed(&self) -> bool {
        let current = file_stamp(&self.path);
        if self.stamp() == current {
            return false;
        }
        let failed_at = self.last_failed_reload_ms.load(Ordering::Acquire);
        if failed_at != 0 && now_ms().saturating_sub(failed_at) < RELOAD_RETRY_INTERVAL_MS {
            return false;
        }
        match self.read_store_file() {
            Ok(loaded) => {
                *self.write_store() = loaded;
                self.verify_cache.clear();
                self.last_used_dirty.store(false, Ordering::Release);
                self.set_stamp(current);
                self.last_failed_reload_ms.store(0, Ordering::Release);
                true
            }
            Err(_error) => {
                self.last_failed_reload_ms
                    .store(now_ms(), Ordering::Release);
                false
            }
        }
    }

    /// 当前内存快照对应的文件指纹。
    fn stamp(&self) -> Option<FileStamp> {
        *self
            .stamp
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 记录本进程刚读入或刚写出的文件指纹。
    fn set_stamp(&self, stamp: Option<FileStamp>) {
        *self
            .stamp
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = stamp;
    }

    /// 签发一把 Key；明文只在返回值里出现一次。
    pub fn create(&self, label: &str) -> Result<IssuedKey, GatewayKeyError> {
        self.create_as(label, &KeyOrigin::cli())
    }

    /// 签发一把 Key，并把来源与发起方写进审计。
    ///
    /// 顺序固定为「先审计、后改状态」：审计写不进去就不签发，避免出现「已生效但无审计」。
    pub fn create_as(&self, label: &str, origin: &KeyOrigin) -> Result<IssuedKey, GatewayKeyError> {
        self.create_as_with_client(label, origin, None)
    }

    /// 同 [`Self::create_as`]，额外记录客户端信息。
    ///
    /// # Errors
    ///
    /// 与 `create_as` 相同。
    pub fn create_as_with_client(
        &self,
        label: &str,
        origin: &KeyOrigin,
        client: Option<&KeyClientInfo>,
    ) -> Result<IssuedKey, GatewayKeyError> {
        let label = label.trim();
        if label.is_empty() {
            return Err(GatewayKeyError::EmptyLabel);
        }
        // 存储文件跨进程共享：先与磁盘对齐，否则本次落盘会用旧快照覆盖别进程刚追加的记录。
        self.reload_if_changed();
        let id = uuid::Uuid::new_v4().to_string();
        let salt = axon_crypto::random_bytes::<SALT_BYTES>()
            .map_err(|_error| GatewayKeyError::Derivation)?;
        let secret = axon_crypto::random_bytes::<SECRET_BYTES>()
            .map_err(|_error| GatewayKeyError::Derivation)?;
        let mut hash = [0_u8; HASH_BYTES];
        pbkdf2_hmac_sha256(&secret, &salt, KEY_HASH_ITERATIONS, &mut hash)?;
        let plaintext = format!(
            "{PLAINTEXT_PREFIX}{id}_{}",
            base64_encode_url(secret.as_slice())
        );
        let record = KeyRecord {
            id: id.clone(),
            label: label.to_owned(),
            salt: base64_encode(salt.as_slice()),
            hash: base64_encode(hash.as_slice()),
            hash_algo: KEY_HASH_ALGO.to_owned(),
            iterations: KEY_HASH_ITERATIONS,
            created_at_ms: now_ms(),
            last_used_at_ms: None,
            revoked_at_ms: None,
            client: client.cloned(),
        };
        self.append_audit("create", &id, label, origin)?;
        let mut store = self.write_store();
        store.records.push(record);
        self.persist(&store)?;
        Ok(IssuedKey {
            id,
            label: label.to_owned(),
            plaintext,
        })
    }

    /// 吊销一把 Key；吊销后立即对下一次鉴权生效，不需要重启。
    pub fn revoke(&self, id: &str) -> Result<(), GatewayKeyError> {
        self.revoke_as(id, &KeyOrigin::cli())
    }

    /// 吊销一把 Key，并把来源与发起方写进审计。
    pub fn revoke_as(&self, id: &str, origin: &KeyOrigin) -> Result<(), GatewayKeyError> {
        let id = id.trim();
        self.reload_if_changed();
        let label = {
            let store = self.read_store();
            let record = store
                .records
                .iter()
                .find(|record| record.id == id)
                .ok_or_else(|| GatewayKeyError::UnknownKey(id.to_owned()))?;
            if record.revoked_at_ms.is_some() {
                return Err(GatewayKeyError::AlreadyRevoked(id.to_owned()));
            }
            record.label.clone()
        };
        self.append_audit("revoke", id, &label, origin)?;
        let mut store = self.write_store();
        let revoked_at = now_ms();
        if let Some(record) = store
            .records
            .iter_mut()
            .find(|record| record.id == id && record.revoked_at_ms.is_none())
        {
            record.revoked_at_ms = Some(revoked_at);
        }
        self.verify_cache.invalidate_key(id);
        self.persist(&store)
    }

    /// 列出未吊销的 Key；已吊销记录只保留在文件里，供审计追溯。
    #[must_use]
    pub fn list(&self) -> Vec<KeySummary> {
        self.reload_if_changed();
        let store = self.read_store();
        store
            .records
            .iter()
            .filter(|record| record.revoked_at_ms.is_none())
            .map(|record| KeySummary {
                id: record.id.clone(),
                label: record.label.clone(),
                created_at_ms: record.created_at_ms,
                last_used_at_ms: record.last_used_at_ms,
                fingerprint: fingerprint(&record.id, &record.hash),
                client: record.client.clone(),
            })
            .collect()
    }

    /// 校验明文；命中给出身份，未命中给出 `None`。
    ///
    /// 热路径在读锁内仅拷贝哈希字符串并立刻放锁，验签缓存命中时不解码盐/摘要、不争抢写锁；
    /// `last_used_at` 内存刷新按 1 秒节流（首次使用立即可见），消除并发突发下的 `RwLock` 写锁护航。
    #[must_use]
    pub fn verify(&self, plaintext: &str) -> Option<KeyIdentity> {
        const LAST_USED_TOUCH_INTERVAL_MS: u64 = 1_000;

        let plaintext = plaintext.trim();
        let (id, encoded_secret) = plaintext.strip_prefix(PLAINTEXT_PREFIX)?.split_once('_')?;
        // CLI 在另一个进程里签发/吊销：先与磁盘对齐，否则新 Key 查不到（401）、吊销也要等重启。
        self.reload_if_changed();
        let (record_id, record_label, record_hash, record_salt, iterations, last_used_at_ms) = {
            let store = self.read_store();
            let record = store.active_record(id)?;
            if record.hash_algo != KEY_HASH_ALGO
                || record.iterations == 0
                || record.iterations > MAX_TRUSTED_ITERATIONS
            {
                return None;
            }
            (
                record.id,
                record.label,
                record.hash,
                record.salt,
                record.iterations,
                record.last_used_at_ms,
            )
        };
        let secret = base64_decode(encoded_secret)?;
        // 命中已验签缓存：记录已确认未吊销且摘要未变，跳过 20 万次 PBKDF2 与 base64 解码。
        if let Some(identity) = self.verify_cache.get(id, &record_hash, &secret) {
            let should_touch = last_used_at_ms
                .is_none_or(|prev| now_ms().saturating_sub(prev) >= LAST_USED_TOUCH_INTERVAL_MS);
            if should_touch {
                self.touch_last_used(id);
            } else {
                self.flush_last_used_if_due();
            }
            return Some(identity);
        }
        let salt = base64_decode(&record_salt)?;
        let hash = base64_decode(&record_hash)?;
        if hash.is_empty() || hash.len() > 64 {
            return None;
        }
        let mut derived = vec![0_u8; hash.len()];
        pbkdf2_hmac_sha256(&secret, &salt, iterations, &mut derived).ok()?;
        if !super::constant_time_equal(&derived, &hash) {
            return None;
        }
        let identity = KeyIdentity {
            id: record_id,
            label: record_label,
        };
        self.verify_cache
            .insert(id, &record_hash, &secret, identity.clone());
        self.touch_last_used(id);
        Some(identity)
    }

    /// 校验指定 ID 的 Key 是否仍处于未吊销激活态。
    #[must_use]
    pub fn is_key_active(&self, id: &str) -> bool {
        let id = id.trim();
        if id.is_empty() {
            return false;
        }
        self.reload_if_changed();
        self.read_store().active_record(id).is_some()
    }

    /// 命中后只改内存并置脏标记；有界地批量落盘。
    fn touch_last_used(&self, id: &str) {
        let touched_at = now_ms();
        // 用 `try_write` 而不是排队：create/revoke 落盘期间持写锁，鉴权路径不许在这里等。
        if let Ok(mut store) = self.inner.try_write()
            && let Some(record) = store
                .records
                .iter_mut()
                .find(|record| record.id == id && record.revoked_at_ms.is_none())
        {
            record.last_used_at_ms = Some(touched_at);
        }
        self.last_used_dirty.store(true, Ordering::Release);
        self.flush_last_used_if_due();
    }

    /// 距上次落盘超过间隔才批量写一次；拿不到读锁直接跳过，绝不阻塞鉴权。
    ///
    /// 通过 `last_flush_ms` 原子 CAS 确保同一刷新窗口内只有一个线程执行落盘，避免高并发
    /// 验签在 Windows 上竞争写入同一个 `.tmp` 临时文件引发共享冲突。
    fn flush_last_used_if_due(&self) {
        if !self.last_used_dirty.load(Ordering::Acquire) {
            return;
        }
        let now = now_ms();
        let previous = self.last_flush_ms.load(Ordering::Acquire);
        if now.saturating_sub(previous) < LAST_USED_FLUSH_INTERVAL_MS {
            return;
        }
        if self
            .last_flush_ms
            .compare_exchange(previous, now, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        // 磁盘可能已被别的进程改写：先对齐再写，绝不用旧快照覆盖刚被追加的记录。
        if self.reload_if_changed() {
            return;
        }
        let Ok(store) = self.inner.try_read() else {
            return;
        };
        if self.write_store_file(&store).is_ok() {
            self.last_used_dirty.store(false, Ordering::Release);
        }
    }

    /// 立即落盘并清脏标记；调用方必须持有读锁或写锁。
    fn persist(&self, store: &KeyStore) -> Result<(), GatewayKeyError> {
        self.write_store_file(store)?;
        self.last_flush_ms.store(now_ms(), Ordering::Release);
        self.last_used_dirty.store(false, Ordering::Release);
        Ok(())
    }

    /// 原子写存储文件：同目录临时文件加改名，避免半截文件。
    fn write_store_file(&self, store: &KeyStore) -> Result<(), GatewayKeyError> {
        let json = serde_json::to_vec_pretty(&store.snapshot())
            .map_err(|_error| GatewayKeyError::Malformed)?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                GatewayKeyError::Storage(format!("{}：{error}", parent.display()))
            })?;
        }
        let temp = self.path.with_extension("json.tmp");
        write_private_file(&temp, &json)?;
        fs::rename(&temp, &self.path).map_err(|error| {
            GatewayKeyError::Storage(format!("{}：{error}", self.path.display()))
        })?;
        enforce_private_permissions(&self.path);
        // 本进程刚写出的文件就是最新版本：指纹跟着更新，下一次请求不必白读一遍。
        self.set_stamp(file_stamp(&self.path));
        Ok(())
    }

    /// 读存储文件；文件不存在等同空库。
    fn read_store_file(&self) -> Result<KeyStore, GatewayKeyError> {
        if !self.path.exists() {
            return Ok(KeyStore::empty());
        }
        let mut file = File::open(&self.path).map_err(|error| {
            GatewayKeyError::Storage(format!("{}：{error}", self.path.display()))
        })?;
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(|error| {
            GatewayKeyError::Storage(format!("{}：{error}", self.path.display()))
        })?;
        // 读盘时兜底收紧一次权限：文件可能被别人放宽过。
        enforce_private_permissions(&self.path);
        if text.trim().is_empty() {
            return Ok(KeyStore::empty());
        }
        let file: KeyStoreFile =
            serde_json::from_str(&text).map_err(|_error| GatewayKeyError::Malformed)?;
        if file.version != STORE_VERSION {
            return Err(GatewayKeyError::Malformed);
        }
        Ok(KeyStore { records: file.keys })
    }

    fn read_store(&self) -> RwLockReadGuard<'_, KeyStore> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write_store(&self) -> RwLockWriteGuard<'_, KeyStore> {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "gateway_keys_tests.rs"]
mod gateway_keys_tests;
