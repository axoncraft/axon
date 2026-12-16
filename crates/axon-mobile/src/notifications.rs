//! 移动端在线/后台系统通知与前后台统一静默分流。
//!
//! 规则：
//! - 前台不弹系统通知：应用位于前台时，一律绝不调用 Android 原生系统通知栏，
//!   同时向前端广播 `axon://session-activity` 与 `axon://local-notice`，由界面侧按当前浏览会话决定是否展示应用内活态横幅；
//! - 应用处于后台且 `notifications_enabled` 开启时，弹出 Axon 原生系统通知，
//!   附带 `axon://session/<sessionId>` 深链直达对应会话；
//! - 在线会话流与后台全局推送流通过同一套 `noticeId` 去重状态机联动，同一事件不重复弹窗或重复提示。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use axon_client_core::conversation::wire::StreamEvent;
use axon_client_core::deep_link::{DeepLinkTarget, build_session_deep_link};
use axon_client_core::mobile_push_state::MobilePushCursorStore;
use axon_client_core::notifications::{
    NotificationPreview, NotificationState, notification_copy_with_preview,
};
use tauri::{AppHandle, Emitter};

/// 与前端 `ipc.ts` 一致的会话活动事件名。
pub const SESSION_ACTIVITY_EVENT: &str = "axon://session-activity";

/// 移动端本地通知广播事件名（供调试与前端观察）。
pub const MOBILE_NOTICE_EVENT: &str = "axon://local-notice";

// Android 后台服务或 Worker 冷启时默认按后台态处理，避免未打开 Activity 前误当成前台吞掉系统通知；
// 桌面预览壳没有独立 Application 生命周期，保持默认前台态由 `visibilitychange` 驱动。
#[cfg(target_os = "android")]
static FOREGROUND: AtomicBool = AtomicBool::new(false);
#[cfg(not(target_os = "android"))]
static FOREGROUND: AtomicBool = AtomicBool::new(true);

/// 网关侧离线推送开关；只用于界面回显与统计，在线通知不依赖它。
static PUSH_ENABLED: AtomicBool = AtomicBool::new(false);

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

fn notification_state() -> &'static Mutex<NotificationState> {
    static STATE: OnceLock<Mutex<NotificationState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(NotificationState::default()))
}

fn active_session_slot() -> &'static Mutex<Option<String>> {
    static SLOT: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn preview_slot() -> &'static Mutex<NotificationPreview> {
    static SLOT: OnceLock<Mutex<NotificationPreview>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(NotificationPreview::default()))
}

/// 登记移动端 `AppHandle`，供后台推送消费线程在前台静默刷新 UI 红点时使用。
pub fn install_app_handle(app: AppHandle) {
    let _ = APP_HANDLE.set(app);
}

/// 读取网关的推送偏好：是否开启离线推送，以及通知预览策略。
///
/// 在线系统通知同样遵守 `remote.push.default_privacy_mode`：设为隐藏正文时，
/// 锁屏与通知栏只提示「有新回复」，不展示对话内容。
pub fn refresh_push_preferences() {
    let Ok(base) = axon_client_core::gateway::base_url() else {
        return;
    };
    let token = axon_client_core::gateway::api_token();
    match axon_client_core::mobile_push::list_push_devices(&base, token.as_deref()) {
        Ok(response) => {
            PUSH_ENABLED.store(response.push_enabled, Ordering::Relaxed);
            let parsed = NotificationPreview::parse(&response.default_privacy_mode);
            *preview_slot()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = parsed;
        }
        // 网关不可达时保持上次结论；首次启动按隐私安全的隐藏正文兜底。
        Err(error) => eprintln!("WARNING: 读取推送偏好失败：{error}"),
    }
}

/// 当前推送偏好快照，供界面回显。
#[must_use]
pub fn push_preferences() -> (bool, NotificationPreview) {
    let enabled = PUSH_ENABLED.load(Ordering::Relaxed);
    let preview = *preview_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (enabled, preview)
}

/// 更新移动端前后台可见态。
pub fn set_foreground(foreground: bool) {
    FOREGROUND.store(foreground, Ordering::Relaxed);
}

/// 读取当前移动端前后台可见态。
#[must_use]
pub fn is_foreground() -> bool {
    FOREGROUND.load(Ordering::Relaxed)
}

/// 登记当前正在浏览的会话标识；保留与现有前端 IPC 契约兼容。
pub fn set_active_session(session_id: &str) {
    let trimmed = session_id.trim();
    let mut slot = active_session_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    };
}

/// 判断是否应弹出系统通知：仅当应用位于后台且用户开启系统通知开关时返回 `true`。
///
/// 移动端前台任意页面与任意会话统一静默，不再因为停留在其他会话而弹系统通知。
#[must_use]
pub const fn should_dispatch_system_notice(foreground: bool, notifications_enabled: bool) -> bool {
    !foreground && notifications_enabled
}

/// 校验并占领一条通知唯一标识的投递资格（跨在线流与后台推送流共用）。
///
/// 首次见到返回 `true` 并登记；已登记过的重复标识返回 `false`。
#[must_use]
pub fn claim_notice_delivery(notice_id: &str) -> bool {
    notification_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .should_emit_online_notification(notice_id)
}

/// 登记一条已被外部（例如前台静默消费或系统推送）投递过的通知标识。
pub fn mark_notice_delivered(notice_id: &str) {
    notification_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .mark_delivered(notice_id);
}

/// 向前端广播一次会话活动提示（若已进入 Tauri 宿主）。
pub fn emit_session_activity(
    notice_id: &str,
    status: &str,
    title: &str,
    session_id: &str,
    foreground: bool,
) {
    if let Some(app) = APP_HANDLE.get() {
        let _ = app.emit(
            SESSION_ACTIVITY_EVENT,
            serde_json::json!({
                "id": notice_id,
                "status": status,
                "title": title,
                "sessionId": session_id,
                "foreground": foreground,
            }),
        );
    }
}

fn emit_local_notice_to_app(
    app: &AppHandle,
    title: &str,
    body: &str,
    status: &str,
    session_id: &str,
    deep_link: &str,
    preview: &str,
) {
    let _ = app.emit(
        MOBILE_NOTICE_EVENT,
        serde_json::json!({
            "title": title,
            "body": body,
            "status": status,
            "sessionId": session_id,
            "deepLink": deep_link,
            "preview": preview,
        }),
    );
}

/// 前台收到跨会话推送或在线完成事件时，向前端发送应用内活态横幅事件（不弹系统通知）。
pub fn emit_foreground_local_notice(
    title: &str,
    body: &str,
    status: &str,
    session_id: &str,
    deep_link: &str,
    preview: &str,
) {
    if let Some(app) = APP_HANDLE.get() {
        emit_local_notice_to_app(app, title, body, status, session_id, deep_link, preview);
    }
}

#[cfg(target_os = "android")]
fn show_android_notification(
    channel_id: &str,
    notice_id: i32,
    title: &str,
    body: &str,
    link: &str,
) {
    use jni::objects::JValue;

    let res = crate::android_tls::with_android_bridge(|env, handles| {
        let j_channel = env.new_string(channel_id)?;
        let j_title = env.new_string(title)?;
        let j_body = env.new_string(body)?;
        let j_link = env.new_string(link)?;
        let result = env.call_static_method(
            &handles.notifier_class,
            jni::jni_str!("show"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;ILjava/lang/String;Ljava/lang/String;Ljava/lang/String;)Z"),
            &[
                JValue::Object(handles.app_context.as_ref()),
                JValue::Object(j_channel.as_ref()),
                JValue::Int(notice_id),
                JValue::Object(j_title.as_ref()),
                JValue::Object(j_body.as_ref()),
                JValue::Object(j_link.as_ref()),
            ],
        )?;
        result.z()
    });
    if let Err(error) = res {
        eprintln!("WARNING: 移动端本地通知发送失败：{error}");
    }
}

#[cfg(not(target_os = "android"))]
fn show_android_notification(
    _channel_id: &str,
    _notice_id: i32,
    _title: &str,
    _body: &str,
    _link: &str,
) {
}

fn stable_notification_id(seed: &str) -> i32 {
    let mut hash: u32 = 2_166_136_261;
    for byte in seed.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    let id = (hash & 0x7fff_ffff) as i32;
    // 避开常驻前景服务通知 ID (10001) 与 0，防止业务通知覆盖服务常驻栏。
    if id == 0 || id == 10_001 { 10_002 } else { id }
}

/// 通过 Android 原生通知渠道投递系统提醒（在线与后台推送共用）。
pub fn dispatch_android_notice(
    channel_id: &str,
    notice_seed: &str,
    title: &str,
    body: &str,
    deep_link: &str,
) {
    let nid = stable_notification_id(notice_seed);
    show_android_notification(channel_id, nid, title, body, deep_link);
}

fn record_cursor_consumed_for_active_profile(notice_id: &str) -> bool {
    let Some(active) = axon_client_core::connection::runtime().active() else {
        return true;
    };
    MobilePushCursorStore::shared().record_consumed(&active.id, None, notice_id)
}

/// 观察一条流式事件，向前端推会话活动并在后台按去重规则发送系统通知。
pub fn observe_stream_event(app: &AppHandle, event: &StreamEvent) {
    let notice = notification_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .observe(event);
    let Some(notice) = notice else {
        return;
    };

    let session_ctx = axon_client_core::session_context::active_session();
    let session_id = session_ctx
        .as_ref()
        .map_or("", |ctx| ctx.session_id.as_str());
    let active_in_mobile = active_session_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let target_session_id = if session_id.is_empty() {
        active_in_mobile.as_deref().unwrap_or("")
    } else {
        session_id
    };
    let foreground = is_foreground();
    let notice_key = notice.notice_id(target_session_id);

    let _ = app.emit(
        SESSION_ACTIVITY_EVENT,
        serde_json::json!({
            "id": notice.id,
            "status": notice.status,
            "title": notice.title,
            "sessionId": target_session_id,
            "foreground": foreground,
        }),
    );

    let session_title = session_ctx.as_ref().map(|ctx| ctx.title.as_str());
    let deep_link = if target_session_id.is_empty() {
        String::new()
    } else {
        build_session_deep_link(&DeepLinkTarget {
            session_id: target_session_id.to_owned(),
            interaction_id: None,
            turn_id: None,
            call_id: None,
        })
    };

    if foreground {
        // 前台绝不弹系统通知，但先完成双通道去重再投递应用内活态横幅事件，
        // 避免后台推送补发同条旧消息，并让随身微岛在跨会话/跨页时实时提示。
        if let Some(ref key) = notice_key {
            let memory_fresh = claim_notice_delivery(key);
            let cursor_fresh = record_cursor_consumed_for_active_profile(key);
            if !memory_fresh || !cursor_fresh {
                return;
            }
        }
        let preview = NotificationPreview::Summary;
        if let Some((title, body)) = notification_copy_with_preview(&notice, session_title, preview)
        {
            emit_local_notice_to_app(
                app,
                &title,
                &body,
                &notice.status,
                target_session_id,
                &deep_link,
                preview.as_str(),
            );
        }
        return;
    }

    let enabled = axon_client_core::state::load_state().notifications_enabled;
    if !should_dispatch_system_notice(foreground, enabled) {
        return;
    }

    if let Some(ref key) = notice_key {
        let memory_fresh = claim_notice_delivery(key);
        let cursor_fresh = record_cursor_consumed_for_active_profile(key);
        if !memory_fresh || !cursor_fresh {
            return;
        }
    }

    let (_, preview) = push_preferences();
    let Some((title, body)) = notification_copy_with_preview(&notice, session_title, preview)
    else {
        return;
    };

    emit_local_notice_to_app(
        app,
        &title,
        &body,
        &notice.status,
        target_session_id,
        &deep_link,
        preview.as_str(),
    );

    let channel_id = if notice.status.starts_with("question_") {
        "axon_question_pending"
    } else {
        "axon_turn_completed"
    };
    dispatch_android_notice(
        channel_id,
        notice_key.as_deref().unwrap_or(&notice.id),
        &title,
        &body,
        &deep_link,
    );
}

#[cfg(test)]
mod tests {
    use axon_client_core::notifications::{
        NotificationPreview, TurnNotice, notification_copy_with_preview,
    };

    use super::{claim_notice_delivery, mark_notice_delivered, should_dispatch_system_notice};

    #[test]
    fn suppresses_all_system_notifications_whenever_app_is_in_foreground() {
        assert!(!should_dispatch_system_notice(true, true));
        assert!(!should_dispatch_system_notice(true, false));
        assert!(should_dispatch_system_notice(false, true));
        assert!(!should_dispatch_system_notice(false, false));
    }

    #[test]
    fn claim_notice_delivery_blocks_duplicate_cross_channel_notice_ids() {
        let id = "turn:cross-channel-test:int-99:completed";
        assert!(claim_notice_delivery(id));
        assert!(!claim_notice_delivery(id));

        let pre_marked = "question:cross-channel-test:call-88:pending";
        mark_notice_delivered(pre_marked);
        assert!(!claim_notice_delivery(pre_marked));
    }

    #[test]
    fn foreground_summary_notice_keeps_meaningful_copy_and_claims_dedup() {
        let notice = TurnNotice {
            id: "int-fg-42".to_owned(),
            status: "completed".to_owned(),
            title: "本轮已完成".to_owned(),
            body: "审计修复与门禁校验已全部通过".to_owned(),
        };
        let key = notice.notice_id("sess-fg-42").expect("notice key");
        assert!(claim_notice_delivery(&key));
        assert!(
            !claim_notice_delivery(&key),
            "前台消费登记后，同条通知切后台或走推送通道时不得重复下发"
        );
        let (title, body) = notification_copy_with_preview(
            &notice,
            Some("移动端审计"),
            NotificationPreview::Summary,
        )
        .expect("summary copy");
        assert_eq!(title, "移动端审计");
        assert!(body.contains("审计修复与门禁校验已全部通过"));
    }
}
