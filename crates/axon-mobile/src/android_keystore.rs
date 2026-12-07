//! 移动端系统凭据库端口（WBS 6.1.2 Android Keystore 接入）。
//!
//! 凭据明文永不写入状态文件：Android 上经 `AxonKeyStore` 使用硬件/系统
//! AndroidKeyStore AES-256-GCM 密钥加密落于私有 `SharedPreferences`；
//! 非 Android 平台在接入原生 Keychain 前显式回报不可用，驱动内核降级为 `SessionOnly`。

use axon_client_core::connection::secret_store::{SecretStorePort, SecretStoreStatus};

/// 移动端系统凭据库实现。
#[derive(Debug, Default)]
pub struct MobileKeyStorePort;

impl MobileKeyStorePort {
    /// 构造移动端凭据库适配器。
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[cfg(target_os = "android")]
mod platform {
    use axon_client_core::connection::secret_store::SecretStoreStatus;
    use jni::objects::{JString, JValue};

    use crate::android_tls;

    pub fn probe_status() -> SecretStoreStatus {
        let outcome = android_tls::with_android_bridge(|env, handles| {
            let value = env.call_static_method(
                &handles.keystore_class,
                jni::jni_str!("isAvailable"),
                jni::jni_sig!("(Landroid/content/Context;)Z"),
                &[JValue::Object(handles.app_context.as_ref())],
            )?;
            value.z()
        });
        match outcome {
            Ok(true) => SecretStoreStatus::Available,
            Ok(false) => SecretStoreStatus::Unavailable {
                reason: "当前设备 AndroidKeyStore 不可用，云档案凭据仅在本次会话内保留".to_owned(),
            },
            Err(reason) => SecretStoreStatus::Unavailable { reason },
        }
    }

    pub fn store_secret(key_id: &str, secret: &str) -> Result<(), String> {
        let ok = android_tls::with_android_bridge(|env, handles| {
            let j_key = env.new_string(key_id)?;
            let j_secret = env.new_string(secret)?;
            let value = env.call_static_method(
                &handles.keystore_class,
                jni::jni_str!("store"),
                jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Z"),
                &[
                    JValue::Object(handles.app_context.as_ref()),
                    JValue::Object(j_key.as_ref()),
                    JValue::Object(j_secret.as_ref()),
                ],
            )?;
            value.z()
        })
        .map_err(|_| "写入 AndroidKeyStore 凭据失败".to_owned())?;
        if ok {
            Ok(())
        } else {
            Err("AndroidKeyStore 拒绝写入凭据".to_owned())
        }
    }

    pub fn load_secret(key_id: &str) -> Result<Option<String>, String> {
        android_tls::with_android_bridge(|env, handles| {
            let j_key = env.new_string(key_id)?;
            let value = env.call_static_method(
                &handles.keystore_class,
                jni::jni_str!("load"),
                jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;"),
                &[
                    JValue::Object(handles.app_context.as_ref()),
                    JValue::Object(j_key.as_ref()),
                ],
            )?;
            let obj = value.l()?;
            if obj.is_null() {
                return Ok(None);
            }
            let j_str = env.cast_local::<JString>(obj)?;
            let decoded = j_str.try_to_string(env)?;
            Ok(Some(decoded))
        })
        .map_err(|_| "读取 AndroidKeyStore 凭据失败".to_owned())
    }

    pub fn delete_secret(key_id: &str) -> Result<(), String> {
        let ok = android_tls::with_android_bridge(|env, handles| {
            let j_key = env.new_string(key_id)?;
            let value = env.call_static_method(
                &handles.keystore_class,
                jni::jni_str!("delete"),
                jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Z"),
                &[
                    JValue::Object(handles.app_context.as_ref()),
                    JValue::Object(j_key.as_ref()),
                ],
            )?;
            value.z()
        })
        .map_err(|_| "删除 AndroidKeyStore 凭据失败".to_owned())?;
        if ok {
            Ok(())
        } else {
            Err("删除 AndroidKeyStore 凭据失败".to_owned())
        }
    }
}

#[cfg(not(target_os = "android"))]
mod platform {
    use axon_client_core::connection::secret_store::SecretStoreStatus;

    const NON_ANDROID_REASON: &str = "当前宿主尚未接入系统凭据库，云档案凭据仅在本次会话内保留";

    pub fn probe_status() -> SecretStoreStatus {
        SecretStoreStatus::Unavailable {
            reason: NON_ANDROID_REASON.to_owned(),
        }
    }

    pub fn store_secret(_key_id: &str, _secret: &str) -> Result<(), String> {
        Err(NON_ANDROID_REASON.to_owned())
    }

    pub fn load_secret(_key_id: &str) -> Result<Option<String>, String> {
        Err(NON_ANDROID_REASON.to_owned())
    }

    pub fn delete_secret(_key_id: &str) -> Result<(), String> {
        Err(NON_ANDROID_REASON.to_owned())
    }
}

impl SecretStorePort for MobileKeyStorePort {
    fn status(&self) -> SecretStoreStatus {
        platform::probe_status()
    }

    fn store(&self, key_id: &str, secret: &str) -> Result<(), String> {
        platform::store_secret(key_id, secret)
    }

    fn load(&self, key_id: &str) -> Result<Option<String>, String> {
        platform::load_secret(key_id)
    }

    fn delete(&self, key_id: &str) -> Result<(), String> {
        platform::delete_secret(key_id)
    }
}

#[cfg(test)]
mod tests {
    use axon_client_core::connection::secret_store::{SecretStorePort, SecretStoreStatus};

    use super::MobileKeyStorePort;

    #[test]
    fn non_android_mobile_port_reports_unavailable_without_leaking_secret() {
        let port = MobileKeyStorePort::new();
        assert!(matches!(
            port.status(),
            SecretStoreStatus::Unavailable { .. }
        ));
        let err = port
            .store("profile-1", "sk-secret-value-never-echo")
            .unwrap_err();
        assert!(!err.contains("sk-secret-value-never-echo"));
    }
}
