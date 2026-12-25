//! Axon 移动端宿主库（Tauri 2 Android + iOS/iPadOS）。
//!
//! 本 crate 严格遵循纯远程遥控边界：不内嵌本地执行引擎、不依赖数据库或桌面窗口材质，
//! 全部连接、探活、会话流、问答与看板协议统一委派给零 Tauri 依赖的 `axon-client-core`。

/// 移动端 Android Keystore 凭据库端口。
pub mod android_keystore;
#[cfg(target_os = "android")]
mod android_push_jni;
/// Android 平台根证书验证器的 JVM 上下文桥接。
pub mod android_tls;
/// 移动端后台推送长连接与 WorkManager 补偿协调器。
pub mod background_push;
/// 移动端 IPC 命令模块。
pub mod commands;
/// 设备三事实（设备名、设备标签、设备型号）的采集与覆盖持久化。
pub mod device_facts;
/// 移动端在线系统通知与前后台分流。
pub mod notifications;

/// 移动端媒体本地回环代理（隧道档案的 Range 播放通道）。
pub mod media_proxy;

use std::path::PathBuf;
use std::sync::{Arc, Once};

use axon_client_core::conversation::stream::{CONVERSATION_EVENT, ConversationStream, shared};
use axon_client_core::conversation::stream_batch::StreamBatcher;
use axon_client_core::identity::{ClientIdentity, install_client_identity};
use axon_client_core::session_source::{GatewaySessionSource, SessionSource};
use tauri::{Emitter, Manager};

use commands::automation::{
    cron_config, cron_create, cron_history, cron_list, cron_pause, cron_remove, cron_resume,
    cron_run, cron_sessions, cron_update,
};
use commands::clipboard::{clipboard_read_text, clipboard_write_text};
use commands::connection::{
    connection_complete_onboarding, connection_delete_profile, connection_pair_from_qr,
    connection_rename_profile, connection_retry_probe, connection_save_profile,
    connection_set_session_secret, connection_skip_onboarding, connection_state,
    connection_switch_profile, connection_test, connection_tunnel_status, gateway_health,
    mobile_host_info, open_external_url,
};
use commands::conversation::{
    attachment_media_url, attachment_preview, attachment_stage, conversation_answer_question,
    conversation_cancel_tool_call, conversation_context_snapshot, conversation_history,
    conversation_history_events, conversation_interrupt, conversation_job_output,
    conversation_send_subagent_message, conversation_session_jobs, conversation_session_live,
    conversation_session_questions, conversation_session_subagents,
    conversation_set_active_session, conversation_settle_silent_turn, conversation_stop_job,
    conversation_submit, conversation_unsubscribe, conversation_watch,
    conversation_watch_notifications, conversation_watch_turns,
};
use commands::device::{mobile_device_facts, mobile_set_device_facts};
use commands::gateway_extra::{
    attachment_pick, config_read, cron_get, input_history_append, input_history_list,
    mcp_runtime_refresh, mcp_runtime_status, memory_archive, memory_forget, memory_get,
    memory_remove, memory_unarchive, memory_write, mobile_consume_deep_link, mobile_consume_share,
    mobile_device_capabilities, mobile_haptic, mobile_notification_prefs, mobile_open_app_settings,
    mobile_push_deep_link, mobile_set_foreground, mobile_sync_system_bars, skills_list,
    usage_diagnostics, usage_distribution, usage_events, workspace_list_entries,
    workspace_read_bytes, workspace_read_file, workspace_stat_path,
};
use commands::image_save::mobile_save_image_to_album;
use commands::location::{
    client_location_state, client_refresh_location, location_refresh_daemon, location_status,
    location_test_provider, mobile_set_client_location_sample,
};
use commands::preferences::{
    desktop_preferences, desktop_remember_view, desktop_set_composer_model,
    desktop_set_composer_reasoning_effort, desktop_set_notifications,
    desktop_set_sidebar_collapsed, desktop_set_theme,
};
use commands::readonly::{
    goal_get, goal_list, memory_list, memory_scopes, memory_stats, usage_overview, usage_realtime,
};
use commands::settings::{
    config_apply_values, config_reset_key, config_validate, config_validate_values, config_write,
    connection_keys_create, connection_keys_list, connection_keys_revoke, discover_models,
    document_catalog, document_read, document_write, mcp_list, mcp_remove, mcp_upsert,
    mcp_upsert_raw, persona_assets, persona_portrait, persona_portrait_file, persona_summary,
    pricing_auto_sync, pricing_delete_rule, pricing_recalculate, pricing_rules, pricing_save_rule,
    pricing_set_auto_sync, pricing_sync, provider_profile_remove, provider_profile_upsert,
    secret_clear, secret_set, secret_status_of, skills_remove, system_info,
    voice_channel_profile_remove, voice_channel_profile_upsert, voice_config_apply,
    voice_config_read,
};
use commands::update::{
    check_update, mobile_can_install_packages, update_cancel, update_download, update_install,
    update_install_status,
};
use commands::voice::{
    voice_audio, voice_cancel, voice_microphone_status, voice_open_microphone_settings,
    voice_playback_drained, voice_runtime_status, voice_start, voice_stop, voice_tts,
};
use commands::voice_focus::{voice_audio_focus_acquire, voice_audio_focus_release};
use commands::workspace::{
    session_create, session_draft, session_rename, session_reorder, session_set_archived,
    session_set_pinned, workspace_add, workspace_list, workspace_remove,
};

/// 移动端共享运行态：承载经网关访问的数据源与进程内唯一会话订阅器。
pub struct MobileAppState {
    /// 远端工作区与会话数据源。
    pub sessions: Arc<dyn SessionSource>,
    /// 进程内唯一会话事件订阅器。
    pub conversation: Arc<ConversationStream>,
}

/// 幂等初始化移动端跨端核心：注入 `app` 渠道身份、客户端根目录与 TLS 加密底座。
///
/// 必须在任何 `axon_client_core::connection::runtime()` 调用之前执行。
pub fn init_mobile_core(client_root: Option<PathBuf>) {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        install_client_identity(ClientIdentity::app().with_device_info(
            crate::android_tls::device_model(),
            crate::android_tls::os_version(),
            Some(env!("CARGO_PKG_VERSION").to_owned()),
        ));
        if let Some(root) = client_root {
            axon_client_core::connection::store::install_client_root(root);
        }
        axon_rustls_provider::ensure_rustls_crypto_provider();
        #[cfg(target_os = "android")]
        axon_client_core::connection::secret_store::install_secret_store(Arc::new(
            android_keystore::MobileKeyStorePort::new(),
        ));
    });
}

/// 启动 Axon 移动端 Tauri 应用（Android / iOS 静态入口与桌面预览共用）。
///
/// # Panics
///
/// Tauri 运行时上下文初始化失败时 panic。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let state = MobileAppState {
        sessions: Arc::new(GatewaySessionSource::new()),
        conversation: shared().clone(),
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let data_dir = app.path().app_data_dir().ok();
            init_mobile_core(data_dir);
            notifications::install_app_handle(app.handle().clone());
            android_tls::install_from_app(app);
            background_push::sync_android_policy("app_setup");
            media_proxy::ensure_started();

            let emit_handle = app.handle().clone();
            let notice_handle = app.handle().clone();
            let batcher = StreamBatcher::start(Arc::new(move |batch| {
                let _ = emit_handle.emit(CONVERSATION_EVENT, batch);
            }));
            shared().install_emitter(Arc::new(move |event| {
                notifications::observe_stream_event(&notice_handle, &event);
                batcher.push(event);
            }));
            Ok(())
        })
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            connection_state,
            connection_retry_probe,
            connection_test,
            connection_save_profile,
            connection_delete_profile,
            connection_rename_profile,
            connection_switch_profile,
            connection_set_session_secret,
            connection_complete_onboarding,
            connection_skip_onboarding,
            connection_pair_from_qr,
            connection_tunnel_status,
            gateway_health,
            mobile_device_facts,
            mobile_set_device_facts,
            mobile_host_info,
            open_external_url,
            desktop_preferences,
            desktop_set_theme,
            desktop_set_notifications,
            desktop_set_sidebar_collapsed,
            desktop_set_composer_model,
            desktop_set_composer_reasoning_effort,
            desktop_remember_view,
            workspace_list,
            workspace_add,
            workspace_remove,
            session_draft,
            session_create,
            session_set_pinned,
            session_set_archived,
            session_rename,
            session_reorder,
            conversation_submit,
            conversation_answer_question,
            conversation_set_active_session,
            conversation_history,
            conversation_history_events,
            conversation_session_questions,
            conversation_watch,
            conversation_watch_notifications,
            conversation_watch_turns,
            conversation_unsubscribe,
            conversation_interrupt,
            conversation_cancel_tool_call,
            conversation_settle_silent_turn,
            conversation_context_snapshot,
            conversation_session_live,
            conversation_stop_job,
            conversation_send_subagent_message,
            conversation_session_jobs,
            conversation_session_subagents,
            conversation_job_output,
            attachment_stage,
            attachment_preview,
            attachment_media_url,
            attachment_pick,
            goal_list,
            goal_get,
            memory_list,
            memory_stats,
            memory_scopes,
            usage_overview,
            usage_realtime,
            usage_distribution,
            usage_diagnostics,
            usage_events,
            config_read,
            config_validate,
            config_write,
            config_apply_values,
            config_reset_key,
            config_validate_values,
            provider_profile_upsert,
            provider_profile_remove,
            discover_models,
            pricing_rules,
            pricing_save_rule,
            pricing_auto_sync,
            pricing_set_auto_sync,
            pricing_delete_rule,
            pricing_sync,
            pricing_recalculate,
            voice_config_read,
            voice_config_apply,
            voice_channel_profile_upsert,
            voice_channel_profile_remove,
            secret_status_of,
            secret_set,
            secret_clear,
            mcp_list,
            mcp_upsert,
            mcp_remove,
            mcp_upsert_raw,
            skills_remove,
            document_read,
            document_write,
            persona_summary,
            persona_assets,
            persona_portrait,
            persona_portrait_file,
            document_catalog,
            system_info,
            connection_keys_list,
            connection_keys_create,
            connection_keys_revoke,
            cron_list,
            cron_sessions,
            cron_config,
            cron_get,
            cron_history,
            cron_create,
            cron_update,
            cron_pause,
            cron_resume,
            cron_run,
            cron_remove,
            memory_get,
            memory_write,
            commands::readonly::memory_update,
            memory_forget,
            memory_archive,
            memory_unarchive,
            memory_remove,
            commands::gateway_extra::memory_consolidate,
            input_history_list,
            input_history_append,
            mcp_runtime_status,
            mcp_runtime_refresh,
            skills_list,
            workspace_list_entries,
            workspace_read_file,
            workspace_read_bytes,
            workspace_stat_path,
            mobile_set_foreground,
            mobile_notification_prefs,
            mobile_open_app_settings,
            mobile_consume_deep_link,
            mobile_consume_share,
            mobile_push_deep_link,
            mobile_sync_system_bars,
            mobile_haptic,
            mobile_save_image_to_album,
            mobile_device_capabilities,
            clipboard_read_text,
            clipboard_write_text,
            check_update,
            update_download,
            update_cancel,
            mobile_can_install_packages,
            update_install,
            update_install_status,
            voice_start,
            voice_audio,
            voice_stop,
            voice_cancel,
            voice_playback_drained,
            voice_runtime_status,
            voice_tts,
            voice_microphone_status,
            voice_open_microphone_settings,
            voice_audio_focus_acquire,
            voice_audio_focus_release,
            location_status,
            location_refresh_daemon,
            location_test_provider,
            client_location_state,
            client_refresh_location,
            mobile_set_client_location_sample,
        ])
        .run(tauri::generate_context!())
        .expect("启动 Axon 移动端失败");
}

#[cfg(test)]
mod tests {
    use super::init_mobile_core;
    use axon_client_core::identity::client_identity;

    #[test]
    fn mobile_core_installs_app_channel_identity() {
        init_mobile_core(None);
        let identity = client_identity();
        assert_eq!(identity.session_channel, "app");
        assert_eq!(identity.client_name, "app");
    }
}
