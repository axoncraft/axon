//! 移动端升级：查询发布、下载 APK、拉起系统安装器。
//!
//! 检测不直连 GitHub：手机打不开 `api.github.com` 是常态，改由 daemon 代查，
//! 这里只走网关相对路径，直连与穿透隧道的分流交给 `axon-client-core` 的传输层。
//! 安装是系统行为：只能下载 APK 后拉起安装器，无法像桌面端那样原地替换二进制。

use std::io::{Read, Write};
use std::time::Duration;

use axon_client_core::gateway;
use serde::{Deserialize, Serialize};
use tauri::Manager as _;

/// 检测请求的整体超时：网关要代查 GitHub，给足往返余量。
const CHECK_TIMEOUT: Duration = Duration::from_secs(25);
/// 下载的整体超时：整包几十兆，弱网与隧道下都要留足。
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// 安装包体积上限：超过即视为异常资产，避免把手机存储写满。
const MAX_APK_BYTES: u64 = 256 * 1024 * 1024;
/// 下载分块大小。
const DOWNLOAD_CHUNK: usize = 64 * 1024;

/// 与桌面端 `UpdateCheck` 对齐的检测结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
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
}

/// 查询最新发布：daemon 代查 GitHub，客户端只认相对路径。
#[tauri::command(async)]
pub fn check_update() -> Result<UpdateCheckDto, String> {
    let current = env!("CARGO_PKG_VERSION");
    let path = format!("/update/check?channel=mobile&current={current}");
    let (status, body) = gateway::get_raw_with_timeout(&path, CHECK_TIMEOUT)?;
    if !(200..300).contains(&status) {
        return Err(gateway_failure(status, &body));
    }
    serde_json::from_str(&body).map_err(|error| format!("更新检查结果无法识别：{error}"))
}

/// 下载 APK 到应用缓存目录，返回本地绝对路径。
#[tauri::command(async)]
pub async fn update_download(app: tauri::AppHandle, url: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || download_apk(&app, &url))
        .await
        .map_err(|error| format!("下载任务异常：{error}"))?
}

/// 拉起系统安装器安装已下载的 APK。
#[tauri::command(async)]
pub fn update_install(path: String) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        install_apk_android(&path)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = path;
        Err("当前平台不支持应用内安装".to_owned())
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

/// 把远端 APK 落到缓存目录。
///
/// 只接受 GitHub 资产域内的 HTTPS 地址：下载地址来自网关回执，但「来自哪里」不能
/// 代替「是不是要去那里」，一个被改写的回执足以让客户端去下载任意文件。
fn download_apk(app: &tauri::AppHandle, url: &str) -> Result<String, String> {
    let parsed = url::Url::parse(url).map_err(|error| format!("下载地址不合法：{error}"))?;
    if parsed.scheme() != "https" {
        return Err("下载地址必须是 HTTPS".to_owned());
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if !(host == "github.com" || host.ends_with(".githubusercontent.com")) {
        return Err("下载地址不在 GitHub 资产域内".to_owned());
    }
    let directory = app
        .path()
        .app_cache_dir()
        .map_err(|error| format!("无法定位应用缓存目录：{error}"))?
        .join("updates");
    std::fs::create_dir_all(&directory).map_err(|error| format!("创建下载目录失败：{error}"))?;
    let name = parsed
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .filter(|name| name.to_ascii_lowercase().ends_with(".apk"))
        .unwrap_or("axon-update.apk")
        .to_owned();
    let target = directory.join(name);
    // 旧包先清掉：同名文件残留会被当成刚下载好的新包。
    let _ = std::fs::remove_file(&target);
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(DOWNLOAD_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .new_agent();
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| format!("下载安装包失败：{error}"))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("下载安装包失败：HTTP {status}"));
    }
    let mut reader = response.body_mut().as_reader();
    let mut file =
        std::fs::File::create(&target).map_err(|error| format!("创建安装包文件失败：{error}"))?;
    let mut buffer = vec![0u8; DOWNLOAD_CHUNK];
    let mut total: u64 = 0;
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| format!("读取安装包失败：{error}"))?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > MAX_APK_BYTES {
            drop(file);
            let _ = std::fs::remove_file(&target);
            return Err(format!(
                "安装包超过 {} MB 上限",
                MAX_APK_BYTES / 1024 / 1024
            ));
        }
        file.write_all(&buffer[..read])
            .map_err(|error| format!("写入安装包失败：{error}"))?;
    }
    file.flush()
        .map_err(|error| format!("写入安装包失败：{error}"))?;
    if total == 0 {
        drop(file);
        let _ = std::fs::remove_file(&target);
        return Err("下载到的安装包为空".to_owned());
    }
    Ok(target.to_string_lossy().to_string())
}

/// Android 侧拉起系统安装器。
#[cfg(target_os = "android")]
fn install_apk_android(path: &str) -> Result<(), String> {
    use jni::objects::JValue;

    let target = std::path::Path::new(path);
    if !target.is_file() {
        return Err("安装包不存在，请重新下载".to_owned());
    }
    let absolute = target.to_string_lossy().to_string();
    let launched = crate::android_tls::with_android_bridge(|env, handles| {
        let java_path = env.new_string(&absolute)?;
        let result = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("installApk"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Z"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Object(java_path.as_ref()),
            ],
        )?;
        result.z()
    })?;
    if launched {
        Ok(())
    } else {
        Err("系统未接受安装请求，请在系统设置里允许安装未知应用后重试".to_owned())
    }
}
