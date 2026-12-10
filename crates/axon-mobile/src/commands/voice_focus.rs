//! 语音播报期间的 Android 音频焦点代办。
//!
//! Android 的硬件音量键按「当前活跃音频流」路由，而 WebView 内的 Web Audio
//! 不向系统申请音频焦点（Chromium issue 429192），于是播报时音量键落到铃声流，
//! 媒体音量调不动。这里由宿主在播报前后代为申请/释放 `USAGE_MEDIA` 焦点，
//! 让系统把音量键与音量面板路由回 `STREAM_MUSIC`。

/// 语音播报开始时申请媒体音频焦点；返回宿主是否真的拿到焦点。
#[tauri::command]
pub fn voice_audio_focus_acquire() -> Result<bool, String> {
    platform::acquire()
}

/// 语音播报收口（播空、打断或退出）时释放媒体音频焦点。
#[tauri::command]
pub fn voice_audio_focus_release() -> Result<(), String> {
    platform::release()
}

#[cfg(target_os = "android")]
mod platform {
    use jni::objects::JValue;

    pub fn acquire() -> Result<bool, String> {
        crate::android_tls::with_android_bridge(|env, handles| {
            let granted = env.call_static_method(
                &handles.audio_focus_class,
                jni::jni_str!("acquire"),
                jni::jni_sig!("(Landroid/content/Context;)Z"),
                &[JValue::Object(handles.app_context.as_ref())],
            )?;
            granted.z()
        })
    }

    pub fn release() -> Result<(), String> {
        crate::android_tls::with_android_bridge(|env, handles| {
            let _ = env.call_static_method(
                &handles.audio_focus_class,
                jni::jni_str!("release"),
                jni::jni_sig!("(Landroid/content/Context;)V"),
                &[JValue::Object(handles.app_context.as_ref())],
            )?;
            Ok(())
        })
    }
}

#[cfg(not(target_os = "android"))]
mod platform {
    pub fn acquire() -> Result<bool, String> {
        Ok(false)
    }

    pub fn release() -> Result<(), String> {
        Ok(())
    }
}
