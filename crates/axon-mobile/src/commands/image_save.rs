//! 移动端正文图片保存到系统相册命令。
//!
//! 正文图片经 `imageSources` 以 Blob/Data URL 呈现，Android WebView 自带的「保存图片」
//! 长按菜单对这类地址不可靠，且默认落到下载目录；前端长按后把原始字节交给这里，
//! 经 JNI 写入 MediaStore 的 `Pictures/Axon` 并由原生 Toast 反馈结果。

use base64::Engine;

/// 单张图片允许写入相册的最大字节数，防止异常载荷占满内存。
const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

/// 允许写入相册的 MIME 白名单，与前端 `IMAGE_EXT_BY_MIME` 对齐。
const ALLOWED_MIME: [&str; 6] = [
    "image/png",
    "image/jpeg",
    "image/jpg",
    "image/webp",
    "image/gif",
    "image/bmp",
];

/// 规范化相册文件名：剔除路径与非法字符，按 MIME 补齐扩展名。
pub fn sanitize_image_name(name: &str, mime: &str) -> String {
    let ext = match mime {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        _ => "png",
    };
    let tail = name.rsplit(['\\', '/']).next().unwrap_or(name);
    let filtered: String = tail
        .chars()
        .filter(|ch| {
            ch.is_alphanumeric() || matches!(ch, '_' | '-' | ' ' | '.' | '\u{4e00}'..='\u{9fff}')
        })
        .take(80)
        .collect();
    let without_ext = filtered
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(&filtered);
    let stem = without_ext.trim_matches(|ch: char| ch == ' ' || ch == '.');
    let stem = if stem.is_empty() { "axon-image" } else { stem };
    format!("{stem}.{ext}")
}

/// 把正文图片字节保存到系统相册。
///
/// # Errors
///
/// 图片格式不在白名单、字节超限、解码失败或原生写入失败时返回中文说明。
#[tauri::command(async)]
pub fn mobile_save_image_to_album(
    base64_data: String,
    name: String,
    mime: String,
) -> Result<(), String> {
    let outcome = validate_and_save(&base64_data, &name, &mime);
    if let Err(ref message) = outcome {
        notify_native_toast(message);
    }
    outcome
}

fn validate_and_save(base64_data: &str, name: &str, mime: &str) -> Result<(), String> {
    if !ALLOWED_MIME.contains(&mime) {
        return Err("不支持保存该图片格式".to_owned());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(base64_data)
        .map_err(|_| "图片数据解码失败".to_owned())?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return Err("图片为空或超过 32MB 上限".to_owned());
    }
    let name = sanitize_image_name(name, mime);
    let mime = if mime == "image/jpg" {
        "image/jpeg"
    } else {
        mime
    };
    call_native_save_image_to_album(&bytes, &name, mime)
}

#[cfg(target_os = "android")]
fn call_native_save_image_to_album(bytes: &[u8], name: &str, mime: &str) -> Result<(), String> {
    use jni::objects::JValue;

    let saved = crate::android_tls::with_android_bridge(|env, handles| {
        let j_bytes = env.new_byte_array(bytes.len() as i32)?;
        let signed: Vec<i8> = bytes.iter().map(|byte| *byte as i8).collect();
        env.set_byte_array_region(&j_bytes, 0, &signed)?;
        let j_name = env.new_string(name)?;
        let j_mime = env.new_string(mime)?;
        let res = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("saveImageToAlbum"),
            jni::jni_sig!("(Landroid/content/Context;[BLjava/lang/String;Ljava/lang/String;)Z"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Object(j_bytes.as_ref()),
                JValue::Object(j_name.as_ref()),
                JValue::Object(j_mime.as_ref()),
            ],
        )?;
        res.z()
    })?;
    if saved {
        Ok(())
    } else {
        Err("保存到系统相册失败".to_owned())
    }
}

#[cfg(not(target_os = "android"))]
fn call_native_save_image_to_album(_bytes: &[u8], _name: &str, _mime: &str) -> Result<(), String> {
    Err("当前平台未启用移动端原生相册桥接".to_owned())
}

#[cfg(target_os = "android")]
fn notify_native_toast(message: &str) {
    use jni::objects::JValue;

    let _ = crate::android_tls::with_android_bridge(|env, handles| {
        let j_message = env.new_string(message)?;
        let res = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("showToast"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)V"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Object(j_message.as_ref()),
            ],
        )?;
        res.v()
    });
}

#[cfg(not(target_os = "android"))]
fn notify_native_toast(_message: &str) {}

#[cfg(test)]
mod tests {
    use super::{mobile_save_image_to_album, sanitize_image_name};

    #[test]
    fn sanitizes_name_and_matches_extension_to_mime() {
        assert_eq!(
            sanitize_image_name("axon-logo.png", "image/png"),
            "axon-logo.png"
        );
        assert_eq!(
            sanitize_image_name("a/b/photo.jpg", "image/jpeg"),
            "photo.jpg"
        );
        assert_eq!(
            sanitize_image_name("无扩展名说明", "image/webp"),
            "无扩展名说明.webp"
        );
        assert_eq!(sanitize_image_name("", "image/gif"), "axon-image.gif");
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn rejects_invalid_mime_and_reports_unsupported_bridge() {
        let rejected = mobile_save_image_to_album(
            "AAAA".to_owned(),
            "a.png".to_owned(),
            "text/plain".to_owned(),
        )
        .expect_err("non-image mime must be rejected");
        assert!(rejected.contains("不支持保存"));

        let unsupported = mobile_save_image_to_album(
            "AAAA".to_owned(),
            "a.png".to_owned(),
            "image/png".to_owned(),
        )
        .expect_err("non-android host has no album bridge");
        assert!(unsupported.contains("原生相册桥接"));
    }
}
