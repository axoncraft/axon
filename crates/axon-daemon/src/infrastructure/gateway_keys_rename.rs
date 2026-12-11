//! Key 原地改名：只改 `label`，身份与鉴权摘要一律不动。
//!
//! 为什么不走「吊销重建」：明文只在签发回执里出现一次，重建等于让所有在用设备重新配对。
//! 因此改名只落在 `label` 这一个非秘密字段上，`id`、指纹（由 `id` 与摘要派生）、
//! `created_at`、`revoked_at`、客户端信息与 PBKDF2 摘要全部原样保留，鉴权结果与审计链条不变。
//! 单独成篇的理由与 `gateway_keys_audit` 相同：主库已经抵着单文件行数上限。
//!
//! 已吊销的记录不参与改名：它在管理面已经不可见，改动它只会让列表与审计分叉。
//!
//! 顺序固定为「锁 → 重载 → 写锁内复核 → 审计 → 改状态 → 落盘」：复核与审计都在持有
//! 写锁时完成，并发吊销不会留下「审计说改了、记录没改」的条目；落盘失败时标签与缓存
//! 一并回滚。

use super::gateway_keys_lock;
use super::{GatewayKeyError, GatewayKeyStore, KeyOrigin};

impl GatewayKeyStore {
    /// 按 `id` 原地改名；只改 `label`。
    ///
    /// # Errors
    ///
    /// - 标签为空：[`GatewayKeyError::EmptyLabel`]。
    /// - `id` 不存在：[`GatewayKeyError::UnknownKey`]。
    /// - 记录已吊销：[`GatewayKeyError::AlreadyRevoked`]，记录保持原样。
    pub fn rename(&self, id: &str, label: &str) -> Result<(), GatewayKeyError> {
        self.rename_as(id, label, &KeyOrigin::cli())
    }

    /// 同 [`Self::rename`]，并把来源与发起方写进审计。
    ///
    /// 顺序固定为「锁 → 重载 → 写锁内复核 → 审计 → 改状态」，审计写不进去就不改名，
    /// 不出现「已改名但无审计」；标签未变化时直接成功，不写审计也不重写整库。
    ///
    /// # Errors
    ///
    /// 与 [`Self::rename`] 相同；另外审计不可写时返回 [`GatewayKeyError::Audit`]。
    pub fn rename_as(
        &self,
        id: &str,
        label: &str,
        origin: &KeyOrigin,
    ) -> Result<(), GatewayKeyError> {
        let id = id.trim();
        let label = label.trim();
        if label.is_empty() {
            return Err(GatewayKeyError::EmptyLabel);
        }
        // 跨进程写入锁覆盖「重载 → 复核 → 审计 → 落盘」整段：两个进程各持旧快照互相覆盖
        // 会把对端刚写入的吊销/签发整体抹掉。
        let _lock = gateway_keys_lock::acquire(&self.path)?;
        self.reload_if_changed();
        let mut store = self.write_store();
        // 判定放在写锁内：复核之后到落盘之前，别处不可能再改这条记录。
        let previous_label = match store.records.iter().find(|record| record.id == id) {
            Some(record) if record.revoked_at_ms.is_some() => {
                return Err(GatewayKeyError::AlreadyRevoked(id.to_owned()));
            }
            Some(record) => record.label.clone(),
            None => return Err(GatewayKeyError::UnknownKey(id.to_owned())),
        };
        if previous_label == label {
            // 幂等：标签没有变化，不写审计也不重写整库。
            return Ok(());
        }
        // 审计写在改状态之前：审计不可写就不改名，不出现「已改但无审计」。
        self.append_audit("rename", id, label, origin)?;
        let Some(record) = store.records.iter_mut().find(|record| record.id == id) else {
            return Err(GatewayKeyError::UnknownKey(id.to_owned()));
        };
        // 只动 label：盐、摘要、算法、迭代次数、创建时间、吊销时间与客户端信息保持原值。
        record.label = label.to_owned();
        // 缓存里带着旧标签：换标签即可，不必清条目让下一次鉴权重算 PBKDF2。
        self.verify_cache.relabel_key(id, label);
        if let Err(error) = self.persist(&store) {
            // 落盘失败：标签与缓存一并回滚，内存不领先磁盘。
            if let Some(record) = store.records.iter_mut().find(|record| record.id == id) {
                record.label = previous_label.clone();
            }
            self.verify_cache.relabel_key(id, &previous_label);
            self.set_stamp(None);
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::super::{
        DEFAULT_KEY_STORE_RELATIVE_PATH, GatewayKeyError, GatewayKeyStore, KEY_HASH_ALGO,
        KEY_HASH_ITERATIONS, KeyClientInfo, KeyIdentity, KeyOrigin, PLAINTEXT_PREFIX,
    };

    /// 存储文件路径（运行时根下的默认位置）。
    fn store_file(root: &Path) -> std::path::PathBuf {
        root.join(DEFAULT_KEY_STORE_RELATIVE_PATH)
    }

    /// 读存储文件并解析成 JSON，用于断言落盘形态。
    fn read_store_json(root: &Path) -> serde_json::Value {
        let text = std::fs::read_to_string(store_file(root)).expect("读取存储文件");
        serde_json::from_str(&text).expect("解析存储文件")
    }

    /// 改写存储文件：模拟配对层写入的设备字段与旧版本文件。
    fn rewrite_store_json(root: &Path, mutate: impl FnOnce(&mut serde_json::Value)) {
        let mut value = read_store_json(root);
        mutate(&mut value);
        std::fs::write(
            store_file(root),
            serde_json::to_string_pretty(&value).expect("序列化存储文件"),
        )
        .expect("写回存储文件");
    }

    /// 明文里的秘密部分：前缀与 `id` 之后的全部内容。
    fn secret_of(plaintext: &str) -> &str {
        plaintext
            .strip_prefix(PLAINTEXT_PREFIX)
            .and_then(|rest| rest.split_once('_'))
            .map(|(_id, secret)| secret)
            .expect("明文形如 前缀 + id + 下划线 + 秘密")
    }

    #[test]
    fn legacy_store_file_without_device_fields_still_loads() {
        let root = tempfile::tempdir().expect("临时运行时根");
        let store = GatewayKeyStore::open(root.path()).expect("打开存储");
        let issued = store.create("旧版文件").expect("签发");
        let before = store.list().into_iter().next().expect("列表里应有一条记录");

        // 还原成旧版落盘形态：只有最初的 7 个字段，没有 client、没有设备字段、没有可选时间。
        let record = read_store_json(root.path())["keys"][0].clone();
        let legacy = serde_json::json!({
            "version": 1,
            "keys": [{
                "id": record["id"],
                "label": record["label"],
                "salt": record["salt"],
                "hash": record["hash"],
                "hashAlgo": record["hashAlgo"],
                "iterations": record["iterations"],
                "createdAtMs": record["createdAtMs"],
            }]
        });
        std::fs::write(
            store_file(root.path()),
            serde_json::to_string_pretty(&legacy).expect("序列化旧版文件"),
        )
        .expect("写回旧版文件");

        let reopened = GatewayKeyStore::open(root.path()).expect("旧版文件必须仍可读取");
        let listed = reopened.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, issued.id);
        assert_eq!(listed[0].label, "旧版文件");
        assert_eq!(listed[0].created_at_ms, before.created_at_ms);
        assert_eq!(listed[0].fingerprint, before.fingerprint, "旧数据指纹不变");
        assert_eq!(listed[0].client, None, "旧数据没有客户端信息");
        assert_eq!(
            reopened.verify(&issued.plaintext),
            Some(KeyIdentity {
                id: issued.id.clone(),
                label: "旧版文件".to_owned(),
            })
        );

        // 旧数据改名同样是原地改：身份不变，且不凭空补出 deviceTag / deviceModel。
        reopened.rename(&issued.id, "旧版改名").expect("旧数据改名");
        assert_eq!(
            reopened.verify(&issued.plaintext),
            Some(KeyIdentity {
                id: issued.id.clone(),
                label: "旧版改名".to_owned(),
            })
        );
        let text = std::fs::read_to_string(store_file(root.path())).expect("读取存储文件");
        assert!(!text.contains("deviceTag"), "缺省设备字段不应落盘：{text}");
        assert!(
            !text.contains("deviceModel"),
            "缺省设备字段不应落盘：{text}"
        );
    }

    #[test]
    fn rename_keeps_identity_fingerprint_and_credentials() {
        let root = tempfile::tempdir().expect("临时运行时根");
        let store = GatewayKeyStore::open(root.path()).expect("打开存储");
        let client = KeyClientInfo {
            platform: Some("android".to_owned()),
            os_version: Some("14".to_owned()),
            app_version: Some("1.2.3".to_owned()),
        };
        let issued = store
            .create_as_with_client("客厅平板", &KeyOrigin::cli(), Some(&client))
            .expect("签发");
        let before = store.list().into_iter().next().expect("列表里应有一条记录");

        // 设备字段由配对层写入；本任务只做存储层，写入后必须原样保留。
        rewrite_store_json(root.path(), |value| {
            let record = &mut value["keys"][0];
            record["deviceTag"] = serde_json::json!("客厅平板");
            record["deviceModel"] = serde_json::json!("MatePad 11");
        });
        store.reload().expect("重新载入");
        let stored_before = read_store_json(root.path())["keys"][0].clone();

        store.rename(&issued.id, "  平板二号  ").expect("原地改名");

        let after = store.list().into_iter().next().expect("列表里应有一条记录");
        assert_eq!(after.id, issued.id, "id 必须原样保留");
        assert_eq!(after.label, "平板二号", "标签两端空白应被裁剪");
        assert_eq!(
            after.created_at_ms, before.created_at_ms,
            "创建时间不得变化"
        );
        assert_eq!(
            after.fingerprint, before.fingerprint,
            "指纹由 id 与摘要派生，改名后不得变化"
        );
        assert_eq!(after.client, Some(client), "客户端信息必须原样保留");

        // 鉴权摘要没动：原明文仍然命中，只是身份里的标签变成新值。
        assert_eq!(
            store.verify(&issued.plaintext),
            Some(KeyIdentity {
                id: issued.id.clone(),
                label: "平板二号".to_owned(),
            })
        );

        // 落盘复核：盐、摘要、算法、迭代次数与设备字段逐项比对。
        let stored_after = read_store_json(root.path())["keys"][0].clone();
        assert_eq!(stored_after["salt"], stored_before["salt"], "盐不得变化");
        assert_eq!(stored_after["hash"], stored_before["hash"], "摘要不得变化");
        assert_eq!(stored_after["hashAlgo"], KEY_HASH_ALGO);
        assert_eq!(
            stored_after["iterations"].as_u64(),
            Some(u64::from(KEY_HASH_ITERATIONS)),
            "迭代次数不得变化"
        );
        assert_eq!(stored_after["deviceTag"], "客厅平板");
        assert_eq!(stored_after["deviceModel"], "MatePad 11");
        assert!(
            stored_after["revokedAtMs"].is_null(),
            "改名绝不吊销 Key：{stored_after}"
        );

        // 改名留审计，且审计里不出现明文。
        let audit = std::fs::read_to_string(root.path().join("data/logs/gateway-keys-audit.jsonl"))
            .expect("读取审计日志");
        assert!(audit.contains("\"action\":\"rename\""), "{audit}");
        assert!(
            !audit.contains(secret_of(&issued.plaintext)),
            "审计不得记录明文"
        );

        // 空标签与不存在的 id 一律拒绝，且不改动已有记录。
        assert_eq!(
            store.rename(&issued.id, "   "),
            Err(GatewayKeyError::EmptyLabel)
        );
        assert_eq!(
            store.rename("不存在的 id", "随便"),
            Err(GatewayKeyError::UnknownKey("不存在的 id".to_owned()))
        );
        assert_eq!(
            store.list().into_iter().next().expect("记录仍在").label,
            "平板二号"
        );
    }

    #[test]
    fn rename_rejects_revoked_key_and_leaves_it_untouched() {
        let root = tempfile::tempdir().expect("临时运行时根");
        let store = GatewayKeyStore::open(root.path()).expect("打开存储");
        let issued = store.create("待吊销").expect("签发");
        store.revoke(&issued.id).expect("吊销");
        let revoked_at = read_store_json(root.path())["keys"][0]["revokedAtMs"].clone();
        assert!(!revoked_at.is_null(), "吊销时间必须立即落盘");

        assert_eq!(
            store.rename(&issued.id, "改名试试"),
            Err(GatewayKeyError::AlreadyRevoked(issued.id.clone())),
            "已吊销的 Key 不允许改名"
        );

        let record = read_store_json(root.path())["keys"][0].clone();
        assert_eq!(record["label"], "待吊销", "已吊销记录的标签不得被改动");
        assert_eq!(record["revokedAtMs"], revoked_at, "吊销时间不得变化");
        assert!(store.list().is_empty(), "已吊销记录仍不出现在列表里");
        assert_eq!(store.verify(&issued.plaintext), None, "吊销后不得再通过");

        // 被拒绝的改名不写审计：审计里不能出现一次没生效的改名。
        let audit = std::fs::read_to_string(root.path().join("data/logs/gateway-keys-audit.jsonl"))
            .expect("读取审计日志");
        assert!(!audit.contains("\"action\":\"rename\""), "{audit}");
    }

    #[test]
    fn rename_is_idempotent_and_audits_only_real_changes() {
        let root = tempfile::tempdir().expect("临时运行时根");
        let store = GatewayKeyStore::open(root.path()).expect("打开存储");
        let issued = store.create("原名").expect("签发");

        store.rename(&issued.id, "新名").expect("首次改名");
        let audit_path = root.path().join("data/logs/gateway-keys-audit.jsonl");
        let after_first = std::fs::read_to_string(&audit_path).expect("读取审计日志");
        assert_eq!(
            after_first.matches("\"action\":\"rename\"").count(),
            1,
            "首次改名写一条审计：{after_first}"
        );

        // 同标签重试：幂等成功，不重复写审计、也不重写整库。
        let stamp_before = std::fs::metadata(store_file(root.path()))
            .and_then(|meta| meta.modified())
            .expect("存储文件时间戳");
        store.rename(&issued.id, "新名").expect("同标签重试");
        let after_second = std::fs::read_to_string(&audit_path).expect("读取审计日志");
        assert_eq!(
            after_second.matches("\"action\":\"rename\"").count(),
            1,
            "同标签重试不得重复写审计：{after_second}"
        );
        let stamp_after = std::fs::metadata(store_file(root.path()))
            .and_then(|meta| meta.modified())
            .expect("存储文件时间戳");
        assert_eq!(stamp_before, stamp_after, "同标签重试不得重写存储文件");
    }
}
