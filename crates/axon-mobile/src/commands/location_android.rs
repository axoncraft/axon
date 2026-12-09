//! Android 原生位置权限申请与 `LocationManager` 硬件定位 JNI 桥接。

#[cfg(target_os = "android")]
use axon_client_core::location::{is_hardware_sample_acceptable, now_unix_ms};

#[cfg(target_os = "android")]
const ANDROID_NATIVE_TIMEOUT_MS: i64 = 3_000;
#[cfg(target_os = "android")]
const ANDROID_PERMISSION_SEND_TIMEOUT_MS: i64 = 15_000;
#[cfg(target_os = "android")]
const ANDROID_PERMISSION_MANUAL_TIMEOUT_MS: i64 = 25_000;

/// Android 定位权限申请策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PermissionPromptMode {
    /// 发消息首次触发时最多弹出一次授权提示，拒绝后不再打扰。
    OnceOnSend,
    /// 设置页手动刷新时允许立即请求系统权限。
    Always,
}

#[cfg(target_os = "android")]
fn invoke_android_capture_json() -> Result<String, String> {
    use jni::objects::{JString, JValue};

    crate::android_tls::with_android_bridge(|env, handles| {
        let value = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("captureLocationJson"),
            jni::jni_sig!("(Landroid/content/Context;J)Ljava/lang/String;"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Long(ANDROID_NATIVE_TIMEOUT_MS),
            ],
        )?;
        let obj = value.l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let j_str = env.cast_local::<JString>(obj)?;
        j_str.try_to_string(env).map(Some)
    })?
    .ok_or_else(|| "Android 原生定位返回为空".to_owned())
}

#[cfg(target_os = "android")]
fn request_android_location_permission(mode: PermissionPromptMode) -> bool {
    use jni::objects::JValue;

    let (method_name, timeout_ms) = match mode {
        PermissionPromptMode::OnceOnSend => (
            jni::jni_str!("requestLocationPermissionOnceForSendBlocking"),
            ANDROID_PERMISSION_SEND_TIMEOUT_MS,
        ),
        PermissionPromptMode::Always => (
            jni::jni_str!("requestLocationPermissionBlocking"),
            ANDROID_PERMISSION_MANUAL_TIMEOUT_MS,
        ),
    };
    crate::android_tls::with_android_bridge(|env, handles| {
        let value = env.call_static_method(
            &handles.native_ui_class,
            method_name,
            jni::jni_sig!("(Landroid/content/Context;J)Z"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Long(timeout_ms),
            ],
        )?;
        value.z()
    })
    .unwrap_or(false)
}

#[cfg(target_os = "android")]
pub(super) fn capture_android_sample(
    prompt_mode: PermissionPromptMode,
) -> Result<(f64, f64, Option<f64>, String, u64), String> {
    let mut raw_json = invoke_android_capture_json()?;
    let mut parsed = serde_json::from_str::<serde_json::Value>(&raw_json)
        .map_err(|error| format!("解析 Android 定位数据失败：{error}"))?;
    if parsed.get("error").and_then(serde_json::Value::as_str) == Some("permission_denied")
        && request_android_location_permission(prompt_mode)
    {
        raw_json = invoke_android_capture_json()?;
        parsed = serde_json::from_str::<serde_json::Value>(&raw_json)
            .map_err(|error| format!("解析 Android 定位数据失败：{error}"))?;
    }
    if let Some(code) = parsed.get("error").and_then(serde_json::Value::as_str) {
        return Err(match code {
            "permission_denied" => "系统未授予位置权限或定位服务未开启".to_owned(),
            "timeout" => "获取移动端位置超时".to_owned(),
            _ => "Android 原生定位服务不可用".to_owned(),
        });
    }

    let latitude = parsed
        .get("latitude")
        .and_then(serde_json::Value::as_f64)
        .ok_or_else(|| "Android 定位缺少纬度".to_owned())?;
    let longitude = parsed
        .get("longitude")
        .and_then(serde_json::Value::as_f64)
        .ok_or_else(|| "Android 定位缺少经度".to_owned())?;
    let accuracy_meters = parsed
        .get("accuracyMeters")
        .and_then(serde_json::Value::as_f64);
    let source = parsed
        .get("source")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let captured_at_ms = parsed
        .get("capturedAtMs")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_else(now_unix_ms);

    if !is_hardware_sample_acceptable(latitude, longitude, accuracy_meters, &source) {
        return Err("移动端定位结果未通过反代理精度校验，已忽略".to_owned());
    }
    Ok((latitude, longitude, accuracy_meters, source, captured_at_ms))
}

#[cfg(not(target_os = "android"))]
pub(super) fn capture_android_sample(
    _prompt_mode: PermissionPromptMode,
) -> Result<(f64, f64, Option<f64>, String, u64), String> {
    Err("USE_WEB_GEOLOCATION".to_owned())
}
