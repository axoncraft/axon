//! 移动端对话渲染、看板与深链所需网关转发及状态命令。
//!
//! 本模块所有远端读写均通过 `axon-client-core` 经 HTTP 控制面完成，遵守移动端
//! 零本地数据库、零本地执行器边界。

use axon_client_core::config::ConfigReadResponse;
use axon_client_core::deep_link::{DeepLinkTarget, parse_action_deep_link, parse_deep_link};
use axon_client_core::documents::SkillDto;
use axon_client_core::workspace_files_gateway::{
    FileEntryDto, fetch_bytes, fetch_text, is_directory, list_entries,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{android_tls, notifications};

const BINARY_SNIFF_BYTES: usize = 8192;

/// 与 `@axon/ui-core` `FileTextItem` 对齐的文件文本结构。
#[derive(Debug, Clone, Serialize)]
pub struct FileTextDto {
    /// 展示路径。
    pub path: String,
    /// 绝对展示路径。
    pub absolute_path: String,
    /// UTF-8 正文内容；二进制文件留空。
    pub content: String,
    /// 是否超出读取上限被截断。
    pub truncated: bool,
    /// 是否判定为二进制文件。
    pub binary: bool,
}

/// 与 `@axon/ui-core` `PathStatItem` 对齐的路径探测结果。
#[derive(Debug, Clone, Serialize)]
pub struct PathStatDto {
    /// 目标是否为目录。
    pub is_dir: bool,
    /// 绝对路径。
    pub absolute_path: String,
    /// 展示路径。
    pub display_path: String,
}

/// 移动端共享接收载荷（OS Share Sheet）。
#[derive(Debug, Clone, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedPayloadDto {
    /// 载荷类型：`"text"`、`"image"` 或 `"file"`。
    pub kind: String,
    /// 共享纯文本正文。
    pub text: Option<String>,
    /// 共享附件文件名。
    pub name: Option<String>,
    /// 共享附件 Base64 内容。
    pub data_base64: Option<String>,
}

/// 移动端深链解析结构（WBS 8.3.1）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeepLinkTargetDto {
    /// 目标会话标识。
    pub session_id: String,
    /// 可选 Interaction 标识。
    pub interaction_id: Option<String>,
    /// 可选轮次标识。
    pub turn_id: Option<String>,
    /// 可选提问 call ID。
    pub call_id: Option<String>,
    /// 可选快捷动作名称（来自 `axon://action/<action>`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
}

impl From<DeepLinkTarget> for DeepLinkTargetDto {
    fn from(value: DeepLinkTarget) -> Self {
        Self {
            session_id: value.session_id,
            interaction_id: value.interaction_id,
            turn_id: value.turn_id,
            call_id: value.call_id,
            action: None,
        }
    }
}

fn cloud_display(root: &str, relative: &str) -> String {
    let trimmed = relative.trim().replace('\\', "/");
    let root_norm = root
        .trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned();
    if let Some(rest) = trimmed.strip_prefix(&root_norm) {
        rest.trim_start_matches('/').to_owned()
    } else {
        trimmed.trim_start_matches("./").to_owned()
    }
}

fn cloud_absolute(root: &str, relative: &str) -> String {
    let trimmed = relative.trim().replace('\\', "/");
    if trimmed.starts_with('/') || (trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':') {
        return trimmed;
    }
    let root_norm = root
        .trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned();
    let rel = trimmed.trim_start_matches("./").trim_start_matches('/');
    if root_norm.is_empty() || rel.is_empty() {
        root_norm
    } else {
        format!("{root_norm}/{rel}")
    }
}

#[cfg(target_os = "android")]
fn take_android_pending_deep_link() -> Option<String> {
    use jni::objects::JString;

    let outcome = android_tls::with_android_bridge(|env, handles| {
        let value = env.call_static_method(
            &handles.deeplink_class,
            jni::jni_str!("takePending"),
            jni::jni_sig!("()Ljava/lang/String;"),
            &[],
        )?;
        let obj = value.l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let j_str = env.cast_local::<JString>(obj)?;
        let decoded = j_str.try_to_string(env)?;
        Ok(Some(decoded))
    });
    match outcome {
        Ok(found) => found,
        Err(reason) => {
            eprintln!("WARNING: 读取 Android 待消费深链失败：{reason}");
            None
        }
    }
}

#[cfg(not(target_os = "android"))]
fn take_android_pending_deep_link() -> Option<String> {
    None
}

/// 读取远端基础配置快照（模型目录与默认思考强度）。
#[tauri::command(async)]
pub fn config_read() -> Result<ConfigReadResponse, String> {
    android_tls::wait_ready();
    axon_client_core::config::config_read()
}

/// 读取用量分布统计（按模型或供应商）。
#[tauri::command(async)]
pub fn usage_distribution(
    dimension: Option<String>,
    period: Option<String>,
) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::usage::usage_distribution(dimension, period)
}

/// 读取用量延迟与效率诊断。
#[tauri::command(async)]
pub fn usage_diagnostics(period: Option<String>) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::usage::usage_diagnostics(period)
}

/// 读取最近请求事件日志（游标分页）。
#[tauri::command(async)]
pub fn usage_events(
    model: Option<String>,
    source: Option<String>,
    status: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::usage::usage_events(model, source, status, cursor, limit)
}

/// 读取单条记忆详情。
#[tauri::command(async)]
pub fn memory_get(memory_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::memory_get(memory_id)
}

/// 新增或更新远端记忆。
#[tauri::command(async)]
pub fn memory_write(input: Value) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::memory_write(input)
}

/// 遗忘远端记忆。
#[tauri::command(async)]
pub fn memory_forget(memory_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::memory_forget(memory_id)
}

/// 归档远端记忆。
#[tauri::command(async)]
pub fn memory_archive(memory_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::memory_archive(memory_id)
}

/// 恢复已归档远端记忆。
#[tauri::command(async)]
pub fn memory_unarchive(memory_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::memory_unarchive(memory_id)
}

/// 立即整理远端记忆索引。
#[tauri::command(async)]
pub fn memory_consolidate() -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::memory_consolidate()
}

/// 删除远端记忆。
#[tauri::command(async)]
pub fn memory_remove(memory_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::memory_remove(memory_id)
}

/// 读取定时任务配置（供 cron 会话锁定模型/推理强度）。
#[tauri::command(async)]
pub fn cron_get(job_id: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::automation::cron_get(job_id)
}

/// 读取云端输入框历史草稿列表。
#[tauri::command(async)]
pub fn input_history_list() -> Result<Vec<String>, String> {
    axon_client_core::input_history::input_history_list()
}

/// 追加一条输入框历史记录。
#[tauri::command(async)]
pub fn input_history_append(text: String) -> Result<Vec<String>, String> {
    axon_client_core::input_history::input_history_append(text)
}

/// 查询远端 MCP 运行态。
#[tauri::command(async)]
pub fn mcp_runtime_status(cwd: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::mcp_runtime::mcp_runtime_status(cwd)
}

/// 刷新远端 MCP 运行态。
#[tauri::command(async)]
pub fn mcp_runtime_refresh(cwd: String) -> Result<Value, String> {
    android_tls::wait_ready();
    axon_client_core::mcp_runtime::mcp_runtime_refresh(cwd)
}

/// 列出远端可用技能。
#[tauri::command(async)]
pub fn skills_list() -> Result<Vec<SkillDto>, String> {
    android_tls::wait_ready();
    axon_client_core::documents::skills_list()
}

/// 经网关列出工作区目录子项。
#[tauri::command(async)]
pub fn workspace_list_entries(
    root: String,
    relative_path: Option<String>,
) -> Result<Vec<FileEntryDto>, String> {
    android_tls::wait_ready();
    list_entries(&root, relative_path.as_deref().unwrap_or_default())
}

/// 移动端占位选择入口：引导使用对话栏相册选择或粘贴图片，避免桌面 dialog 未注册报错。
#[tauri::command(async)]
pub fn attachment_pick() -> Result<Vec<Value>, String> {
    Err("移动端请使用顶部相册按钮或粘贴图片添加附件".to_owned())
}

/// 经网关读取工作区文本文件。
#[tauri::command(async)]
pub fn workspace_read_file(root: String, relative_path: String) -> Result<FileTextDto, String> {
    android_tls::wait_ready();
    let (text, truncated) = fetch_text(&root, &relative_path)?;
    let bytes = text.as_bytes();
    let binary = bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0);
    Ok(FileTextDto {
        path: cloud_display(&root, &relative_path),
        absolute_path: cloud_absolute(&root, &relative_path),
        content: if binary { String::new() } else { text },
        truncated: truncated && !binary,
        binary,
    })
}

/// 与 `@axon/ui-core` `FileBytesItem` 对齐的文件二进制/图片结构。
#[derive(Debug, Clone, Serialize)]
pub struct FileBytesDto {
    /// 展示路径。
    pub path: String,
    /// 绝对展示路径。
    pub absolute_path: String,
    /// 服务端或扩展名判定的 MIME 类型。
    pub mime: String,
    /// 文件原始内容（base64）。
    pub data_base64: String,
    /// 是否超出读取上限被截断。
    pub truncated: bool,
}

/// 经网关读取工作区原始字节（图片/PDF 等）。
#[tauri::command(async)]
pub fn workspace_read_bytes(root: String, relative_path: String) -> Result<FileBytesDto, String> {
    android_tls::wait_ready();
    let (base64, mime) = fetch_bytes(&root, &relative_path)?;
    Ok(FileBytesDto {
        path: cloud_display(&root, &relative_path),
        absolute_path: cloud_absolute(&root, &relative_path),
        mime,
        data_base64: base64,
        truncated: false,
    })
}

/// 经网关探测工作区路径是否为目录。
#[tauri::command(async)]
pub fn workspace_stat_path(root: String, relative_path: String) -> PathStatDto {
    android_tls::wait_ready();
    let abs = cloud_absolute(&root, &relative_path);
    let disp = cloud_display(&root, &relative_path);
    let is_dir = !abs.is_empty() && is_directory(&abs).unwrap_or(false);
    PathStatDto {
        is_dir,
        absolute_path: abs,
        display_path: disp,
    }
}

/// 同步移动端前后台可见态：切入后台立即释放语音采集与服务端租约。
#[tauri::command(async)]
pub fn mobile_set_foreground(foreground: bool) {
    notifications::set_foreground(foreground);
    if foreground {
        // 回到前台顺手刷新推送偏好：用户在别处改过通知预览策略也能马上生效。
        std::thread::spawn(notifications::refresh_push_preferences);
        crate::background_push::sync_android_policy("foreground_resume");
    } else {
        axon_client_core::voice::stop_active_session();
    }
}

/// 移动端系统通知与推送偏好回执。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileNotificationPrefsDto {
    /// 系统通知权限：`granted` 或 `denied`。
    pub permission: &'static str,
    /// 网关是否开启离线推送。
    pub push_enabled: bool,
    /// 通知预览策略：`redacted`（隐藏正文）或 `summary`（显示摘要）。
    pub preview_mode: &'static str,
}

#[cfg(target_os = "android")]
fn android_notification_permission() -> &'static str {
    use jni::objects::JValue;

    let granted = android_tls::with_android_bridge(|env, handles| {
        let res = env.call_static_method(
            &handles.notifier_class,
            jni::jni_str!("hasPermission"),
            jni::jni_sig!("(Landroid/content/Context;)Z"),
            &[JValue::Object(handles.app_context.as_ref())],
        )?;
        res.z()
    })
    .unwrap_or(false);
    if granted { "granted" } else { "denied" }
}

#[cfg(not(target_os = "android"))]
fn android_notification_permission() -> &'static str {
    "granted"
}

/// 读取系统通知权限与网关推送偏好，并刷新一次网关侧配置。
#[tauri::command(async)]
pub fn mobile_notification_prefs() -> MobileNotificationPrefsDto {
    android_tls::wait_ready();
    // 配置刷新不阻塞界面：先回上次结论，后台线程再更新；前台回来时会再核一次。
    std::thread::spawn(notifications::refresh_push_preferences);
    let (push_enabled, preview) = notifications::push_preferences();
    MobileNotificationPrefsDto {
        permission: android_notification_permission(),
        push_enabled,
        preview_mode: preview.as_str(),
    }
}

/// 打开系统应用设置页：通知被拒绝时由设置页把用户送过去。
#[cfg(target_os = "android")]
#[tauri::command(async)]
pub fn mobile_open_app_settings() -> Result<(), String> {
    use jni::objects::JValue;

    let opened = android_tls::with_android_bridge(|env, handles| {
        let res = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("openAppSettings"),
            jni::jni_sig!("(Landroid/content/Context;)Z"),
            &[JValue::Object(handles.app_context.as_ref())],
        )?;
        res.z()
    })?;
    if opened {
        Ok(())
    } else {
        Err("无法打开系统应用设置页".to_owned())
    }
}

/// 非 Android 平台没有可跳转的应用设置页。
#[cfg(not(target_os = "android"))]
#[tauri::command(async)]
pub fn mobile_open_app_settings() -> Result<(), String> {
    Err("当前平台不支持从应用内跳转系统设置".to_owned())
}

#[cfg(target_os = "android")]
fn take_android_pending_share() -> Option<String> {
    use jni::objects::JString;

    let outcome = android_tls::with_android_bridge(|env, handles| {
        let value = env.call_static_method(
            &handles.share_class,
            jni::jni_str!("takePending"),
            jni::jni_sig!("()Ljava/lang/String;"),
            &[],
        )?;
        let obj = value.l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let j_str = env.cast_local::<JString>(obj)?;
        let decoded = j_str.try_to_string(env)?;
        Ok(Some(decoded))
    });
    match outcome {
        Ok(found) => found,
        Err(reason) => {
            eprintln!("WARNING: 读取 Android 系统分享内容失败：{reason}");
            None
        }
    }
}

#[cfg(not(target_os = "android"))]
fn take_android_pending_share() -> Option<String> {
    None
}

/// 消费一条来自系统 Share Sheet 传入的文本或图片。
#[tauri::command(async)]
pub fn mobile_consume_share() -> Result<Option<SharedPayloadDto>, String> {
    let Some(raw) = take_android_pending_share() else {
        return Ok(None);
    };
    serde_json::from_str::<SharedPayloadDto>(&raw)
        .map(Some)
        .map_err(|error| format!("解析系统分享内容失败：{error}"))
}

/// 消费一条待处理的 `axon://session/...`、`axon://action/...` 深链或通知直达目标。
#[tauri::command(async)]
pub fn mobile_consume_deep_link() -> Result<Option<DeepLinkTargetDto>, String> {
    if let Some(raw) = take_android_pending_deep_link() {
        if let Ok(target) = parse_deep_link(&raw) {
            return Ok(Some(DeepLinkTargetDto::from(target)));
        }
        if let Ok(action) = parse_action_deep_link(&raw) {
            return Ok(Some(DeepLinkTargetDto {
                session_id: String::new(),
                interaction_id: None,
                turn_id: None,
                call_id: None,
                action: Some(action),
            }));
        }
        return parse_deep_link(&raw).map(DeepLinkTargetDto::from).map(Some);
    }
    if let Some(session_id) = axon_client_core::session_context::take_pending_open() {
        return Ok(Some(DeepLinkTargetDto {
            session_id,
            interaction_id: None,
            turn_id: None,
            call_id: None,
            action: None,
        }));
    }
    Ok(None)
}

/// 注入并校验一条 `axon://session/...` 深链目标（供通知卡片跳转与本地联调）。
#[tauri::command(async)]
pub fn mobile_push_deep_link(uri: String) -> Result<DeepLinkTargetDto, String> {
    let parsed = parse_deep_link(&uri)?;
    axon_client_core::session_context::remember_pending_open(&parsed.session_id);
    Ok(DeepLinkTargetDto::from(parsed))
}

#[cfg(target_os = "android")]
fn call_native_system_bars(dark: bool) {
    use jni::objects::JValue;

    let _ = android_tls::with_android_activity(|env, handles, activity| {
        let res = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("setSystemBarsDark"),
            jni::jni_sig!("(Landroid/content/Context;Z)Z"),
            &[JValue::Object(activity), JValue::Bool(dark)],
        )?;
        res.z()
    });
}

#[cfg(not(target_os = "android"))]
fn call_native_system_bars(_dark: bool) {}

#[cfg(target_os = "android")]
fn call_native_haptic(kind: &str) {
    use jni::objects::JValue;

    let _ = android_tls::with_android_activity(|env, handles, activity| {
        let j_kind = env.new_string(kind)?;
        let res = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("haptic"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Z"),
            &[JValue::Object(activity), JValue::Object(j_kind.as_ref())],
        )?;
        res.z()
    });
}

#[cfg(not(target_os = "android"))]
fn call_native_haptic(_kind: &str) {}

/// 根据当前明暗主题同步系统状态栏与导航栏图标极性。
#[tauri::command(async)]
pub fn mobile_sync_system_bars(dark: bool) {
    call_native_system_bars(dark);
}

/// 触发一次原生触觉反馈（`selection` / `long_press` / `confirm`）。
#[tauri::command(async)]
pub fn mobile_haptic(kind: String) {
    call_native_haptic(&kind);
}

/// 原生安全区、IME 与手势边界（CSS 逻辑像素）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeInsetsDto {
    /// 顶部安全区高度。
    pub safe_top: f64,
    /// 右侧安全区宽度。
    pub safe_right: f64,
    /// 底部安全区高度。
    pub safe_bottom: f64,
    /// 左侧安全区宽度。
    pub safe_left: f64,
    /// 原生 IME 底部占用高度。
    pub ime_bottom: f64,
    /// 系统左侧边缘返回手势热区宽度。
    pub gesture_left: f64,
    /// 系统右侧边缘返回手势热区宽度。
    pub gesture_right: f64,
    /// 当前系统导航模式（`gesture` / `buttons` / `unknown`）。
    pub nav_mode: String,
    /// 宿主根视图宽度（逻辑像素）。
    pub root_width: f64,
    /// 宿主根视图高度（逻辑像素）。
    pub root_height: f64,
}

/// 移动端硬件与系统导航能力探测结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileDeviceCapabilitiesDto {
    /// 是否连接外接物理键盘。
    pub has_hardware_keyboard: bool,
    /// 系统导航模式（`gesture` / `buttons` / `unknown`）。
    pub nav_mode: String,
    /// 最近一次缓存的原生安全区与 IME 尺寸。
    pub insets: Option<NativeInsetsDto>,
}

impl Default for MobileDeviceCapabilitiesDto {
    fn default() -> Self {
        Self {
            has_hardware_keyboard: false,
            nav_mode: "unknown".to_owned(),
            insets: None,
        }
    }
}

#[cfg(target_os = "android")]
fn read_native_device_capabilities() -> MobileDeviceCapabilitiesDto {
    use jni::objects::{JString, JValue};

    let outcome = android_tls::with_android_bridge(|env, handles| {
        let value = env.call_static_method(
            &handles.native_ui_class,
            jni::jni_str!("deviceCapabilities"),
            jni::jni_sig!("(Landroid/content/Context;)Ljava/lang/String;"),
            &[JValue::Object(handles.app_context.as_ref())],
        )?;
        let obj = value.l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let j_str = env.cast_local::<JString>(obj)?;
        let decoded = j_str.try_to_string(env)?;
        Ok(Some(decoded))
    });
    match outcome {
        Ok(Some(raw)) => {
            serde_json::from_str::<MobileDeviceCapabilitiesDto>(&raw).unwrap_or_default()
        }
        _ => MobileDeviceCapabilitiesDto::default(),
    }
}

#[cfg(not(target_os = "android"))]
fn read_native_device_capabilities() -> MobileDeviceCapabilitiesDto {
    MobileDeviceCapabilitiesDto::default()
}

/// 读取当前移动宿主的外接物理键盘、系统导航模式与原生安全区缓存。
#[tauri::command(async)]
pub fn mobile_device_capabilities() -> MobileDeviceCapabilitiesDto {
    read_native_device_capabilities()
}
