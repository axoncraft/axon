//! Android 平台根证书验证器与 Kotlin 原生桥接类缓存（JVM 入口）。
//!
//! 严格区分两类上下文寿命：
//! - `app_context`：进程级 `ApplicationContext`，自 `AxonApplication` 冷启或 WebView
//!   首帧捕获后永驻，供 `AxonPushService` / `AxonPushWorker` / `AxonKeyStore` /
//!   `AxonNotifier` / `rustls-platform-verifier` 在任意后台线程安全使用；
//! - `activity_context`：可选的当前活跃 `MainActivity` 引用，仅前台系统栏与震动反馈
//!   使用，Activity 销毁时立刻清空，绝不阻塞或拖垮后台推送。

#[cfg(target_os = "android")]
mod imp {
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::time::Duration;

    use jni::JavaVM;
    use jni::objects::{JClass, JObject, JValue};
    use jni::refs::Global;
    use tauri::Manager;

    /// 等待 Android JVM 初始化完成的最长时间；正常在几毫秒内完成。
    const READY_TIMEOUT: Duration = Duration::from_secs(3);

    /// 已缓存的 Android JVM 上下文与应用类全局引用。
    pub struct AndroidBridgeHandles {
        /// 当前进程唯一的 Android ART JavaVM 实例。
        pub vm: JavaVM,
        /// 进程级 `ApplicationContext` 全局引用（不随 Activity 销毁失效）。
        pub app_context: Global<JObject<'static>>,
        /// `com.axon.mobile.AxonKeyStore` 类引用。
        pub keystore_class: Global<JClass<'static>>,
        /// `com.axon.mobile.AxonNotifier` 类引用。
        pub notifier_class: Global<JClass<'static>>,
        /// `com.axon.mobile.AxonDeepLinkBridge` 类引用。
        pub deeplink_class: Global<JClass<'static>>,
        /// `com.axon.mobile.AxonNativeUi` 类引用。
        pub native_ui_class: Global<JClass<'static>>,
        /// `com.axon.mobile.AxonShareBridge` 类引用。
        pub share_class: Global<JClass<'static>>,
        /// `com.axon.mobile.AxonPushController` 类引用。
        pub push_controller_class: Global<JClass<'static>>,
        /// `com.axon.mobile.AxonAudioFocus` 类引用（播报期间的媒体音频焦点代办）。
        pub audio_focus_class: Global<JClass<'static>>,
    }

    static HANDLES: OnceLock<AndroidBridgeHandles> = OnceLock::new();
    static VERIFIER_INITIALIZED: AtomicBool = AtomicBool::new(false);
    static APP_HANDLE: OnceLock<tauri::AppHandle> = OnceLock::new();

    fn activity_slot() -> &'static Mutex<Option<Global<JObject<'static>>>> {
        static SLOT: OnceLock<Mutex<Option<Global<JObject<'static>>>>> = OnceLock::new();
        SLOT.get_or_init(|| Mutex::new(None))
    }

    fn ready_gate() -> &'static (Mutex<bool>, Condvar) {
        static GATE: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
        GATE.get_or_init(|| (Mutex::new(false), Condvar::new()))
    }

    fn install_guard() -> &'static Mutex<()> {
        static GUARD: OnceLock<Mutex<()>> = OnceLock::new();
        GUARD.get_or_init(|| Mutex::new(()))
    }

    fn mark_ready() {
        let (lock, condvar) = ready_gate();
        let mut ready = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *ready = true;
        condvar.notify_all();
    }

    fn load_app_class(
        env: &mut jni::Env<'_>,
        class_loader: &JObject<'_>,
        dotted_name: &str,
    ) -> Result<Global<JClass<'static>>, jni::errors::Error> {
        let j_name = env.new_string(dotted_name)?;
        let loaded = env
            .call_method(
                class_loader,
                jni::jni_str!("loadClass"),
                jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
                &[JValue::Object(j_name.as_ref())],
            )?
            .l()?;
        let cls = env.cast_local::<JClass>(loaded)?;
        env.new_global_ref(&cls)
    }

    fn resolve_app_context(
        env: &mut jni::Env<'_>,
        any_context: &JObject<'_>,
    ) -> Result<Global<JObject<'static>>, jni::errors::Error> {
        let app_obj = env
            .call_method(
                any_context,
                jni::jni_str!("getApplicationContext"),
                jni::jni_sig!("()Landroid/content/Context;"),
                &[],
            )?
            .l()?;
        if app_obj.is_null() {
            env.new_global_ref(any_context)
        } else {
            env.new_global_ref(&app_obj)
        }
    }

    fn cache_handles(
        env: &mut jni::Env<'_>,
        any_context: &JObject<'_>,
    ) -> Result<(), jni::errors::Error> {
        if HANDLES.get().is_some() {
            return Ok(());
        }
        let vm = env.get_java_vm()?;
        let app_ctx_global = resolve_app_context(env, any_context)?;
        // Wry JNI 回调线程无应用 Java 栈帧，直接 FindClass 会落到系统 BootClassLoader，
        // 必须借由 Context 的 PathClassLoader 加载应用内 Kotlin 桥接类。
        let class_loader = env
            .call_method(
                any_context,
                jni::jni_str!("getClassLoader"),
                jni::jni_sig!("()Ljava/lang/ClassLoader;"),
                &[],
            )?
            .l()?;
        let ks_global = load_app_class(env, &class_loader, "com.axon.mobile.AxonKeyStore")?;
        let nt_global = load_app_class(env, &class_loader, "com.axon.mobile.AxonNotifier")?;
        let dl_global = load_app_class(env, &class_loader, "com.axon.mobile.AxonDeepLinkBridge")?;
        let ui_global = load_app_class(env, &class_loader, "com.axon.mobile.AxonNativeUi")?;
        let sh_global = load_app_class(env, &class_loader, "com.axon.mobile.AxonShareBridge")?;
        let pc_global = load_app_class(env, &class_loader, "com.axon.mobile.AxonPushController")?;
        let af_global = load_app_class(env, &class_loader, "com.axon.mobile.AxonAudioFocus")?;
        let _ = HANDLES.set(AndroidBridgeHandles {
            vm,
            app_context: app_ctx_global,
            keystore_class: ks_global,
            notifier_class: nt_global,
            deeplink_class: dl_global,
            native_ui_class: ui_global,
            share_class: sh_global,
            push_controller_class: pc_global,
            audio_focus_class: af_global,
        });
        Ok(())
    }

    fn init_rustls_verifier_once(
        env: &mut jni::Env<'_>,
        any_context: &JObject<'_>,
    ) -> Result<(), String> {
        if VERIFIER_INITIALIZED.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let local_ctx = match env.new_local_ref(any_context) {
            Ok(obj) => obj,
            Err(error) => {
                VERIFIER_INITIALIZED.store(false, Ordering::Release);
                return Err(format!("复制 Android 上下文局部引用失败：{error}"));
            }
        };
        if let Err(error) = rustls_platform_verifier::android::init_with_env(env, local_ctx) {
            VERIFIER_INITIALIZED.store(false, Ordering::Release);
            if env.exception_check() {
                env.exception_clear();
            }
            return Err(format!("注册 Android 平台根证书验证器失败：{error}"));
        }
        Ok(())
    }

    /// 登记当前活跃 Activity 引用，供仅限前台使用的系统栏与触觉反馈接口复用。
    pub fn set_activity_context(env: &mut jni::Env<'_>, activity: &JObject<'_>) {
        if let Ok(global) = env.new_global_ref(activity) {
            let mut guard = activity_slot()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = Some(global);
        }
    }

    /// 在 Activity 销毁时立即清空引用，防止后台服务持有已销毁窗口句柄。
    pub fn clear_activity_context() {
        let mut guard = activity_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    /// 无 WebView 冷启入口（供 `AxonApplication` / `AxonPushService` / `AxonPushWorker` 调用）。
    ///
    /// 在进程任何界面窗口打开之前初始化应用级桥接、根证书验证器与 `axon-client-core` 根目录。
    pub fn init_from_background_jni(
        env: &mut jni::Env<'_>,
        app_context: &JObject<'_>,
        data_dir: &str,
    ) -> Result<(), String> {
        let _guard = install_guard()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache_handles(env, app_context)
            .map_err(|error| format!("缓存 Android 后台桥接类失败：{error}"))?;
        init_rustls_verifier_once(env, app_context)?;
        mark_ready();
        let trimmed = data_dir.trim();
        let root = (!trimmed.is_empty()).then(|| PathBuf::from(trimmed));
        crate::init_mobile_core(root);
        Ok(())
    }

    /// 从 Tauri 主窗口的 WebView 调度一次 JNI 回调，登记 Activity 引用并兜底补全桥接。
    pub fn install_from_app(app: &tauri::App) {
        let _ = APP_HANDLE.set(app.handle().clone());
        try_install();
    }

    fn init_from_webview_raw(raw_env: *mut c_void, raw_ctx: *mut c_void) -> Result<(), String> {
        if raw_env.is_null() || raw_ctx.is_null() {
            return Err("Android JNI 环境或 Activity 上下文指针为空".to_owned());
        }
        // SAFETY: `raw_env` 来自当前已附着 JVM 的 Android UI 线程；`raw_ctx` 是 `wry`
        // 提供的 `new_local_ref` 经 `into_raw` 移交所有权的独立局部引用。
        let mut unowned = unsafe { jni::EnvUnowned::from_raw(raw_env.cast::<jni::sys::JNIEnv>()) };
        match unowned
            .with_env(|env| -> Result<(), jni::errors::Error> {
                let activity = unsafe { jni::objects::JObject::from_raw(env, raw_ctx.cast()) };
                if let Err(error) = cache_handles(env, &activity) {
                    eprintln!("WARNING: 缓存 Android 原生桥接类失败：{error}");
                    if env.exception_check() {
                        env.exception_clear();
                    }
                }
                set_activity_context(env, &activity);
                if let Err(reason) = init_rustls_verifier_once(env, &activity) {
                    eprintln!("WARNING: {reason}");
                }
                Ok(())
            })
            .into_outcome()
        {
            jni::Outcome::Ok(()) => Ok(()),
            jni::Outcome::Err(error) => Err(format!("从 WebView 初始化 Android 桥接失败：{error}")),
            jni::Outcome::Panic(_) => {
                Err("从 WebView 初始化 Android 桥接时发生异常中断".to_owned())
            }
        }
    }

    /// 尝试登记当前窗口 Activity 引用；若 `HANDLES` 尚未初始化则顺手补装。
    fn try_install() {
        let Some(handle) = APP_HANDLE.get() else {
            return;
        };
        let _guard = install_guard()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let has_activity = activity_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some();
        if HANDLES.get().is_some() && has_activity {
            return;
        }
        let windows = handle.webview_windows();
        let Some(window) = windows.get("main").or_else(|| windows.values().next()) else {
            if HANDLES.get().is_none() {
                eprintln!("WARNING: Android 窗口尚未创建，桥接初始化延后重试");
            }
            return;
        };
        let scheduled = window.with_webview(|platform_webview| {
            platform_webview
                .jni_handle()
                .exec(|env, activity, _webview| {
                    match env.new_local_ref(activity) {
                        Ok(local_ctx) => {
                            let raw_env = env.get_raw();
                            let raw_ctx = local_ctx.into_raw();
                            if let Err(reason) =
                                init_from_webview_raw(raw_env.cast(), raw_ctx.cast())
                            {
                                eprintln!("WARNING: {reason}");
                            }
                        }
                        Err(error) => {
                            eprintln!("WARNING: 无法复制 Android Activity 局部引用：{error}");
                        }
                    }
                    mark_ready();
                });
        });
        if let Err(error) = scheduled {
            eprintln!("WARNING: 调度 Android WebView JNI 初始化失败：{error}");
            mark_ready();
        }
    }

    /// 读取 Android 系统属性；不存在或非 UTF-8 时返回 `None`。
    fn android_prop(name: &str) -> Option<String> {
        /// bionic 对单个属性值的上限（含结尾 NUL）。
        const PROP_VALUE_MAX: usize = 92;
        unsafe extern "C" {
            fn __system_property_get(
                name: *const std::os::raw::c_char,
                value: *mut std::os::raw::c_char,
            ) -> std::os::raw::c_int;
        }
        let c_name = std::ffi::CString::new(name).ok()?;
        let mut buffer = [0 as std::os::raw::c_char; PROP_VALUE_MAX];
        // SAFETY: 属性名是合法 C 字符串，缓冲区长度符合 bionic 的约定。
        let len = unsafe { __system_property_get(c_name.as_ptr(), buffer.as_mut_ptr()) };
        if len <= 0 {
            return None;
        }
        let bytes: Vec<u8> = buffer[..len as usize]
            .iter()
            .map(|byte| *byte as u8)
            .collect();
        String::from_utf8(bytes)
            .ok()
            .filter(|value| !value.trim().is_empty())
    }

    /// 设备型号（`ro.product.model`），用于配对时上报真实机型。
    pub fn device_model() -> Option<String> {
        android_prop("ro.product.model")
    }

    /// 系统版本号（`ro.build.version.release`）。
    pub fn os_version() -> Option<String> {
        android_prop("ro.build.version.release")
    }

    /// 等待 Android 平台根证书验证器与桥接就绪，避免冷启动首条调用抢跑。
    pub fn wait_ready() {
        let (lock, condvar) = ready_gate();
        let ready = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *ready {
            return;
        }
        let _ = condvar.wait_timeout_while(ready, READY_TIMEOUT, |done| !*done);
    }

    /// 在附着当前线程的 JNI 域内调用缓存的 Android 应用级 Kotlin 桥接类。
    ///
    /// # Errors
    ///
    /// 宿主未完成初始化或 JNI 调用失败时返回中文错误说明。
    pub fn with_android_bridge<F, T>(f: F) -> Result<T, String>
    where
        F: FnOnce(&mut jni::Env<'_>, &AndroidBridgeHandles) -> Result<T, jni::errors::Error>,
    {
        wait_ready();
        if HANDLES.get().is_none() {
            try_install();
            wait_ready();
        }
        let handles = HANDLES
            .get()
            .ok_or_else(|| "Android 原生桥接尚未完成初始化".to_owned())?;
        handles
            .vm
            .attach_current_thread(|env| f(env, handles))
            .map_err(|error| format!("调用 Android 原生桥接失败：{error}"))
    }

    /// 在附着当前线程的 JNI 域内访问当前活跃 Activity；Activity 不存在时安全返回 `Ok(None)`。
    ///
    /// # Errors
    ///
    /// 宿主尚未就绪或 JNI 调用抛出异常时返回中文错误说明。
    pub fn with_android_activity<F, T>(f: F) -> Result<Option<T>, String>
    where
        F: FnOnce(
            &mut jni::Env<'_>,
            &AndroidBridgeHandles,
            &JObject<'_>,
        ) -> Result<T, jni::errors::Error>,
    {
        with_android_bridge(|env, handles| {
            let local_activity = {
                let guard = activity_slot()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match guard.as_ref() {
                    Some(global) => Some(env.new_local_ref(global)?),
                    None => None,
                }
            };
            let Some(activity) = local_activity else {
                return Ok(None);
            };
            f(env, handles, activity.as_ref()).map(Some)
        })
    }

    /// 通知 Android 原生后台推送控制器同步 `AxonPushService` 与 `WorkManager` 状态。
    pub fn sync_android_push_service(enabled: bool, has_profile: bool, reason: &str) {
        let outcome = with_android_bridge(|env, handles| {
            let j_reason = env.new_string(reason)?;
            env.call_static_method(
                &handles.push_controller_class,
                jni::jni_str!("syncFromRust"),
                jni::jni_sig!("(Landroid/content/Context;ZZLjava/lang/String;)V"),
                &[
                    JValue::Object(handles.app_context.as_ref()),
                    JValue::Bool(enabled),
                    JValue::Bool(has_profile),
                    JValue::Object(j_reason.as_ref()),
                ],
            )?;
            Ok(())
        });
        if let Err(error) = outcome {
            eprintln!("WARNING: 同步 Android 后台推送控制器失败（{reason}）：{error}");
        }
    }
}

#[cfg(not(target_os = "android"))]
mod imp {
    /// 非 Android 平台无需额外的 JVM 验证器注册。
    pub fn install_from_app(_app: &tauri::App) {}

    /// 非 Android 平台直接返回。
    pub fn wait_ready() {}

    /// 非 Android 平台没有系统属性可读。
    pub fn device_model() -> Option<String> {
        None
    }

    /// 非 Android 平台没有系统属性可读。
    pub fn os_version() -> Option<String> {
        None
    }

    /// 非 Android 平台无需同步 Android 原生推送服务。
    pub fn sync_android_push_service(_enabled: bool, _has_profile: bool, _reason: &str) {}
}

#[cfg(target_os = "android")]
pub use imp::{
    clear_activity_context, init_from_background_jni, with_android_activity, with_android_bridge,
};
pub use imp::{device_model, install_from_app, os_version, sync_android_push_service, wait_ready};
