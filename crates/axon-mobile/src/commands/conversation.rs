//! 移动端会话提交、事件流订阅、历史回放与交互式问答 IPC 转发层。

use axon_client_core::conversation::answer_question::{self, AnswerQuestionReceipt};
use axon_client_core::conversation::attachment::{self, StagedAttachment};
use axon_client_core::conversation::context_snapshot::{self, SessionContextSnapshot};
use axon_client_core::conversation::history::{self, InteractionHistoryPage, SessionInteractions};
use axon_client_core::conversation::interrupt::{self, InterruptReceipt, SettleSilentTurnReceipt};
use axon_client_core::conversation::job_output::{self, JobOutputStream};
use axon_client_core::conversation::job_stop::{self, JobStopReceipt};
use axon_client_core::conversation::question_sync::{self, QuestionSnapshot};
use axon_client_core::conversation::session_jobs::{self, SessionJobsRoster};
use axon_client_core::conversation::session_live::{self, SessionLive};
use axon_client_core::conversation::session_read::{self, SessionSubagents};
use axon_client_core::conversation::stream::SubscribeTarget;
use axon_client_core::conversation::subagent_message::{self, SubagentMessageReceipt};
use axon_client_core::conversation::submit;
use axon_client_core::conversation::tool_cancel::{self, ToolCancelReceipt};
use axon_client_core::conversation::wire::{SubmissionReceipt, UserAnswerItem};
use tauri::State;

use crate::{MobileAppState, android_tls};

/// 提交一条移动端用户消息（由 `ClientIdentity::app()` 自动标记 `sourceChannel="app"`）。
///
/// # Errors
///
/// 内容无效或网关拒绝提交时返回中文原因。
#[tauri::command(async)]
pub fn conversation_submit(
    workspace_id: String,
    session_id: Option<String>,
    destination: String,
    content: String,
    attachments: Option<Vec<String>>,
    model: Option<String>,
    reasoning_effort: Option<String>,
) -> Result<SubmissionReceipt, String> {
    android_tls::wait_ready();
    let client_location = crate::commands::location::capture_for_message_send();
    let receipt = submit::submit_message_with_location(
        &workspace_id,
        session_id.as_deref(),
        &destination,
        &content,
        attachments.as_deref().unwrap_or_default(),
        model.as_deref(),
        reasoning_effort.as_deref(),
        client_location.clone(),
    )?;
    crate::commands::location::schedule_backfill_after_submit(client_location.as_ref());
    Ok(receipt)
}

/// 提交 `builtin_ask_user_question` 交互式提问的答案。
///
/// # Errors
///
/// 参数非法或网关拒绝作答时返回中文原因。
#[tauri::command(async)]
pub fn conversation_answer_question(
    session_id: String,
    call_id: String,
    answers: Vec<UserAnswerItem>,
) -> Result<AnswerQuestionReceipt, String> {
    android_tls::wait_ready();
    answer_question::answer_question(&session_id, &call_id, &answers)
}

/// 列出指定会话下的历史 Interaction 索引。
///
/// # Errors
///
/// 网关不可达或响应无效时返回中文原因。
#[tauri::command(async)]
pub fn conversation_history(
    session_id: String,
    limit: Option<u32>,
    before_ms: Option<u64>,
    before_id: Option<String>,
) -> Result<SessionInteractions, String> {
    android_tls::wait_ready();
    let before = match (before_ms, before_id) {
        (Some(received_at_ms), Some(interaction_id)) if !interaction_id.trim().is_empty() => {
            Some(history::HistoryCursor {
                received_at_ms,
                interaction_id,
            })
        }
        _ => None,
    };
    history::session_interactions(&session_id, limit, before.as_ref())
}

/// 读取一条 Interaction 的历史帧分段。
///
/// # Errors
///
/// 网关不可达或响应无效时返回中文原因。
#[tauri::command(async)]
pub fn conversation_history_events(
    interaction_id: String,
    after: Option<u64>,
    limit: Option<u32>,
    tail: Option<bool>,
) -> Result<InteractionHistoryPage, String> {
    android_tls::wait_ready();
    history::interaction_events(&interaction_id, after, limit, tail.unwrap_or(false))
}

/// 对账某条会话下的交互式问答状态清单。
///
/// # Errors
///
/// 网关不可达或响应无效时返回中文原因。
#[tauri::command(async)]
pub fn conversation_session_questions(
    session_id: String,
    limit: Option<u32>,
) -> Result<Vec<QuestionSnapshot>, String> {
    android_tls::wait_ready();
    question_sync::session_questions(&session_id, limit)
}

/// 中断会话当前运行中的轮次。
///
/// # Errors
///
/// 网关不可达或拒绝中断时返回中文原因。
#[tauri::command(async)]
pub fn conversation_interrupt(session_id: String) -> Result<InterruptReceipt, String> {
    android_tls::wait_ready();
    interrupt::interrupt_session(&session_id)
}

/// 手动终止一条正在执行的工具调用（前台 shell / 检索）。
///
/// # Errors
///
/// 网关不可达或服务端拒绝时返回中文原因。
#[tauri::command(async)]
pub fn conversation_cancel_tool_call(
    session_id: String,
    part_id: String,
) -> Result<ToolCancelReceipt, String> {
    android_tls::wait_ready();
    tool_cancel::cancel_tool(&session_id, &part_id)
}

/// 请求服务端显式收口静默轮次。
///
/// # Errors
///
/// 网关不可达或服务端拒绝收口时返回中文原因。
#[tauri::command(async)]
pub fn conversation_settle_silent_turn(
    session_id: String,
    interaction_id: String,
) -> Result<SettleSilentTurnReceipt, String> {
    android_tls::wait_ready();
    interrupt::settle_silent_turn(&session_id, &interaction_id)
}

/// 读取会话上下文快照。
///
/// # Errors
///
/// 网关不可达或响应无效时返回中文原因。
#[tauri::command(async)]
pub fn conversation_context_snapshot(session_id: String) -> Result<SessionContextSnapshot, String> {
    android_tls::wait_ready();
    context_snapshot::read_context_snapshot(&session_id)
}

/// 读取会话运行态租约证据。
///
/// # Errors
///
/// 网关不可达或响应无效时返回中文原因。
#[tauri::command(async)]
pub fn conversation_session_live(session_id: String) -> Result<SessionLive, String> {
    android_tls::wait_ready();
    session_live::read_session_live(&session_id)
}

/// 停止指定后台作业。
///
/// # Errors
///
/// 网关不可达或服务端拒绝时返回中文原因。
#[tauri::command(async)]
pub fn conversation_stop_job(session_id: String, job_id: String) -> Result<JobStopReceipt, String> {
    android_tls::wait_ready();
    job_stop::stop_job(&session_id, &job_id)
}

/// 读取会话后台作业名册。
///
/// # Errors
///
/// 网关不可达或响应无效时返回中文原因。
#[tauri::command(async)]
pub fn conversation_session_jobs(
    session_id: String,
    settled: Option<Vec<String>>,
) -> Result<SessionJobsRoster, String> {
    android_tls::wait_ready();
    session_jobs::session_jobs(&session_id, &settled.unwrap_or_default())
}

/// 按字节游标增量读取后台作业输出。
///
/// # Errors
///
/// 网关不可达或归档不存在时返回中文原因。
#[tauri::command(async)]
pub fn conversation_job_output(
    session_id: String,
    job_id: String,
    offset: u64,
) -> Result<JobOutputStream, String> {
    android_tls::wait_ready();
    job_output::job_output(&session_id, &job_id, offset)
}

/// 读取会话关联的子代理列表。
///
/// # Errors
///
/// 网关不可达或响应无效时返回中文原因。
#[tauri::command(async)]
pub fn conversation_session_subagents(session_id: String) -> Result<SessionSubagents, String> {
    android_tls::wait_ready();
    session_read::session_subagents(&session_id)
}

/// 向运行中的子代理发送用户消息。
///
/// # Errors
///
/// 子代理不在运行或网关拒绝时返回中文原因。
#[tauri::command(async)]
pub fn conversation_send_subagent_message(
    session_id: String,
    agent_id: String,
    content: String,
) -> Result<SubagentMessageReceipt, String> {
    android_tls::wait_ready();
    subagent_message::send_subagent_message(&session_id, &agent_id, &content)
}

/// 登记当前活跃会话并异步推进续聊指针。
///
/// # Errors
///
/// 当前实现不会失败；保留 `Result` 与共享前端契约一致。
#[tauri::command(async)]
pub fn conversation_set_active_session(session_id: String, title: String) -> Result<(), String> {
    crate::notifications::set_active_session(&session_id);
    axon_client_core::session_context::set_active_session(&session_id, &title);
    let pointer_session = session_id.trim().to_owned();
    if !pointer_session.is_empty() {
        std::thread::spawn(move || {
            if let Err(error) =
                axon_client_core::session_menu::move_resume_pointer(&pointer_session)
            {
                eprintln!("WARNING: 续聊指针更新失败：{error}");
            }
        });
    }
    Ok(())
}

/// 订阅指定 Interaction 的实时事件流。
///
/// # Errors
///
/// 标识为空时返回中文原因。
#[tauri::command(async)]
pub fn conversation_watch(
    state: State<'_, MobileAppState>,
    workspace_id: String,
    interaction_id: String,
    resume_cursor: Option<String>,
) -> Result<(), String> {
    android_tls::wait_ready();
    if interaction_id.trim().is_empty() {
        return Err("Interaction 标识不能为空".to_owned());
    }
    if workspace_id.trim().is_empty() {
        return Err("工作区标识不能为空".to_owned());
    }
    state.conversation.watch(SubscribeTarget::Interaction {
        workspace_id,
        interaction_id,
        resume_cursor,
    });
    Ok(())
}

/// 订阅指定会话的轮次头事件。
///
/// # Errors
///
/// 标识为空时返回中文原因。
#[tauri::command(async)]
pub fn conversation_watch_turns(
    state: State<'_, MobileAppState>,
    workspace_id: String,
    session_id: String,
) -> Result<(), String> {
    android_tls::wait_ready();
    if session_id.trim().is_empty() {
        return Err("会话标识不能为空".to_owned());
    }
    if workspace_id.trim().is_empty() {
        return Err("工作区标识不能为空".to_owned());
    }
    state.conversation.watch(SubscribeTarget::SessionTurns {
        workspace_id,
        session_id,
    });
    Ok(())
}

/// 订阅一条会话的通知：与轮次头并存，首帧补齐尚未撤回的通知。
///
/// # Errors
///
/// 会话或工作区标识为空时返回中文原因。
#[tauri::command(async)]
pub fn conversation_watch_notifications(
    state: State<'_, MobileAppState>,
    workspace_id: String,
    session_id: String,
) -> Result<(), String> {
    android_tls::wait_ready();
    if session_id.trim().is_empty() {
        return Err("会话标识不能为空".to_owned());
    }
    if workspace_id.trim().is_empty() {
        return Err("工作区标识不能为空".to_owned());
    }
    state
        .conversation
        .watch(SubscribeTarget::SessionNotifications {
            workspace_id,
            session_id,
        });
    Ok(())
}

/// 取消指定订阅标识的事件流监听。
///
/// # Errors
///
/// 订阅标识为空时返回中文原因。
#[tauri::command(async)]
pub fn conversation_unsubscribe(
    state: State<'_, MobileAppState>,
    subscribe_id: String,
) -> Result<(), String> {
    if subscribe_id.trim().is_empty() {
        return Err("订阅标识不能为空".to_owned());
    }
    state.conversation.unsubscribe(subscribe_id.trim());
    Ok(())
}

/// 经网关上传附件字节并返回远端附件路径。
///
/// # Errors
///
/// 内容为空、超限或网关上传失败时返回中文原因。
#[tauri::command(async)]
pub fn attachment_stage(name: String, data_base64: String) -> Result<StagedAttachment, String> {
    android_tls::wait_ready();
    attachment::attachment_stage(name, data_base64)
}

/// 经网关拉取远端图片附件的数据地址用于安全预览。
///
/// # Errors
///
/// 非图片、超限或网关读取失败时返回中文原因。
#[tauri::command(async)]
pub fn attachment_preview(path: String) -> Result<String, String> {
    android_tls::wait_ready();
    attachment::attachment_preview(path)
}

/// 云档案下的媒体播放地址：直连返回网关 URL，隧道返回本地回环代理 URL。
///
/// # Errors
///
/// 路径无法映射成网关内容路由，或云档案缺少凭据。
#[tauri::command(async)]
pub fn attachment_media_url(path: String) -> Result<Option<String>, String> {
    android_tls::wait_ready();
    // 穿透档案或直连凭据缺失时不要中断，继续走本机回环代理拆 Range 分块。
    let direct = attachment::attachment_media_url(path.clone())
        .ok()
        .flatten();
    if let Some(url) = direct {
        return Ok(Some(url));
    }
    let (root, name) = axon_client_core::workspace_media::media_target(&path)?;
    let Some(port) = crate::media_proxy::port() else {
        return Ok(None);
    };
    let Some(token) = crate::media_proxy::token() else {
        return Ok(None);
    };
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("root", &root)
        .append_pair("path", &name)
        .append_pair("token", token)
        .finish();
    Ok(Some(format!("http://127.0.0.1:{port}/media?{query}")))
}
