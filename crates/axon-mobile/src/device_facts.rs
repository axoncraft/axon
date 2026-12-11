//! 移动端设备三事实：设备名、设备标签与设备型号的唯一采集与持久化入口。
//!
//! 三者的来源与去向各不相同，任何一项缺省都按「未采集」处理，绝不互相回填：
//! - 设备名：系统「设备名称」设置（Android `Settings.Global.DEVICE_NAME`），可由用户在本机
//!   界面覆盖；主机端据此生成 Key 标签。
//! - 设备标签：用户在本机填写的可读标注（如「书房平板」），只作为 `deviceTag` 上报。
//! - 设备型号：硬件机型（Android `ro.product.model`），只作为 `deviceModel` 上报。
//!
//! 用户覆盖的设备名与设备标签持久化在客户端自有根；型号是硬件事实，每次直接读系统，不落盘。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use axon_client_core::connection::store::client_root;
use serde::{Deserialize, Serialize};

/// 设备事实覆盖的落盘文件名（位于客户端自有根）。
pub const DEVICE_FACTS_FILE: &str = "mobile-device-facts.json";
/// 单个设备事实允许的最大字符数。
pub const MAX_FACT_CHARS: usize = 64;

/// 移动端设备三事实的只读视图。
///
/// 三个字段都可能缺省：缺省表示「本机没有这项事实」，界面据此留空或写未知，
/// 不得用其它字段顶替。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileDeviceFacts {
    /// 生效的设备名：用户覆盖优先，其次系统设备名。
    pub name: Option<String>,
    /// 用户填写的设备标签。
    pub tag: Option<String>,
    /// 硬件设备型号。
    pub model: Option<String>,
}

/// 本次配对要上报的设备三事实。
///
/// 与 [`MobileDeviceFacts`] 同构，单独成类型以区分「界面查看」与「上报主机」两个语义。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PairFacts {
    /// 设备名：决定主机端 Key 标签。
    pub name: Option<String>,
    /// 设备标签：只写主机端 `deviceTag`。
    pub tag: Option<String>,
    /// 设备型号：只写主机端 `deviceModel`。
    pub model: Option<String>,
}

/// 用户覆盖值的落盘结构；缺省字段读作「沿用系统事实」。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct StoredDeviceFacts {
    name: Option<String>,
    tag: Option<String>,
}

fn persist_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn persist_seq() -> &'static AtomicU64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    &SEQ
}

fn facts_file(root: &Path) -> PathBuf {
    root.join(DEVICE_FACTS_FILE)
}
/// 硬件设备名在进程内不变：首次读取后缓存，避免每次命令都阻塞 JNI（最长 3 秒）。
fn hardware_name_cached() -> Option<String> {
    static CACHE: OnceLock<Option<String>> = OnceLock::new();
    CACHE.get_or_init(hardware_name).clone()
}

/// 硬件型号同样进程内不变；缓存口径与设备名一致。
fn hardware_model_cached() -> Option<String> {
    static CACHE: OnceLock<Option<String>> = OnceLock::new();
    CACHE.get_or_init(hardware_model).clone()
}

/// 读取当前生效的设备三事实。
#[must_use]
pub fn facts() -> MobileDeviceFacts {
    let stored = read_stored(&client_root());
    resolve(&stored, hardware_name_cached(), hardware_model_cached())
}

/// 更新用户覆盖的设备名与设备标签，并返回更新后的设备事实。
///
/// 每个参数传 `None` 表示保持原值；传 `Some("   ")` 这类空白表示清除覆盖，
/// 回落到系统事实。写入磁盘失败时不改动已生效的覆盖值。
///
/// # Errors
///
/// 设备名或标签超出长度上限、包含控制字符，或覆盖文件写入失败时返回中文原因。
pub fn set(name: Option<String>, tag: Option<String>) -> Result<MobileDeviceFacts, String> {
    if name.is_none() && tag.is_none() {
        return Ok(facts());
    }
    let root = client_root();
    let mut stored = read_stored(&root);
    if let Some(name) = name {
        stored.name = normalize_fact(Some(&name), "设备名称")?;
    }
    if let Some(tag) = tag {
        stored.tag = normalize_fact(Some(&tag), "设备标签")?;
    }
    write_stored(&root, &stored)?;
    Ok(resolve(
        &stored,
        hardware_name_cached(),
        hardware_model_cached(),
    ))
}

/// 解析本次配对要上报的设备三事实。
///
/// 优先级：调用方显式值 > 本机已保存的覆盖值 > 系统采集值。标签与型号各自独立解析，
/// 设备名永远不会被复制成设备标签。
///
/// # Errors
///
/// 显式值超出长度上限或包含控制字符时返回中文原因。
pub fn pairing_facts(
    explicit_name: Option<&str>,
    explicit_tag: Option<&str>,
    explicit_model: Option<&str>,
) -> Result<PairFacts, String> {
    let stored = read_stored(&client_root());
    let resolved = resolve(&stored, hardware_name_cached(), hardware_model_cached());
    Ok(PairFacts {
        name: normalize_fact(explicit_name, "设备名称")?.or(resolved.name),
        tag: normalize_fact(explicit_tag, "设备标签")?.or(resolved.tag),
        model: normalize_fact(explicit_model, "设备型号")?.or(resolved.model),
    })
}

/// 合并覆盖值与系统事实；型号不参与名称回填。
fn resolve(
    stored: &StoredDeviceFacts,
    hardware_name: Option<String>,
    hardware_model: Option<String>,
) -> MobileDeviceFacts {
    MobileDeviceFacts {
        name: stored
            .name
            .clone()
            .or_else(|| hardware_name.as_deref().and_then(format_market_name)),
        // 用户没填设备标签时，从硬件型号派生 `phone-<型号小写>`，保证任何机型都有可读小标签。
        tag: stored.tag.clone().or_else(|| {
            hardware_model.as_deref().map(|model| {
                let slug = model.trim().to_lowercase().replace(' ', "-");
                format!("phone-{slug}")
            })
        }),
        model: hardware_model,
    }
}

/// 把厂商给出的设备名规范成标签形态：空白转连字符；纯字母且全大写的词转成首字母大写。
///
/// 样例：`HONOR Magic5 Pro` → `Honor-Magic5-Pro`；`PGT-AN00` 这类含数字与连字符的型号原样保留。
fn format_market_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let words: Vec<String> = trimmed
        .split_whitespace()
        .map(|word| {
            let chars: Vec<char> = word.chars().collect();
            let all_alpha = chars.iter().all(|ch| ch.is_alphabetic());
            let all_upper = chars.iter().all(|ch| !ch.is_lowercase());
            if all_alpha && all_upper && chars.len() > 1 {
                let mut out = String::with_capacity(word.len());
                for (idx, ch) in chars.into_iter().enumerate() {
                    if idx == 0 {
                        out.extend(ch.to_uppercase());
                    } else {
                        out.extend(ch.to_lowercase());
                    }
                }
                out
            } else {
                word.to_owned()
            }
        })
        .collect();
    Some(words.join("-"))
}

/// 裁剪两端空白并校验；空白串按「未采集」处理。
fn normalize_fact(raw: Option<&str>, field: &str) -> Result<Option<String>, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().any(char::is_control) {
        return Err(format!("{field}不能包含控制字符"));
    }
    if trimmed.chars().count() > MAX_FACT_CHARS {
        return Err(format!("{field}不能超过 {MAX_FACT_CHARS} 个字符"));
    }
    Ok(Some(trimmed.to_owned()))
}

fn read_stored(root: &Path) -> StoredDeviceFacts {
    let Ok(raw) = fs::read_to_string(facts_file(root)) else {
        return StoredDeviceFacts::default();
    };
    match serde_json::from_str::<StoredDeviceFacts>(&raw) {
        Ok(stored) => StoredDeviceFacts {
            // 盘上数据可能来自旧版本或被手工改坏：非法值一律按未覆盖处理，绝不阻断采集。
            name: stored
                .name
                .and_then(|value| normalize_fact(Some(&value), "设备名称").ok().flatten()),
            tag: stored
                .tag
                .and_then(|value| normalize_fact(Some(&value), "设备标签").ok().flatten()),
        },
        Err(error) => {
            eprintln!("WARNING: 设备事实覆盖文件无法解析，已按未覆盖处理：{error}");
            StoredDeviceFacts::default()
        }
    }
}

fn write_stored(root: &Path, stored: &StoredDeviceFacts) -> Result<(), String> {
    let _guard = persist_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = facts_file(root);
    let parent = path
        .parent()
        .ok_or_else(|| "设备事实保存路径无效".to_owned())?;
    fs::create_dir_all(parent).map_err(|error| format!("创建设备事实目录失败：{error}"))?;
    let serialized = serde_json::to_string_pretty(stored)
        .map_err(|error| format!("序列化设备事实失败：{error}"))?;
    let seq = persist_seq().fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        "{DEVICE_FACTS_FILE}.{}.{seq}.tmp",
        std::process::id()
    ));
    fs::write(&tmp, serialized.as_bytes()).map_err(|error| format!("写入设备事实失败：{error}"))?;
    if let Err(error) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("保存设备事实失败：{error}"));
    }
    Ok(())
}

/// 系统「设备名称」设置；非 Android 平台没有对应系统事实。
#[cfg(target_os = "android")]
fn hardware_name() -> Option<String> {
    use jni::objects::{JString, JValue};

    let outcome = crate::android_tls::with_android_bridge(|env, handles| {
        let value = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("deviceName"),
            jni::jni_sig!("(Landroid/content/Context;)Ljava/lang/String;"),
            &[JValue::Object(handles.app_context.as_ref())],
        )?;
        let obj = value.l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let text = env.cast_local::<JString>(obj)?.try_to_string(env)?;
        Ok(Some(text))
    });
    let raw = outcome.ok().flatten()?;
    normalize_fact(Some(&raw), "设备名称").ok().flatten()
}

/// 非 Android 平台没有系统「设备名称」可读。
#[cfg(not(target_os = "android"))]
fn hardware_name() -> Option<String> {
    None
}

/// 硬件机型；读不到时返回 `None`，不伪造型号。
fn hardware_model() -> Option<String> {
    let raw = crate::android_tls::device_model()?;
    normalize_fact(Some(&raw), "设备型号").ok().flatten()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        MAX_FACT_CHARS, MobileDeviceFacts, StoredDeviceFacts, format_market_name, normalize_fact,
        read_stored, resolve, write_stored,
    };

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir()
                .join(format!("axon-mobile-facts-{}-{stamp}", std::process::id()));
            std::fs::create_dir_all(&path).expect("创建设备事实测试目录");
            Self(path)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn blank_fact_is_absent_and_padded_fact_is_trimmed() {
        assert_eq!(normalize_fact(None, "设备名称").unwrap(), None);
        assert_eq!(normalize_fact(Some("   "), "设备名称").unwrap(), None);
        assert_eq!(
            normalize_fact(Some("  小明的手机 "), "设备名称").unwrap(),
            Some("小明的手机".to_owned())
        );
    }

    #[test]
    fn fact_rejects_control_characters_and_overlong_text() {
        assert!(normalize_fact(Some("书房\n平板"), "设备标签").is_err());
        let overlong = "设".repeat(MAX_FACT_CHARS + 1);
        assert!(normalize_fact(Some(&overlong), "设备名称").is_err());
        let boundary = "设".repeat(MAX_FACT_CHARS);
        assert!(normalize_fact(Some(&boundary), "设备名称").is_ok());
    }

    #[test]
    fn resolve_never_copies_name_into_tag_or_model() {
        let facts = resolve(
            &StoredDeviceFacts::default(),
            Some("小明的手机".to_owned()),
            Some("MatePad 11".to_owned()),
        );
        assert_eq!(facts.name.as_deref(), Some("小明的手机"));
        // 标签只能来自用户填写或型号派生，绝不拿设备名顶替。
        assert_eq!(facts.tag.as_deref(), Some("phone-matepad-11"));
        assert_ne!(facts.tag.as_deref(), facts.name.as_deref());
        assert_eq!(facts.model.as_deref(), Some("MatePad 11"));

        // 没有型号时标签保持未采集，不凭空造值。
        let facts = resolve(
            &StoredDeviceFacts::default(),
            Some("小明的手机".to_owned()),
            None,
        );
        assert_eq!(facts.tag, None);
    }

    #[test]
    fn stored_override_wins_over_hardware_name_and_blank_clears_it() {
        let root = TempRoot::new();
        write_stored(
            &root.0,
            &StoredDeviceFacts {
                name: Some("客厅平板".to_owned()),
                tag: Some("书房平板".to_owned()),
            },
        )
        .expect("写入设备事实覆盖");

        let stored = read_stored(&root.0);
        let facts = resolve(&stored, Some("系统设备名".to_owned()), None);
        assert_eq!(facts.name.as_deref(), Some("客厅平板"));

        write_stored(&root.0, &StoredDeviceFacts::default()).expect("清除覆盖");
        let cleared = read_stored(&root.0);
        assert_eq!(cleared, StoredDeviceFacts::default());
        let fallback = resolve(&cleared, Some("系统设备名".to_owned()), None);
        assert_eq!(fallback.name.as_deref(), Some("系统设备名"));
    }

    #[test]
    fn corrupt_override_file_falls_back_to_empty_overrides() {
        let root = TempRoot::new();
        std::fs::write(root.0.join(super::DEVICE_FACTS_FILE), b"not-json").expect("写入损坏文件");
        assert_eq!(read_stored(&root.0), StoredDeviceFacts::default());
        assert_eq!(
            MobileDeviceFacts::default(),
            MobileDeviceFacts {
                name: None,
                tag: None,
                model: None,
            }
        );
    }

    #[test]
    fn market_name_is_normalized_to_dash_case() {
        assert_eq!(
            format_market_name("HONOR Magic5 Pro").as_deref(),
            Some("Honor-Magic5-Pro")
        );
        assert_eq!(
            format_market_name("  PGT-AN00  ").as_deref(),
            Some("PGT-AN00"),
            "含数字与连字符的型号原样保留"
        );
        assert_eq!(
            format_market_name("iPhone 15 Pro").as_deref(),
            Some("iPhone-15-Pro"),
            "混合大小写品牌名不被改写"
        );
        assert_eq!(format_market_name("   "), None);
    }

    #[test]
    fn tag_falls_back_to_phone_slug_from_hardware_model() {
        let facts = resolve(
            &StoredDeviceFacts::default(),
            Some("HONOR Magic5 Pro".to_owned()),
            Some("PGT-AN00".to_owned()),
        );
        assert_eq!(facts.name.as_deref(), Some("Honor-Magic5-Pro"));
        assert_eq!(facts.tag.as_deref(), Some("phone-pgt-an00"));
        assert_eq!(facts.model.as_deref(), Some("PGT-AN00"));

        // 用户显式填了标签时，不被型号派生覆盖。
        let stored = StoredDeviceFacts {
            name: None,
            tag: Some("书房平板".to_owned()),
        };
        let facts = resolve(&stored, None, Some("PGT-AN00".to_owned()));
        assert_eq!(facts.tag.as_deref(), Some("书房平板"));
    }

    #[test]
    fn resolve_does_not_fabricate_name_or_model() {
        let facts = resolve(&StoredDeviceFacts::default(), None, None);
        assert_eq!(facts.name, None);
        assert_eq!(facts.tag, None);
        assert_eq!(facts.model, None);
    }
}
