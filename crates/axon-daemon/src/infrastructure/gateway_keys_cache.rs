//! 多 Key 验签的进程内安全缓存。
//!
//! 为什么需要：每把 Key 落盘采用 20 万次 PBKDF2-HMAC-SHA256，防止离线撞库；但移动端
//! 与外部客户端的每一个 HTTP/WS 请求都会携带同一把已签发 Key，若每次请求都重算
//! 20 万次迭代，单请求仅鉴权就会吃掉数百毫秒，并发轮询直接把所有接口拖进秒级。
//!
//! 安全口径（不可退让）：
//! 1. **进程内绝不存明文**：启动时生成 32 字节进程级随机盐 `pepper`（永不落盘），
//!    缓存键只保留 `(key_id, stored_hash, SHA-256(pepper || secret))`；即使内存转储也
//!    无法还原明文，且结构不实现暴露摘要的 `Debug`。
//! 2. **吊销与重载零窗口生效**：调用方必须在校验 `active_record(id)`（确认未吊销且
//!    拿到当前 `record.hash`）之后才查缓存；`revoke` / `reload` / 磁盘变更重载都会
//!    主动清空对应条目。
//! 3. **错密文不入库**：只有完整 PBKDF2 常数时间校验通过的凭据才写入缓存；容量与 TTL
//!    均有硬上界，防止内存无界增长。

use std::collections::HashMap;
use std::sync::RwLock;

use sha2::{Digest as _, Sha256};

use super::KeyIdentity;
use super::gateway_keys_primitives::now_ms;

/// 进程内最多缓存多少条已验签 Key 记录。
const MAX_VERIFY_CACHE_ENTRIES: usize = 64;
/// 缓存条目存活时间（10 分钟）：超期后重新做一次 PBKDF2 校验。
const VERIFY_CACHE_TTL_MS: u64 = 10 * 60 * 1000;

/// 缓存键：不含明文，仅含 Key 标识、当前落盘摘要与加进程随机盐的密文指纹。
#[derive(Clone, PartialEq, Eq, Hash)]
struct VerifyCacheKey {
    key_id: String,
    stored_hash: String,
    secret_digest: [u8; 32],
}

/// 缓存值：已认证身份与过期时刻。
#[derive(Clone)]
struct CachedVerification {
    identity: KeyIdentity,
    expires_at_ms: u64,
}

/// 有界 + TTL 的已验签缓存。
pub(super) struct KeyVerifyCache {
    pepper: [u8; 32],
    entries: RwLock<HashMap<VerifyCacheKey, CachedVerification>>,
}

impl KeyVerifyCache {
    /// 创建空缓存；随机盐无法获取时使用非零回退种子，避免缓存失效阻塞启动。
    pub(super) fn new() -> Self {
        let pepper = axon_crypto::random_bytes::<32>().unwrap_or_else(|_| {
            // 极端环境下 CSPRNG 不可用时用时刻 + 地址混合生成进程级盐。
            let mut hasher = Sha256::new();
            hasher.update(now_ms().to_le_bytes());
            hasher.update(std::process::id().to_le_bytes());
            let digest = hasher.finalize();
            let mut fallback = [0_u8; 32];
            fallback.copy_from_slice(&digest);
            fallback
        });
        Self {
            pepper,
            entries: RwLock::new(HashMap::new()),
        }
    }

    /// 构造无明文缓存键。
    fn cache_key(&self, key_id: &str, stored_hash: &str, secret: &[u8]) -> VerifyCacheKey {
        let mut hasher = Sha256::new();
        hasher.update(self.pepper);
        hasher.update([0_u8]);
        hasher.update(key_id.as_bytes());
        hasher.update([0_u8]);
        hasher.update(secret);
        let digest = hasher.finalize();
        let mut secret_digest = [0_u8; 32];
        secret_digest.copy_from_slice(&digest);
        VerifyCacheKey {
            key_id: key_id.to_owned(),
            stored_hash: stored_hash.to_owned(),
            secret_digest,
        }
    }

    /// 命中未过期条目则返回已认证身份；热路径仅持读锁。
    pub(super) fn get(
        &self,
        key_id: &str,
        stored_hash: &str,
        secret: &[u8],
    ) -> Option<KeyIdentity> {
        let key = self.cache_key(key_id, stored_hash, secret);
        let now = now_ms();
        let entries = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cached = entries.get(&key)?;
        if now >= cached.expires_at_ms {
            return None;
        }
        Some(cached.identity.clone())
    }

    /// 写入已通过完整 PBKDF2 校验的身份；满容时先清过期条目，仍满则淘汰最早过期的条目。
    pub(super) fn insert(
        &self,
        key_id: &str,
        stored_hash: &str,
        secret: &[u8],
        identity: KeyIdentity,
    ) {
        let key = self.cache_key(key_id, stored_hash, secret);
        let now = now_ms();
        let expires_at_ms = now.saturating_add(VERIFY_CACHE_TTL_MS);
        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !entries.contains_key(&key) && entries.len() >= MAX_VERIFY_CACHE_ENTRIES {
            entries.retain(|_, value| now < value.expires_at_ms);
            if entries.len() >= MAX_VERIFY_CACHE_ENTRIES
                && let Some(oldest_key) = entries
                    .iter()
                    .min_by_key(|(_, value)| value.expires_at_ms)
                    .map(|(candidate, _)| candidate.clone())
            {
                entries.remove(&oldest_key);
            }
        }
        entries.insert(
            key,
            CachedVerification {
                identity,
                expires_at_ms,
            },
        );
    }

    /// 吊销单个 Key 时立刻移除其全部缓存条目。
    pub(super) fn invalidate_key(&self, key_id: &str) {
        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.retain(|key, _| key.key_id != key_id);
    }

    /// 改名后同步缓存里的身份标签：缓存键（id/摘要/密文指纹）全不变，只换展示标签。
    ///
    /// 相比整体失效，这里不触发下一次请求重算 PBKDF2：改名是低频管理动作，但并发请求
    /// 在同一把 Key 上都命中同一批条目，失效会让整批请求同时撞进 20 万次派生。
    pub(super) fn relabel_key(&self, key_id: &str, label: &str) {
        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (key, cached) in entries.iter_mut() {
            if key.key_id == key_id {
                cached.identity.label = label.to_owned();
            }
        }
    }

    /// 磁盘重载后整体清空缓存，避免外部替换/吊销残留旧状态。
    pub(super) fn clear(&self) {
        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.clear();
    }

    /// 当前缓存条目数；仅单测断言使用。
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::super::GatewayKeyStore;

    #[test]
    fn cache_hits_after_first_verify_and_invalidates_on_revoke_or_reload() {
        let root = tempfile::tempdir().expect("临时运行时根");
        let store = GatewayKeyStore::open(root.path()).expect("打开存储");
        let issued = store.create("移动客户端").expect("签发");
        assert_eq!(store.verify_cache.len(), 0);

        let first = store.verify(&issued.plaintext).expect("首次验签应通过");
        assert_eq!(first.id, issued.id);
        assert_eq!(store.verify_cache.len(), 1, "首次验签后必须写入缓存");

        // 错密文不命中缓存，也不会写进缓存。
        // 必须改到真正影响解码字节的位置：末字符的低位是 base64 冗余位，
        // 换成同高位字符会解码出完全相同的 secret（2026-12-11 CI 就栽在这里）。
        let secret_start = issued
            .plaintext
            .rfind('_')
            .map(|index| index + 1)
            .expect("明文含分隔符");
        let mut tampered = issued.plaintext.clone();
        let original = tampered.as_bytes()[secret_start];
        let replacement = if original == b'A' { "B" } else { "A" };
        tampered.replace_range(secret_start..secret_start + 1, replacement);
        assert!(store.verify(&tampered).is_none());
        assert_eq!(store.verify_cache.len(), 1);

        // 第二次命中缓存，无需重复执行 20 万次 PBKDF2。
        let started = std::time::Instant::now();
        let second = store.verify(&issued.plaintext).expect("二次验签应命中缓存");
        let elapsed = started.elapsed();
        assert_eq!(second, first);
        assert!(
            elapsed.as_millis() < 20,
            "命中缓存的验签应在毫秒级完成，实际 {}ms",
            elapsed.as_millis()
        );

        // 进程内吊销立即清缓存。
        store.revoke(&issued.id).expect("吊销");
        assert_eq!(store.verify_cache.len(), 0);
        assert!(store.verify(&issued.plaintext).is_none());
    }

    #[test]
    fn rename_relabels_cached_identity_without_dropping_it() {
        let root = tempfile::tempdir().expect("临时运行时根");
        let store = GatewayKeyStore::open(root.path()).expect("打开存储");
        let issued = store.create("改名前").expect("签发");

        assert_eq!(
            store.verify(&issued.plaintext).expect("首次验签").label,
            "改名前"
        );
        assert_eq!(store.verify_cache.len(), 1, "首次验签后应写入缓存");

        store.rename(&issued.id, "改名后").expect("改名");
        // 改名只换缓存里的标签，不清条目：下一次鉴权直接命中，不必重算 PBKDF2。
        assert_eq!(store.verify_cache.len(), 1, "改名不得清空验签缓存");
        let relabeled = store.verify(&issued.plaintext).expect("改名后仍应通过");
        assert_eq!(relabeled.id, issued.id, "身份标识不变");
        assert_eq!(relabeled.label, "改名后", "缓存里的标签跟随改名");
    }

    #[test]
    fn cross_process_revoke_invalidates_cached_verification_immediately() {
        let root = tempfile::tempdir().expect("临时运行时根");
        let daemon_store = GatewayKeyStore::open(root.path()).expect("daemon 句柄");
        let cli_store = GatewayKeyStore::open(root.path()).expect("cli 句柄");
        let issued = cli_store.create("跨进程测试").expect("CLI 签发");

        assert!(daemon_store.verify(&issued.plaintext).is_some());
        assert_eq!(daemon_store.verify_cache.len(), 1);

        // 另一个进程通过 CLI 吊销后，daemon 句柄下一次 verify 必须立刻拒绝并清缓存。
        cli_store.revoke(&issued.id).expect("CLI 吊销");
        assert!(daemon_store.verify(&issued.plaintext).is_none());
        assert_eq!(daemon_store.verify_cache.len(), 0);
    }
}
