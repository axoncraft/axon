//! 移动端升级：查询发布、双通道下载 APK、查询安装授权与拉起系统安装器。
//!
//! 检测不直连 GitHub：手机打不开 `api.github.com` 是常态，改由 daemon 代查，
//! 这里只走网关相对路径，直连与穿透隧道的分流交给 `axon-client-core` 的传输层。
//! 下载支持直连优先、失败或偏好开启时自动切换为经已配对 Daemon 网关流式代理下载。

use std::time::Duration;

use axon_client_core::gateway;
use serde::{Deserialize, Serialize};

/// 检测请求的整体超时：网关要代查 GitHub，给足往返余量。
const CHECK_TIMEOUT: Duration = Duration::from_secs(25);

/// 与桌面端 `UpdateCheck` 对齐的检测结果。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateCheckDto {
    /// 当前版本。
    pub current: String,
    /// 远端最新版本；查询失败时为空。
    pub latest: String,
    /// 是否存在可用更新。
    pub update_available: bool,
    /// 发布页地址。
    pub release_url: String,
    /// APK 下载地址；该发布没有 APK 资产时为空。
    pub download_url: String,
    /// 发布时间。
    pub published_at: String,
    /// 失败原因；成功时为空。
    pub error: String,
    /// 失败时的下一步动作；成功时为空。
    pub hint: String,
    /// 更新说明正文。
    #[serde(default)]
    pub release_notes: String,
    /// 匹配到的安装包文件名。
    #[serde(default)]
    pub asset_name: String,
    /// 安装包体积（字节）。
    #[serde(default)]
    pub asset_size: u64,
    /// 安装包期望 SHA-256。
    #[serde(default)]
    pub asset_sha256: String,
    /// 网关是否支持代理下载。
    #[serde(default)]
    pub proxy_available: bool,
}

/// 移动端安装调用结构化回执。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileInstallOutcome {
    /// 状态：`launched` | `permission_required` | `missing_file` | `unsupported` | `failed`。
    pub status: String,
    /// 中文提示说明。
    pub message: String,
}

/// 查询最新发布：daemon 代查 GitHub，客户端只认相对路径（卸载至阻塞池）。
#[tauri::command]
pub async fn check_update() -> Result<UpdateCheckDto, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let current = env!("CARGO_PKG_VERSION");
        let path = format!("/update/check?channel=mobile&current={current}");
        let (status, body) = gateway::get_raw_with_timeout(&path, CHECK_TIMEOUT)?;
        if !(200..300).contains(&status) {
            return Err(gateway_failure(status, &body));
        }
        serde_json::from_str(&body).map_err(|error| format!("更新检查结果无法识别：{error}"))
    })
    .await
    .map_err(|error| format!("更新检查任务异常：{error}"))?
}

/// 同步执行一次更新检查并原样返回服务端 JSON；失败返回空串。
///
/// 供 Android `WorkManager` 的后台任务直接调用：那条链路没有 Tauri runtime，
/// 不能走 `spawn_blocking`，只能在 Worker 线程里同步阻塞。
pub fn check_update_blocking() -> String {
    let current = env!("CARGO_PKG_VERSION");
    let path = format!("/update/check?channel=mobile&current={current}");
    match gateway::get_raw_with_timeout(&path, CHECK_TIMEOUT) {
        Ok((status, body)) if (200..300).contains(&status) => body,
        Ok((status, body)) => {
            eprintln!("WARNING: 后台更新检查返回 {status}：{body}");
            String::new()
        }
        Err(error) => {
            eprintln!("WARNING: 后台更新检查失败：{error}");
            String::new()
        }
    }
}

/// 下载 APK 到应用缓存目录，返回本地绝对路径（支持直连优先 + 网关代理兜底与断点续传）。
#[tauri::command]
pub async fn update_download(
    app: tauri::AppHandle,
    url: String,
    version: Option<String>,
    expected_sha256: Option<String>,
    prefer_proxy: Option<bool>,
) -> Result<String, String> {
    let ver = version.unwrap_or_default();
    let sha = expected_sha256.unwrap_or_default();
    let proxy = prefer_proxy.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        super::update_download::download_apk_smart(&app, &url, &ver, &sha, proxy)
    })
    .await
    .map_err(|error| format!("下载任务异常：{error}"))?
}

/// 取消正在进行的移动端更新下载（保留断点文件）。
#[tauri::command]
pub async fn update_cancel(app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        super::update_download::cancel_active_download(&app);
    })
    .await
    .map_err(|error| format!("取消下载任务异常：{error}"))
}

/// 查询当前应用是否已具备安装未知来源应用权限。
#[tauri::command]
pub async fn mobile_can_install_packages() -> bool {
    #[cfg(target_os = "android")]
    {
        tauri::async_runtime::spawn_blocking(|| {
            crate::android_tls::with_android_bridge(|env, handles| {
                use jni::objects::JValue;
                let result = env.call_static_method(
                    &handles.native_ui_class,
                    jni::jni_str!("canRequestPackageInstalls"),
                    jni::jni_sig!("(Landroid/content/Context;)Z"),
                    &[JValue::Object(handles.app_context.as_ref())],
                )?;
                result.z()
            })
            .unwrap_or(false)
        })
        .await
        .unwrap_or(false)
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// 拉起系统安装器安装已下载的 APK，返回结构化状态（强校验路径位于应用私有更新缓存目录）。
#[tauri::command]
pub async fn update_install_status(
    app: tauri::AppHandle,
    path: String,
) -> Result<MobileInstallOutcome, String> {
    #[cfg(target_os = "android")]
    {
        tauri::async_runtime::spawn_blocking(move || install_apk_android_status(&app, &path))
            .await
            .map_err(|error| format!("安装任务异常：{error}"))?
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, path);
        Ok(MobileInstallOutcome {
            status: "unsupported".to_owned(),
            message: "当前平台不支持应用内安装，请前往商店或发布页获取新版".to_owned(),
        })
    }
}

/// 兼容旧版命令：拉起系统安装器安装已下载的 APK。
#[tauri::command]
pub async fn update_install(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let outcome = update_install_status(app, path).await?;
    if outcome.status == "launched" {
        Ok(())
    } else {
        Err(outcome.message)
    }
}

/// 网关拒绝时的中文结论。
fn gateway_failure(status: u16, body: &str) -> String {
    let code = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    match (status, code.as_deref()) {
        (401, _) => "后台服务拒绝了这次请求，请重新配对主机".to_owned(),
        (_, Some(code)) => format!("后台服务返回 {status}：{code}"),
        _ => format!("后台服务返回 {status}"),
    }
}

/// 校验安装路径必须落在应用私有 `cache_dir/updates/*.apk` 内，防止外部存储任意 APK 注入。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn validate_updates_apk_path(
    updates_dir: &std::path::Path,
    raw_path: &str,
) -> Option<std::path::PathBuf> {
    let canonical_root = std::fs::canonicalize(updates_dir).ok()?;
    let canonical_target = std::fs::canonicalize(std::path::Path::new(raw_path)).ok()?;
    if !canonical_target.is_file() || !canonical_target.starts_with(&canonical_root) {
        return None;
    }
    let is_apk = canonical_target
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("apk"));
    is_apk.then_some(canonical_target)
}

/// Android 侧拉起系统安装器并返回结构化状态。
#[cfg(target_os = "android")]
fn install_apk_android_status(
    app: &tauri::AppHandle,
    path: &str,
) -> Result<MobileInstallOutcome, String> {
    use jni::objects::{JString, JValue};
    use tauri::Manager;

    let updates_dir = app
        .path()
        .app_cache_dir()
        .map_err(|error| format!("无法定位应用缓存目录：{error}"))?
        .join("updates");
    let Some(canonical) = validate_updates_apk_path(&updates_dir, path) else {
        return Ok(MobileInstallOutcome {
            status: "missing_file".to_owned(),
            message: "安装包不存在或路径不受信任，请重新下载".to_owned(),
        });
    };
    let absolute = canonical.to_string_lossy().to_string();
    let status = crate::android_tls::with_android_bridge(|env, handles| {
        let java_path = env.new_string(&absolute)?;
        let result = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("installApkStatus"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Object(java_path.as_ref()),
            ],
        )?;
        let j_obj = result.l()?;
        let j_str = env.cast_local::<JString>(j_obj)?;
        j_str.try_to_string(env)
    })?;

    let outcome = match status.as_str() {
        "launched" => MobileInstallOutcome {
            status,
            message: "已拉起系统安装器".to_owned(),
        },
        "permission_required" => MobileInstallOutcome {
            status,
            message: "请在系统设置中允许安装未知应用，授权后返回 Axon 将自动继续安装".to_owned(),
        },
        "missing_file" => MobileInstallOutcome {
            status,
            message: "安装包文件不存在，请重新下载".to_owned(),
        },
        _ => MobileInstallOutcome {
            status: "failed".to_owned(),
            message: "系统未接受安装请求，请检查系统安装权限后重试".to_owned(),
        },
    };
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::validate_updates_apk_path;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new() -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir()
                .join(format!("axon-mobile-test-{}-{stamp}", std::process::id()));
            std::fs::create_dir_all(&path).expect("创建测试临时目录");
            Self(path)
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rejects_external_or_non_apk_install_paths() {
        let dir = TempTestDir::new();
        let updates = dir.0.join("updates");
        let outside = dir.0.join("outside");
        std::fs::create_dir_all(&updates).expect("创建 updates 目录");
        std::fs::create_dir_all(&outside).expect("创建 outside 目录");

        let valid_apk = updates.join("axon-0.0.9.apk");
        let bad_ext = updates.join("axon-0.0.9.zip");
        let evil_apk = outside.join("evil.apk");
        std::fs::write(&valid_apk, b"apk").expect("写合法 apk");
        std::fs::write(&bad_ext, b"zip").expect("写 zip");
        std::fs::write(&evil_apk, b"evil").expect("写外部 apk");

        assert!(validate_updates_apk_path(&updates, &valid_apk.to_string_lossy()).is_some());
        assert!(validate_updates_apk_path(&updates, &bad_ext.to_string_lossy()).is_none());
        assert!(validate_updates_apk_path(&updates, &evil_apk.to_string_lossy()).is_none());
    }
}
