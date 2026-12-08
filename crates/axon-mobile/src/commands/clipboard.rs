//! 移动端原生系统剪贴板读写命令。
//!
//! Android 经 JNI 调用 `AxonNativeUi` 读写系统 `ClipboardManager`；
//! 非 Android 目标由前端回退到浏览器剪贴板能力，不引入桌面剪贴板依赖。

/// 将纯文本写入系统剪贴板。
///
/// # Errors
///
/// 当原生剪贴板服务不可用或写入失败时返回中文错误说明。
#[cfg(target_os = "android")]
#[tauri::command(async)]
pub fn clipboard_write_text(text: String) -> Result<(), String> {
    use jni::objects::JValue;

    let written = crate::android_tls::with_android_bridge(|env, handles| {
        let j_text = env.new_string(&text)?;
        let res = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("writeClipboardText"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Z"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Object(j_text.as_ref()),
            ],
        )?;
        res.z()
    })?;
    if written {
        Ok(())
    } else {
        Err("写入系统剪贴板失败".to_owned())
    }
}

/// 将纯文本写入系统剪贴板（非 Android 宿主占位）。
///
/// # Errors
///
/// 当前平台未启用移动端原生剪贴板桥接时返回中文错误说明。
#[cfg(not(target_os = "android"))]
#[tauri::command(async)]
pub fn clipboard_write_text(_text: String) -> Result<(), String> {
    Err("当前平台未启用移动端原生剪贴板桥接".to_owned())
}

/// 从系统剪贴板读取纯文本；剪贴板为空时返回空串。
///
/// # Errors
///
/// 当原生剪贴板服务不可用或读取失败时返回中文错误说明。
#[cfg(target_os = "android")]
#[tauri::command(async)]
pub fn clipboard_read_text() -> Result<String, String> {
    use jni::objects::{JString, JValue};

    let read = crate::android_tls::with_android_bridge(|env, handles| {
        let value = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("readClipboardText"),
            jni::jni_sig!("(Landroid/content/Context;)Ljava/lang/String;"),
            &[JValue::Object(handles.app_context.as_ref())],
        )?;
        let obj = value.l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let j_str = env.cast_local::<JString>(obj)?;
        j_str.try_to_string(env).map(Some)
    })?;
    read.ok_or_else(|| "读取系统剪贴板失败".to_owned())
}

/// 从系统剪贴板读取纯文本（非 Android 宿主占位）。
///
/// # Errors
///
/// 当前平台未启用移动端原生剪贴板桥接时返回中文错误说明。
#[cfg(not(target_os = "android"))]
#[tauri::command(async)]
pub fn clipboard_read_text() -> Result<String, String> {
    Err("当前平台未启用移动端原生剪贴板桥接".to_owned())
}

#[cfg(test)]
mod tests {
    use super::{clipboard_read_text, clipboard_write_text};

    #[cfg(not(target_os = "android"))]
    #[test]
    fn non_android_clipboard_commands_return_readable_chinese_error() {
        let write_err = clipboard_write_text("hello".to_owned())
            .expect_err("non-android write should report unsupported bridge");
        assert!(write_err.contains("移动端原生剪贴板桥接"));

        let read_err =
            clipboard_read_text().expect_err("non-android read should report unsupported bridge");
        assert!(read_err.contains("移动端原生剪贴板桥接"));
    }
}
