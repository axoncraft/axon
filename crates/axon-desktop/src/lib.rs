//! Axon Workbench 桌面端库。
//!
//! 提供基于 Tauri 2 的图形化窗口集成，以及对 Axon 配置系统与工作区、
//! 车道数据的权威 IPC 读写通道。

/// 自动化任务：Cron 管理命令，经 Gateway 访问 Axon 运行态。
pub mod automation;
/// 桌面设置弹窗读取与写入的配置项目录。
pub mod catalog;
/// 剪贴板：原生通道读写，不经网页剪贴板权限。
pub mod clipboard;
/// 独立系统级桌面灵动岛浮窗宿主管控。
pub mod companion_island;
/// 独立系统级桌面灵动岛跨窗口 IPC 与状态槽。
pub mod companion_island_ipc;
/// 桌面灵动岛跨平台能力探测与逻辑像素几何计算。
pub mod companion_island_platform;
/// 连接档案：端点解析、状态分层、凭据存储与探活。
pub mod connection;
/// 会话：提交、订阅与历史索引。
pub mod conversation;
/// 桌面级偏好的 IPC：目前只有通知开关。
pub mod desktop_preferences;
/// 桌面外壳：系统托盘、关闭最小化与系统通知。
pub mod desktop_shell;
/// 开发期本地调试桥。
pub mod dev_server;
/// 调试桥的命令分派表。
mod dev_server_dispatch;
/// 调试桥的长期记忆命令分派。
mod dev_server_dispatch_memory;
/// 上游供应商模型列表发现。
pub mod discovery;
/// 设置内的文档、目录与 MCP 配置管理。
pub mod documents;
/// 正文导出：另存为 Markdown 文件。
pub mod export;
/// 网关客户端：桌面端访问运行态的唯一入口。
pub mod gateway;
/// 目标看板：只读目标列表与详情的 IPC 命令。
pub mod goals;
/// 输入历史：与 TUI 共用 composer draft 历史。
pub mod input_history;
/// 基础配置权威 IPC 命令与数据模型。
pub mod ipc;
/// 客户端与网关地理位置采集及设置状态。
pub mod location;
/// MCP 运行态转发：真正的加载结论由 daemon 的启动快照给出。
pub mod mcp_runtime;
pub mod persona;
/// 原生目录选择器。
pub mod picker;
/// 模型定价：经网关读写价格规则。
pub mod pricing;
/// 子进程启动：统一隐藏控制台窗体。
pub mod process;
/// GitHub 发布资产平台筛选与受管安装判定。
pub mod release_assets;
/// GitHub 发布渠道：仓库坐标与更新检测。
pub mod release_channel;
/// 密钥的可视化管理。
pub mod secrets;
/// 端到端往返自检逻辑。
pub mod self_check;
/// 网关可用性探测与服务修复引导。
pub mod service_recovery;
/// 当前会话上下文：通知与界面共用的会话归属。
pub mod session_context;
/// 会话菜单：经网关读取会话清单并写回置顶与归档。
pub mod session_menu;
/// 车道数据源与表现层端口。
pub mod session_source;
/// 桌面工作台自身的持久化状态。
pub mod state;
/// 系统信息。
pub mod system_info;
/// 会话工作区内的交互式终端。
pub mod terminal;
/// 界面进程失败时的兜底引导页。
pub mod ui_failure;
/// 程序内自更新协调器与版本树热切换。
pub mod updater;
/// 用量统计：经网关读取可观测性接口。
pub mod usage;
/// 语音：音色试听与麦克风上行。
pub mod voice;
/// 独立 `[voice]` 段的脱敏整段读写 IPC。
pub mod voice_config;
/// 操作系统级麦克风隐私探测与系统设置跳转。
pub mod voice_permission;
/// 窗口级系统材质、原生深浅色联动与最大化状态翻转。
pub mod window_effects;
/// 窗口几何记忆与静默呈现。
pub mod window_state;
/// 工作区与车道的真实扫描与状态维护。
pub mod workspace;
/// 「用其他应用打开」：按系统关联枚举候选并回放选中的一条。
pub mod workspace_apps;
/// 工作区文件的只读浏览。
pub mod workspace_files;
/// 云档案下的工作区文件与附件：经网关取字节（本机档案不走这里）。
pub mod workspace_files_gateway;

use automation::{
    cron_config, cron_create, cron_get, cron_history, cron_list, cron_pause, cron_remove,
    cron_resume, cron_run, cron_sessions, cron_update, memory_archive, memory_forget, memory_get,
    memory_list, memory_remove, memory_scopes, memory_stats, memory_unarchive, memory_write,
};
use catalog::{provider_profile_remove, provider_profile_upsert};
use clipboard::{clipboard_read_text, clipboard_write_text};
use companion_island::{
    island_begin_drag, island_get_state, island_get_wake_status, island_notify_ready,
    island_notify_session_changed, island_open_main, island_play_audio_fallback,
    island_set_surface, island_set_voice_active, island_sync_state, island_sync_wake_status,
    island_test_notification, island_trigger_wake_call, persona_notify_updated,
};
use connection::commands::{
    connection_complete_onboarding, connection_delete_profile, connection_rename_profile,
    connection_retry_probe, connection_save_profile, connection_set_session_secret,
    connection_skip_onboarding, connection_state, connection_switch_profile, connection_test,
};
use connection::keys::{
    connection_keys_create, connection_keys_create_pair, connection_keys_list,
    connection_keys_rename, connection_keys_revoke, connection_tunnel_status,
};
use conversation::{
    attachment_media_url, attachment_pick, attachment_preview, attachment_stage,
    conversation_answer_question, conversation_cancel_tool_call, conversation_context_snapshot,
    conversation_history, conversation_history_events, conversation_interrupt,
    conversation_job_output, conversation_send_subagent_message, conversation_session_jobs,
    conversation_session_live, conversation_session_questions, conversation_session_subagents,
    conversation_set_active_session, conversation_settle_silent_turn, conversation_stop_job,
    conversation_submit, conversation_unsubscribe, conversation_watch,
    conversation_watch_notifications, conversation_watch_turns,
};
use desktop_preferences::{
    desktop_preferences, desktop_remember_view, desktop_reset_island_position,
    desktop_set_composer_model, desktop_set_composer_reasoning_effort,
    desktop_set_island_preferences, desktop_set_notifications, desktop_set_sidebar_collapsed,
    desktop_set_theme,
};
use discovery::discover_models;
use documents::{
    document_catalog, document_read, document_write, mcp_list, mcp_remove, mcp_upsert,
    mcp_upsert_raw, open_document, skills_list, skills_remove,
};
use export::export_markdown;
use goals::{goal_get, goal_list};
use input_history::{input_history_append, input_history_list};
use ipc::{
    config_apply_values, config_read, config_reset_key, config_validate, config_validate_values,
    config_write, voice_runtime_status, voice_tts,
};
use location::{
    client_location_state, client_refresh_location, location_refresh_daemon, location_status,
    location_test_provider,
};
use mcp_runtime::{mcp_runtime_refresh, mcp_runtime_status};
use persona::{persona_assets, persona_portrait, persona_portrait_file, persona_summary};
use picker::pick_directory;
use pricing::{
    pricing_auto_sync, pricing_delete_rule, pricing_recalculate, pricing_rules, pricing_save_rule,
    pricing_set_auto_sync, pricing_sync,
};
use process::open_external_url;
use release_channel::check_update;
use secrets::{secret_clear, secret_set, secret_status_of};
use service_recovery::{gateway_health, gateway_start_service};
use session_source::GatewaySessionSource;
use std::sync::Arc;
use system_info::system_info;
use tauri::Emitter;
use terminal::{terminal_close, terminal_open, terminal_resize, terminal_shells, terminal_write};
use ui_failure::ui_heartbeat;
use updater::{
    desktop_update_cancel, desktop_update_check, desktop_update_download,
    desktop_update_inspect_restart, desktop_update_install, desktop_update_state,
};
use usage::{usage_diagnostics, usage_distribution, usage_events, usage_overview, usage_realtime};
use voice::{
    voice_active_owner, voice_audio, voice_cancel, voice_playback_drained, voice_start, voice_stop,
};
use voice_permission::{voice_microphone_status, voice_open_microphone_settings};
use workspace::{
    session_create, session_draft, session_rename, session_reorder, session_set_archived,
    session_set_pinned, workspace_add, workspace_list, workspace_remove,
};
use workspace_apps::{workspace_applications, workspace_open_with};
use workspace_files::{
    workspace_list_entries, workspace_open_default, workspace_read_bytes, workspace_read_file,
    workspace_reveal, workspace_stat_path,
};

/// 桌面应用共享状态：组合根装配好的车道数据源。
pub struct AppState {
    /// 表现层消费的车道数据端口。
    pub sessions: Arc<dyn session_source::SessionSource>,
    /// 会话事件订阅器：一条连接并行服务多路订阅（进程内唯一实例）。
    pub conversation: Arc<conversation::ConversationStream>,
}

/// 初始化跨端共享核心在桌面端的宿主适配端口（凭据库与渠道身份）。
///
/// 幂等：由 `main.rs` 早期与 `run()` 同时调用，确保无论是窗口模式、`--self-check`
/// 还是 `--serve` 调试桥均已完成注入。
pub fn init_desktop_core() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        axon_client_core::identity::install_client_identity(
            axon_client_core::identity::ClientIdentity::desktop(),
        );
        axon_client_core::connection::secret_store::install_secret_store(Arc::new(
            connection::desktop_secret_store::DesktopSecretStore,
        ));
    });
}

/// 启动 Axon 桌面应用。
pub fn run() {
    init_desktop_core();
    // TLS 底座：网关与供应商两侧都必须用同一个 crypto provider（aws-lc-rs），
    // 否则平台根证书验证与既有握手算法的签名能力会不一致。
    axon_rustls_provider::ensure_rustls_crypto_provider();
    updater::acquire_runtime_release_lease();
    // 上次切档是否拉起失败：消费一次并在启动早期回滚，界面随后只读最新结论。
    let relaunch_notice = connection::commands::apply_pending_relaunch_failure();
    if let Some(notice) = relaunch_notice {
        connection::runtime().set_notice(Some(notice));
    }
    let state = AppState {
        sessions: Arc::new(GatewaySessionSource::new()),
        conversation: conversation::stream::shared().clone(),
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        /*
         * 全局快捷键：窗口收进托盘后，一条系统级组合键直接把主窗口唤回前台
         * 并把光标送进输入坞。注册失败（组合键被别的应用占用）只记一行日志，
         * 不影响应用启动。
         */
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        // 单实例必须排在最前：第二次启动时它负责唤回既有窗口后立即退出，
        // 否则用户每点一次图标就会多出一个托盘图标与一份后台进程。
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            desktop_shell::show_main_window(app);
        }))
        // 附件预览走自定义协议：字节由 webview 直接取，不再经 IPC 传 base64，
        // 省掉三分之一的体积膨胀，也让浏览器能自己缓存；音视频支持 Range，
        // 播放器可以按区间拉取，进程内存不随文件大小增长。
        .register_uri_scheme_protocol(
            conversation::attachment::ATTACHMENT_SCHEME,
            |_ctx, request| {
                use conversation::attachment;
                use tauri::http::header::{
                    ACCEPT_RANGES, ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_RANGE,
                    CONTENT_TYPE, RANGE, VARY,
                };
                let Ok(path) = attachment::path_from_scheme_uri(&request.uri().to_string()) else {
                    return tauri::http::Response::builder()
                        .status(404)
                        .body(Vec::new())
                        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()));
                };
                let range = request
                    .headers()
                    .get(RANGE)
                    .and_then(|value| value.to_str().ok());
                let allow_origin = request
                    .headers()
                    .get("origin")
                    .and_then(|value| value.to_str().ok())
                    .filter(|value| attachment::is_trusted_protocol_origin(value));
                let playable = attachment::media_mime_for_path(&path)
                    .is_some_and(|mime| mime.starts_with("audio/") || mime.starts_with("video/"));
                if playable {
                    let chunk = match attachment::read_media_chunk(&path, range) {
                        Ok(chunk) => Some(chunk),
                        Err(attachment::MediaChunkError::NotSatisfiable { total }) => {
                            return tauri::http::Response::builder()
                                .status(416)
                                .header(CONTENT_RANGE, format!("bytes */{total}"))
                                .body(Vec::new())
                                .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()));
                        }
                        Err(_) => None,
                    };
                    if let Some(chunk) = chunk
                        && !chunk.bytes.is_empty()
                    {
                        let last = chunk.start + chunk.bytes.len().saturating_sub(1) as u64;
                        let mut response = tauri::http::Response::builder()
                            .status(206)
                            .header(CONTENT_TYPE, chunk.mime)
                            .header(ACCEPT_RANGES, "bytes")
                            .header(
                                CONTENT_RANGE,
                                format!("bytes {}-{last}/{}", chunk.start, chunk.total),
                            )
                            .header(CACHE_CONTROL, "private, max-age=3600");
                        if let Some(origin) = allow_origin {
                            response = response
                                .header(ACCESS_CONTROL_ALLOW_ORIGIN, origin)
                                .header(VARY, "Origin");
                        }
                        return response
                            .body(chunk.bytes)
                            .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()));
                    }
                }
                // 无 Range 的图片，或区间不可用时退回整段预览；这条路径仍有 8 MiB 上限。
                match attachment::read_preview(&path) {
                    Ok((bytes, mime)) => {
                        let mut response = tauri::http::Response::builder()
                            .status(200)
                            .header(CONTENT_TYPE, mime)
                            .header(ACCEPT_RANGES, "bytes")
                            .header(CACHE_CONTROL, "private, max-age=3600");
                        if let Some(origin) = allow_origin {
                            response = response
                                .header(ACCESS_CONTROL_ALLOW_ORIGIN, origin)
                                .header(VARY, "Origin");
                        }
                        response
                            .body(bytes)
                            .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
                    }
                    Err(_) => tauri::http::Response::builder()
                        .status(404)
                        .body(Vec::new())
                        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new())),
                }
            },
        )
        .setup(|app| {
            // 注入应用句柄，使「打开文件/目录」走官方插件而不是自行拼系统命令。
            process::install_opener(app.handle().clone());
            // 会话事件经 Tauri 事件通道下发；订阅器是进程内唯一实例，
            // 并且不引用任何界面类型，界面只是它的一个消费者。
            // 车道流与子代理会话流共用这一条通道，帧内自带 subscribeId 由前端分发。
            // 投递按窗口攒批：历史回放一次上万帧，逐帧 emit 会让 WebView 跟不上，
            // 丢掉的历史帧不会重来，界面就一直停在「生成中」。
            let emit_handle = app.handle().clone();
            let batcher =
                conversation::stream_batch::StreamBatcher::start(Arc::new(move |batch| {
                    // 会话流帧只属于主工作台：定向投递避免向独立灵动岛 WebView 空转反序列化。
                    let _ = emit_handle.emit_to(
                        "main",
                        conversation::stream::CONVERSATION_EVENT,
                        batch,
                    );
                }));
            let notify_handle = app.handle().clone();
            conversation::stream::shared().install_emitter(Arc::new(move |event| {
                // 完成通知是逐条事实，与投递频率无关，仍然按帧判定。
                desktop_shell::notify_turn_finished(&notify_handle, &event);
                batcher.push(event);
            }));
            // 托盘与关闭行为在窗口建好之后安装，此时主窗口已可解析。
            desktop_shell::install(app.handle())?;
            // 材质底座在建窗之后、呈现之前建立：前端的首帧就绪信号要能问到结论。
            window_effects::install(app.handle());
            window_effects::init_window_material(app.handle());
            // 几何恢复排在窗口外壳与材质之后：无边框窗口的 set_size 会按调用那一刻的
            // 外框与客户区差值补偿入参，边框还没定型时恢复出来的尺寸会偏大。
            window_state::install(app.handle());
            // 兜底呈现：前端首帧就绪信号与 350ms 超时，两条路只会显示一次。
            window_state::install_show_gate(app.handle());
            // 独立系统级桌面灵动岛浮窗：按持久化偏好与平台能力按需创建。
            companion_island::install(app.handle());
            desktop_shell::install_global_shortcut(app.handle());
            updater::init(app.handle().clone());
            Ok(())
        })
        .manage(state)
        // 终端注册表由读取线程共享（线程退出时要回来摘掉自己那一格），因此挂在应用上。
        .manage(Arc::new(terminal::TerminalRegistry::default()))
        .invoke_handler(tauri::generate_handler![
            config_read,
            config_validate,
            config_write,
            config_apply_values,
            config_reset_key,
            config_validate_values,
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
            connection_keys_create,
            connection_keys_create_pair,
            connection_keys_list,
            connection_keys_rename,
            connection_keys_revoke,
            connection_tunnel_status,
            open_external_url,
            voice_config::voice_config_read,
            voice_config::voice_config_apply,
            voice_config::voice_channel_profile_upsert,
            voice_config::voice_channel_profile_remove,
            voice_runtime_status,
            voice_tts,
            voice_start,
            voice_audio,
            voice_stop,
            voice_cancel,
            voice_playback_drained,
            voice_active_owner,
            voice_microphone_status,
            voice_open_microphone_settings,
            location_status,
            location_refresh_daemon,
            location_test_provider,
            client_location_state,
            client_refresh_location,
            input_history_list,
            input_history_append,
            provider_profile_upsert,
            provider_profile_remove,
            discover_models,
            document_catalog,
            open_document,
            mcp_list,
            mcp_upsert,
            mcp_remove,
            mcp_upsert_raw,
            mcp_runtime_status,
            mcp_runtime_refresh,
            skills_list,
            skills_remove,
            document_read,
            document_write,
            persona_summary,
            persona_assets,
            persona_portrait,
            persona_portrait_file,
            secret_status_of,
            secret_set,
            secret_clear,
            system_info,
            ui_heartbeat,
            check_update,
            desktop_update_state,
            desktop_update_check,
            desktop_update_download,
            desktop_update_cancel,
            desktop_update_inspect_restart,
            desktop_update_install,
            gateway_health,
            gateway_start_service,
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
            memory_list,
            memory_stats,
            memory_scopes,
            memory_get,
            memory_write,
            automation::memory_update,
            memory_forget,
            memory_archive,
            memory_unarchive,
            memory_remove,
            automation::memory_consolidate,
            goal_list,
            goal_get,
            workspace_list,
            workspace_add,
            workspace_remove,
            pick_directory,
            session_draft,
            session_create,
            session_set_pinned,
            session_set_archived,
            session_rename,
            session_reorder,
            workspace_list_entries,
            workspace_stat_path,
            workspace_read_file,
            workspace_read_bytes,
            workspace_open_default,
            workspace_applications,
            workspace_open_with,
            workspace_reveal,
            terminal_shells,
            terminal_open,
            terminal_write,
            terminal_resize,
            terminal_close,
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
            attachment_pick,
            attachment_preview,
            attachment_media_url,
            export_markdown,
            clipboard_read_text,
            clipboard_write_text,
            desktop_preferences,
            desktop_set_notifications,
            desktop_set_sidebar_collapsed,
            desktop_set_theme,
            desktop_set_composer_model,
            desktop_set_composer_reasoning_effort,
            desktop_set_island_preferences,
            desktop_reset_island_position,
            desktop_remember_view,
            island_notify_ready,
            island_set_surface,
            island_begin_drag,
            island_trigger_wake_call,
            island_sync_state,
            island_get_state,
            island_set_voice_active,
            island_sync_wake_status,
            island_get_wake_status,
            island_notify_session_changed,
            persona_notify_updated,
            island_open_main,
            island_test_notification,
            island_play_audio_fallback,
            window_state::desktop_notify_ready,
            usage_overview,
            usage_distribution,
            usage_diagnostics,
            usage_realtime,
            usage_events,
            pricing_rules,
            pricing_save_rule,
            pricing_delete_rule,
            pricing_sync,
            pricing_recalculate,
            pricing_auto_sync,
            pricing_set_auto_sync,
        ])
        .build(tauri::generate_context!())
        .expect("构建 Axon 桌面工作台失败")
        .run(|app, event| {
            // 托盘退出与切档退出都走这里：窗口几何在这一刻落盘，并收口活跃语音会话。
            if let tauri::RunEvent::Exit = event {
                crate::voice::stop_active_session();
                window_state::flush(app);
                updater::release_runtime_release_lease();
            }
        });
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
