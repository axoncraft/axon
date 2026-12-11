//! Key 签发：把客户端信息与设备标签/型号一次性写进新记录。
//!
//! 单独成篇的理由与 `gateway_keys_audit`、`gateway_keys_rename` 相同：主库抵着单文件
//! 行数上限，签发路径自成一段，也避免「谁把设备字段写进存储」散落在多处。
//!
//! 设备字段只由配对签发写入，CLI 签发与普通管理面签发一律保持缺省（不落盘）。它们不是
//! 秘密，只是给密钥列表提供来源设备的人眼识别信息，因此与 `label` 一样不做加密处理。

use super::gateway_keys_lock;
use super::gateway_keys_primitives::{
    base64_encode, base64_encode_url, now_ms, pbkdf2_hmac_sha256,
};
use super::{
    GatewayKeyError, GatewayKeyStore, HASH_BYTES, IssuedKey, KEY_HASH_ALGO, KEY_HASH_ITERATIONS,
    KeyClientInfo, KeyOrigin, KeyRecord, PLAINTEXT_PREFIX, SALT_BYTES, SECRET_BYTES,
};

impl GatewayKeyStore {
    /// 签发一把 Key，并记录客户端信息与设备标签/型号。
    ///
    /// 顺序固定为「先审计、后改状态」：审计写不进去就不签发，避免出现「已生效但无审计」。
    ///
    /// # Errors
    ///
    /// - 标签为空：[`GatewayKeyError::EmptyLabel`]。
    /// - 随机源或派生参数不可用：[`GatewayKeyError::Derivation`]。
    /// - 审计不可写：[`GatewayKeyError::Audit`]。
    /// - 存储不可写：[`GatewayKeyError::Storage`]。
    pub fn create_as_with_device(
        &self,
        label: &str,
        origin: &KeyOrigin,
        client: Option<&KeyClientInfo>,
        device_tag: Option<&str>,
        device_model: Option<&str>,
    ) -> Result<IssuedKey, GatewayKeyError> {
        let label = label.trim();
        if label.is_empty() {
            return Err(GatewayKeyError::EmptyLabel);
        }
        // 派生与随机数生成不依赖共享状态，先在锁外完成：PBKDF2 迭代 20 万次，放在锁内
        // 会白白拉长跨进程锁的持有时间。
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
            device_tag: normalize_device_text(device_tag),
            device_model: normalize_device_text(device_model),
        };
        // 跨进程写入锁只覆盖「重载 → 审计 → 落盘」：两个进程各持旧快照互相覆盖会把
        // 对端刚签发的记录整体抹掉。
        let _lock = gateway_keys_lock::acquire(&self.path)?;
        self.reload_if_changed();
        self.append_audit("create", &id, label, origin)?;
        let mut store = self.write_store();
        store.records.push(record);
        if let Err(error) = self.persist(&store) {
            // 落盘失败：把刚 push 的记录移除并让指纹失效，不留「内存可用、磁盘没有」的 Key。
            store.records.retain(|record| record.id != id);
            self.set_stamp(None);
            return Err(error);
        }
        Ok(IssuedKey {
            id,
            label: label.to_owned(),
            plaintext,
        })
    }
}

/// 设备字段归一：裁掉两端空白，空白串按「未上报」处理，不落一个空字符串。
///
/// 长度上限与控制字符检查与移动端采集口径一致：服务端不假设客户端一定做过校验，
/// 超限或带控制字符的值按「未上报」处理，绝不原样进存储与列表渲染。
fn normalize_device_text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty() && text.chars().count() <= MAX_DEVICE_TEXT_CHARS)
        .filter(|text| !text.chars().any(char::is_control))
        .map(str::to_owned)
}

/// 设备字段的最大字符数；与移动端 `device_facts::MAX_FACT_CHARS` 同档。
const MAX_DEVICE_TEXT_CHARS: usize = 64;

#[cfg(test)]
mod tests {
    use super::super::{
        DEFAULT_KEY_STORE_RELATIVE_PATH, GatewayKeyStore, KeyClientInfo, KeyOrigin,
    };
    use std::path::Path;

    /// 读存储文件并解析成 JSON，用于断言落盘形态。
    fn read_store_json(root: &Path) -> serde_json::Value {
        let path = root.join(DEFAULT_KEY_STORE_RELATIVE_PATH);
        let text = std::fs::read_to_string(path).expect("读取存储文件");
        serde_json::from_str(&text).expect("解析存储文件")
    }

    #[test]
    fn pairing_issue_writes_device_tag_and_model_into_record_and_summary() {
        let root = tempfile::tempdir().expect("临时运行时根");
        let store = GatewayKeyStore::open(root.path()).expect("打开存储");
        let client = KeyClientInfo {
            platform: Some("android".to_owned()),
            os_version: Some("14".to_owned()),
            app_version: Some("1.2.3".to_owned()),
        };
        let issued = store
            .create_as_with_device(
                "客厅平板",
                &KeyOrigin::cli(),
                Some(&client),
                Some("  书房平板  "),
                Some(" MatePad 11 "),
            )
            .expect("签发");

        // 落盘：设备字段与客户端信息都在，且两端空白已裁剪。
        let record = read_store_json(root.path())["keys"][0].clone();
        assert_eq!(record["deviceTag"], "书房平板");
        assert_eq!(record["deviceModel"], "MatePad 11");
        assert_eq!(record["label"], "客厅平板", "Key 标签不随设备字段变化");

        // 列表摘要必须把两项设备信息一并返回。
        let listed = store.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].device_tag.as_deref(), Some("书房平板"));
        assert_eq!(listed[0].device_model.as_deref(), Some("MatePad 11"));
        assert_eq!(listed[0].label, issued.label);
        assert_eq!(listed[0].client, Some(client));
    }

    #[test]
    fn blank_device_fields_are_treated_as_not_reported() {
        let root = tempfile::tempdir().expect("临时运行时根");
        let store = GatewayKeyStore::open(root.path()).expect("打开存储");
        let issued = store
            .create_as_with_device("空白设备", &KeyOrigin::cli(), None, Some("   "), Some(""))
            .expect("签发");

        let listed = store.list();
        assert_eq!(listed[0].id, issued.id);
        assert_eq!(listed[0].device_tag, None);
        assert_eq!(listed[0].device_model, None);
        let text = std::fs::read_to_string(root.path().join(DEFAULT_KEY_STORE_RELATIVE_PATH))
            .expect("读取存储文件");
        assert!(!text.contains("deviceTag"), "缺省设备字段不应落盘：{text}");
        assert!(
            !text.contains("deviceModel"),
            "缺省设备字段不应落盘：{text}"
        );
    }

    #[test]
    fn plain_create_leaves_device_fields_absent() {
        let root = tempfile::tempdir().expect("临时运行时根");
        let store = GatewayKeyStore::open(root.path()).expect("打开存储");
        let issued = store.create("CLI 签发").expect("签发");
        let listed = store.list();
        assert_eq!(listed[0].id, issued.id);
        assert_eq!(listed[0].device_tag, None);
        assert_eq!(listed[0].device_model, None);
    }
}
