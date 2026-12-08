//! 移动端更新进度事件推送与 Android 通知栏进度同步。

use serde::Serialize;
use tauri::Emitter as _;

/// 前端监听的移动端更新进度事件名。
pub const MOBILE_UPDATE_PROGRESS_EVENT: &str = "axon://mobile-update-progress";

/// 移动端下载进度与状态推送载荷。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileUpdateProgressEvent {
    /// 当前阶段：`downloading` / `verifying` / `ready` / `cancelled` / `error`。
    pub phase: String,
    /// 目标版本号。
    pub version: String,
    /// 已下载字节数。
    pub downloaded_bytes: u64,
    /// 总字节数。
    pub total_bytes: u64,
    /// 百分比（0..=100）。
    pub percent: u8,
    /// 实时速度（字节/秒）。
    pub speed_bps: u64,
    /// 当前下载源：`direct` / `proxy` / `cache`。
    pub source: String,
    /// 下载并校验完成后的本地绝对路径。
    pub local_path: String,
    /// 失败原因；非错误态为空。
    pub error: String,
}

/// 广播更新进度事件到前端 WebView。
pub fn emit_progress(app: &tauri::AppHandle, mut payload: MobileUpdateProgressEvent) {
    payload.percent = compute_percent(payload.downloaded_bytes, payload.total_bytes);
    let _ = app.emit(MOBILE_UPDATE_PROGRESS_EVENT, payload);
}

/// 生成处于下载/校验/取消/失败中间态的进度载荷。
pub fn progress_state_event(
    phase: &str,
    version: &str,
    source: &str,
    downloaded_bytes: u64,
    total_bytes: u64,
    speed_bps: u64,
) -> MobileUpdateProgressEvent {
    MobileUpdateProgressEvent {
        phase: phase.to_owned(),
        version: version.to_owned(),
        downloaded_bytes,
        total_bytes,
        percent: compute_percent(downloaded_bytes, total_bytes),
        speed_bps,
        source: source.to_owned(),
        local_path: String::new(),
        error: String::new(),
    }
}

/// 计算百分比（0..=100）。
#[must_use]
pub fn compute_percent(done: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    u8::try_from((done.saturating_mul(100) / total).min(100)).unwrap_or(100)
}

/// 刷新 Android 通知栏下载进度条。
#[cfg(target_os = "android")]
pub fn notify_android_progress(version: &str, done: u64, total: u64, indeterminate: bool) {
    use jni::objects::JValue;
    let pct = i32::from(compute_percent(done, total));
    let title = if version.is_empty() {
        "正在下载 Axon 更新".to_owned()
    } else {
        format!("正在下载 Axon {version}")
    };
    let body = if total > 0 {
        format!("已完成 {pct}%")
    } else {
        format!("已下载 {:.1} MB", done as f64 / (1024.0 * 1024.0))
    };
    let _ = crate::android_tls::with_android_bridge(|env, handles| {
        let j_title = env.new_string(&title)?;
        let j_body = env.new_string(&body)?;
        env.call_static_method(
            &handles.notifier_class,
            jni::jni_str!("showUpdateProgress"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;IZ)V"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Object(j_title.as_ref()),
                JValue::Object(j_body.as_ref()),
                JValue::Int(pct),
                JValue::Bool(indeterminate),
            ],
        )?;
        Ok(())
    });
}

/// 非 Android 平台无通知栏进度。
#[cfg(not(target_os = "android"))]
pub fn notify_android_progress(_version: &str, _done: u64, _total: u64, _indeterminate: bool) {}

/// 推送安装包下载完成通知。
#[cfg(target_os = "android")]
pub fn notify_android_ready(version: &str) {
    use jni::objects::JValue;
    let title = if version.is_empty() {
        "Axon 新版本已下载完成".to_owned()
    } else {
        format!("Axon {version} 已下载完成")
    };
    let _ = crate::android_tls::with_android_bridge(|env, handles| {
        let j_title = env.new_string(&title)?;
        let j_body = env.new_string("点击返回应用安装新版本")?;
        env.call_static_method(
            &handles.notifier_class,
            jni::jni_str!("showUpdateReady"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)V"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Object(j_title.as_ref()),
                JValue::Object(j_body.as_ref()),
            ],
        )?;
        Ok(())
    });
}

/// 非 Android 平台无通知栏完成提示。
#[cfg(not(target_os = "android"))]
pub fn notify_android_ready(_version: &str) {}

/// 取消通知栏下载进度条。
#[cfg(target_os = "android")]
pub fn notify_android_cancel() {
    use jni::objects::JValue;
    let _ = crate::android_tls::with_android_bridge(|env, handles| {
        env.call_static_method(
            &handles.notifier_class,
            jni::jni_str!("cancelUpdateNotification"),
            jni::jni_sig!("(Landroid/content/Context;)V"),
            &[JValue::Object(handles.app_context.as_ref())],
        )?;
        Ok(())
    });
}

/// 非 Android 平台无操作。
#[cfg(not(target_os = "android"))]
pub fn notify_android_cancel() {}
