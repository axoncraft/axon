//! Key 吊销：先审计、后改状态，整段处于跨进程写入锁内。
//!
//! 单独成篇的理由与 `gateway_keys_issue`、`gateway_keys_rename` 相同：主库抵着单文件
//! 行数上限，吊销路径自成一段。
//!
//! 跨进程写入锁（`gateway_keys_lock`）覆盖「重载 → 判定 → 审计 → 落盘」整段：两个进程
//! 各持一份快照互相覆盖会把已吊销的 Key 写回可用态。审计先于改状态；落盘失败时把内存
//! 里的吊销时间回滚并让指纹失效，内存不领先磁盘。

use super::gateway_keys_lock;
use super::gateway_keys_primitives::now_ms;
use super::{GatewayKeyError, GatewayKeyStore, KeyOrigin};

impl GatewayKeyStore {
    /// 吊销一把 Key，并把来源与发起方写进审计。
    ///
    /// # Errors
    ///
    /// - `id` 不存在：[`GatewayKeyError::UnknownKey`]。
    /// - 记录已吊销：[`GatewayKeyError::AlreadyRevoked`]。
    /// - 审计不可写：[`GatewayKeyError::Audit`]，记录保持原样。
    /// - 存储不可写：[`GatewayKeyError::Storage`]，内存状态回滚。
    pub fn revoke_as(&self, id: &str, origin: &KeyOrigin) -> Result<(), GatewayKeyError> {
        let id = id.trim();
        let _lock = gateway_keys_lock::acquire(&self.path)?;
        self.reload_if_changed();
        let mut store = self.write_store();
        let label = match store.records.iter().find(|record| record.id == id) {
            Some(record) if record.revoked_at_ms.is_some() => {
                return Err(GatewayKeyError::AlreadyRevoked(id.to_owned()));
            }
            Some(record) => record.label.clone(),
            None => return Err(GatewayKeyError::UnknownKey(id.to_owned())),
        };
        // 审计写在改状态之前：审计不可写就不吊销，不出现「已生效但无审计」。
        self.append_audit("revoke", id, &label, origin)?;
        let Some(record) = store
            .records
            .iter_mut()
            .find(|record| record.id == id && record.revoked_at_ms.is_none())
        else {
            return Err(GatewayKeyError::AlreadyRevoked(id.to_owned()));
        };
        record.revoked_at_ms = Some(now_ms());
        self.verify_cache.invalidate_key(id);
        if let Err(error) = self.persist(&store) {
            // 落盘失败：回滚内存并让指纹失效，下一次请求重读磁盘，内存与磁盘不分叉。
            if let Some(record) = store.records.iter_mut().find(|record| record.id == id) {
                record.revoked_at_ms = None;
            }
            self.set_stamp(None);
            return Err(error);
        }
        Ok(())
    }
}
