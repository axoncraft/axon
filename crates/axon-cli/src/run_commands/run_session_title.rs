//! 会话标题生成：每满三轮用快速模型总结最近用户消息。
//!
//! 生成发生在轮后独立线程里，不占回合延迟；读取端只认 `sessions.title`，三端因此
//! 同源。失败一律静默：标题是装饰性事实，不能因为一次模型抖动把成功的一轮变成报错。

use std::path::Path;

use axon_session::SessionKind;
use rusqlite::OptionalExtension as _;

use super::run_agent_store;

/// 触发间隔：每满三轮对话更新一次标题。
const SESSION_TITLE_TURN_INTERVAL: u64 = 3;
/// 标题轮所在内部会话的绑定键前缀：键是 `<前缀><目标会话标识>`，会话按此稳定复用。
const SESSION_TITLE_SESSION_KEY_PREFIX: &str = "session-title:";
/// 标题轮的来源客户端标识：与 cron 的 `cron` 并列，便于按来源区分后台轮次。
pub(super) const SESSION_TITLE_CLIENT_ID: &str = axon_session_runtime::ORIGIN_CHANNEL_SESSION_TITLE;
/// 标题轮的极简系统提示：只输出单个标题，不挂载编码提示或工具清单。
pub(super) const SESSION_TITLE_SYSTEM_PROMPT: &str =
    "你是 AXON 的会话标题生成器。只按用户消息里的要求输出单个简洁标题，不调用工具、不解释。";

/// 判断当前请求是否来自会话标题生成器的内部后台轮次。
pub(super) fn is_session_title_transport(transport_context: Option<&serde_json::Value>) -> bool {
    transport_context
        .and_then(|context| context.get(axon_session_runtime::ORIGIN_CHANNEL_KEY))
        .and_then(serde_json::Value::as_str)
        == Some(SESSION_TITLE_CLIENT_ID)
}
/// 送给模型的用户消息上限；超过时取最新这些条。
const SESSION_TITLE_MAX_MESSAGES: usize = 10;
/// 单条消息进入提示词的截断长度，避免一次超长粘贴把提示词撑爆。
const SESSION_TITLE_MESSAGE_CLIP_CHARS: usize = 400;
/// 标题字符上限，与读取端口的上限保持一致。
const SESSION_TITLE_MAX_CHARS: usize = 24;
/// 生成器角色说明；随提示词一起下发，避免为一条首轮就返回的任务另开 system 通道。
const SESSION_TITLE_TASK_GUIDE: &str = "你是 AXON 的会话标题生成器。根据下面这组用户消息，概括这条对话到底在做什么。只输出标题本身：不加引号、不加书名号、不加句末标点、不写解释、不写「用户」「对话」「关于」这类空词。标题长度 8 到 24 个汉字，尽量包含具体对象（文件、模块、命令、错误、需求名）。";

/// 轮后判定是否满足生成条件；满足则起后台线程并返回 `true`。
///
/// 计数、取消息与模型调用**全部**在后台线程里完成：回合收口路径上只留一次线程创建，
/// 不给主回合加任何库读取或模型等待。
pub(super) fn maybe_spawn_session_title_generation(
    config_path: &Path,
    session_id: &str,
    cwd: &Path,
    agent_is_root: bool,
) -> bool {
    // 子代理的轮次不是用户的轮次：拿它生成只会把会话标题改成子任务名。
    if !agent_is_root || session_id.is_empty() {
        return false;
    }
    let config_path = config_path.to_path_buf();
    let cwd = cwd.to_path_buf();
    let session_id = session_id.to_owned();
    std::thread::spawn(move || {
        if let Err(error) = run_session_title_job(&config_path, &cwd, &session_id) {
            axon_logger::warning(&format!(
                "会话标题生成跳过: session_id={session_id}, error={error}"
            ));
        }
    });
    true
}

/// 后台任务主体：先读标题锁，未锁时按轮次判断，再取消息、调模型、写回。
fn run_session_title_job(config_path: &Path, cwd: &Path, session_id: &str) -> Result<(), String> {
    let store = run_agent_store::shared_runtime_store(config_path)?;
    // 第一个库操作必须读标题与锁：锁定后连 COUNT 都不做，更不能读消息或发起模型轮。
    let stored = stored_session_title(&store, session_id)?;
    let title_locked = stored.as_ref().is_some_and(|(_, locked)| *locked);
    if title_locked {
        return Ok(());
    }
    // 入站消息、会话标题与轮数都挂在会话身份上：这里收到的就是会话标识，不再换算。
    let turn_count = count_user_messages(&store, session_id)?;
    let stored_title = stored.as_ref().map(|(title, _)| title.as_str());
    if !title_generation_due(turn_count, stored_title, title_locked) {
        return Ok(());
    }
    generate_session_title(config_path, cwd, session_id, turn_count)
}

/// 是否该跑一次自动标题：锁定即彻底跳过；空标题在满 3 轮后补跑；
/// 否则只在满 3 的倍数轮更新。
fn title_generation_due(turn_count: u64, stored_title: Option<&str>, title_locked: bool) -> bool {
    !title_locked
        && turn_count >= SESSION_TITLE_TURN_INTERVAL
        && (stored_title.is_none_or(|title| title.trim().is_empty())
            || turn_count.is_multiple_of(SESSION_TITLE_TURN_INTERVAL))
}

/// 读取控制面已登记的标题与锁定标记；会话行不存在返回 `None`，空标题按空字符串返回。
fn stored_session_title(
    store: &axon_session::SqliteRuntimeStore,
    session_id: &str,
) -> Result<Option<(String, bool)>, String> {
    store
        .with_read_connection(|connection| {
            connection
                .query_row(
                    "SELECT title, title_locked FROM sessions WHERE session_id=?1",
                    [session_id],
                    |row| {
                        let title = row.get::<_, Option<String>>(0)?.unwrap_or_default();
                        let title_locked = row.get::<_, i64>(1)? != 0;
                        Ok((title, title_locked))
                    },
                )
                .optional()
        })
        .map_err(|error| error.to_string())
}

/// 该车道下用户消息条数；走 `inbox_session_recent` 的索引前缀，不扫正文。
fn count_user_messages(
    store: &axon_session::SqliteRuntimeStore,
    session_id: &str,
) -> Result<u64, String> {
    store
        .with_read_connection(|connection| {
            connection.query_row(
                "SELECT COUNT(*) FROM inbox WHERE session_id=?1",
                [session_id],
                |row| row.get::<_, i64>(0),
            )
        })
        .map(|count| u64::try_from(count).unwrap_or(0))
        .map_err(|error| error.to_string())
}

/// 最近若干条用户消息，按时间先后返回。
fn recent_user_messages(
    store: &axon_session::SqliteRuntimeStore,
    session_id: &str,
    limit: usize,
) -> Result<Vec<String>, String> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut messages = store
        .with_read_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT content FROM inbox WHERE session_id=?1 \
                 ORDER BY received_at_ms DESC, interaction_id DESC LIMIT ?2",
            )?;
            let rows = statement.query_map(rusqlite::params![session_id, limit], |row| {
                row.get::<_, String>(0)
            })?;
            rows.collect::<rusqlite::Result<Vec<String>>>()
        })
        .map_err(|error| error.to_string())?;
    messages.reverse();
    Ok(messages)
}

/// 生成并写回标题：走与 cron 相同的一次后台轮（提交 Interaction，等 durable 终态）。
///
/// 标题轮落在一条按 `session-title:<目标会话>` 绑定的内部会话上（`kind=cron`，
/// 不进侧栏清单）：它有完整逐字稿可复查，但不会在用户会话里留下可见轮次。
/// 本函数只在后台线程里被调用，因此这里等 daemon 终态也不占主回合。
fn generate_session_title(
    config_path: &Path,
    cwd: &Path,
    session_id: &str,
    turn_count: u64,
) -> Result<(), String> {
    let store = super::run_turn_metrics::shared_store(config_path)?;
    let messages = recent_user_messages(&store, session_id, SESSION_TITLE_MAX_MESSAGES)?;
    if messages.is_empty() {
        return Err("没有可用的用户消息".to_owned());
    }
    let Some(prompt) = build_prompt(&messages) else {
        return Err("用户消息全部为空".to_owned());
    };
    let loaded = axon_config::ConfigLoader::load_from_path(config_path)
        .map_err(|error| format!("{error:?}"))?;
    // 内部会话按键稳定绑定：同一目标会话的所有标题轮共用一条，历史连续。
    let key = format!("{SESSION_TITLE_SESSION_KEY_PREFIX}{session_id}");
    let internal_session = crate::cron_commands::resolve_session_bound_to(
        config_path,
        SessionKind::Cron,
        &key,
        cwd,
        axon_time::unix_now_ms(),
    )?;
    let mut interaction = super::prepare_background_interaction(
        &internal_session,
        cwd,
        Some(config_path),
        crate::cron_commands::CRON_AGENT_CHANNEL,
        &key,
        &prompt,
        axon_time::unix_now_ms(),
        Some(SESSION_TITLE_CLIENT_ID),
    )?
    .interaction;
    // 标题生成固定用快速模型：它只做一句话概括，不该占据主力模型的一轮。
    interaction.model = Some(loaded.config.agent.fast_model.clone());
    let output = super::execute_daemon_interaction(
        interaction,
        cwd,
        Some(config_path),
        None,
        &|| false,
        None,
    )?;
    let title = clean_title(&output.response).ok_or_else(|| "模型输出没有可用标题".to_owned())?;
    store
        .update_session_title(session_id, &title)
        .map_err(|error| error.to_string())?;
    axon_logger::debug(&format!(
        "会话标题已更新: session_id={session_id}, turns={turn_count}, title={title}"
    ));
    Ok(())
}

/// 拼接生成提示词；全部消息都为空时返回 `None`。
fn build_prompt(messages: &[String]) -> Option<String> {
    let mut prompt = String::from(SESSION_TITLE_TASK_GUIDE);
    prompt.push_str("\n\n按时间先后排列的用户消息：\n");
    let mut appended = 0_usize;
    for message in messages {
        let clipped = clip_message(message);
        if clipped.is_empty() {
            continue;
        }
        appended += 1;
        prompt.push_str(&format!("{appended}. {clipped}\n"));
    }
    if appended == 0 {
        return None;
    }
    prompt.push_str("\n只输出标题。");
    Some(prompt)
}

/// 压掉空白并把单条消息截断到上限。
fn clip_message(message: &str) -> String {
    let normalized = message.split_whitespace().collect::<Vec<_>>().join(" ");
    normalized
        .chars()
        .take(SESSION_TITLE_MESSAGE_CLIP_CHARS)
        .collect()
}

/// 清洗模型输出：取首个非空行，剥掉包裹符号与句末标点，再截断到上限。
fn clean_title(raw: &str) -> Option<String> {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?
        .trim_start_matches(['#', '>', '-', '*', '+', '"', '\'', '“', '《', '「'])
        .trim_end_matches([
            '"', '\'', '”', '》', '」', '。', '.', '！', '!', '？', '?', '：', ':',
        ])
        .trim();
    let normalized = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = normalized
        .chars()
        .take(SESSION_TITLE_MAX_CHARS)
        .collect::<String>();
    if title.is_empty() { None } else { Some(title) }
}

#[cfg(test)]
mod tests {
    use super::{
        build_prompt, clean_title, clip_message, count_user_messages, recent_user_messages,
        stored_session_title, title_generation_due,
    };
    use axon_session::RuntimeStore as _;

    fn seeded_store(messages: usize) -> axon_session::SqliteRuntimeStore {
        seeded_lane("session-title", "session-title", messages)
    }

    /// 车道标识与执行会话标识不同的真实形态：`run_session_id` 才是宿主交给生成器的值。
    fn seeded_lane(lane: &str, run_id: &str, messages: usize) -> axon_session::SqliteRuntimeStore {
        let directory = axon_test_support::test_temp_dir();
        let store = axon_session::SqliteRuntimeStore::new(directory.path().join("runtime.sqlite3"));
        store.initialize().expect("初始化运行态库");
        let mut batch = format!(
            "INSERT INTO sessions(session_id,current_run_id,root_session_id,trust_scope,kind,cwd,status,owner_host_id,owner_generation,worker_attempt,context_version,last_checkpoint_seq,last_event_sequence,last_activity_at_ms,created_at_ms,updated_at_ms)
                 VALUES('{lane}','{run_id}',NULL,'private','primary','/w','idle',NULL,NULL,0,0,0,0,1,1,1);"
        );
        for index in 1..=messages {
            batch.push_str(&format!(
                "INSERT INTO inbox(interaction_id,source_channel,source_message_id,scope_json,audience_json,reply_route_json,content,received_at_ms,updated_at_ms,session_id)
                     VALUES('i-{index}','tui','m-{index}','{{}}','{{}}','{{}}','m{index}',{index},{index},'{lane}');"
            ));
        }
        store
            .with_read_connection(|connection| connection.execute_batch(&batch))
            .expect("插入入站消息");
        store
    }

    #[test]
    fn counts_user_messages_for_the_lane() {
        let store = seeded_store(4);
        assert_eq!(count_user_messages(&store, "session-title").unwrap(), 4);
        assert_eq!(count_user_messages(&store, "session-unknown").unwrap(), 0);
    }

    #[test]
    fn recent_messages_take_the_latest_window_in_chronological_order() {
        let store = seeded_store(12);
        let messages = recent_user_messages(&store, "session-title", 10).expect("读取消息");
        assert_eq!(messages.len(), 10);
        // 超上限时保留最新十条，并按时间先后交给模型。
        assert_eq!(messages.first().map(String::as_str), Some("m3"));
        assert_eq!(messages.last().map(String::as_str), Some("m12"));
    }

    #[test]
    fn stored_title_distinguishes_first_fill_from_regeneration() {
        let store = seeded_store(3);
        // 会话行存在但标题为空：属于首次补跑，不能当成「已经生成过」。
        assert_eq!(
            stored_session_title(&store, "session-title").unwrap(),
            Some((String::new(), false))
        );
        assert_eq!(
            stored_session_title(&store, "session-unknown").unwrap(),
            None
        );

        store
            .update_session_title("session-title", "已有标题")
            .expect("写入标题");
        assert_eq!(
            stored_session_title(&store, "session-title").unwrap(),
            Some(("已有标题".to_owned(), false))
        );
    }

    #[test]
    fn title_generation_due_respects_lock_empty_title_and_turn_boundary() {
        assert!(
            !title_generation_due(9, Some("已有标题"), true),
            "锁定后无论轮数多少都跳过"
        );
        assert!(
            title_generation_due(3, Some(""), false),
            "空标题满三轮应补跑"
        );
        assert!(
            title_generation_due(3, None, false),
            "无会话行也按空标题补跑"
        );
        assert!(
            !title_generation_due(4, Some("已有标题"), false),
            "非空标题只在三的倍数轮更新"
        );
        assert!(title_generation_due(6, Some("已有标题"), false));
    }

    #[test]
    fn stored_session_title_reads_the_lock_flag() {
        let store = seeded_store(3);
        store
            .with_read_connection(|connection| {
                connection.execute(
                    "UPDATE sessions SET title='我改的名字', title_locked=1 WHERE session_id=?1",
                    ["session-title"],
                )
            })
            .expect("人工改名并置锁");

        assert_eq!(
            stored_session_title(&store, "session-title").unwrap(),
            Some(("我改的名字".to_owned(), true))
        );
    }

    #[test]
    fn clean_title_strips_wrapping_and_trailing_punctuation() {
        assert_eq!(
            clean_title("“修复 Provider 超时问题。”\n说明：...").as_deref(),
            Some("修复 Provider 超时问题")
        );
        assert_eq!(clean_title("   \n  "), None);
    }

    #[test]
    fn clean_title_bounds_length() {
        let long = clean_title(&"超长标题".repeat(20)).expect("应得到标题");
        assert_eq!(long.chars().count(), 24);
    }

    #[test]
    fn prompt_numbers_messages_and_skips_blank_ones() {
        let messages = vec!["第一条".to_owned(), "   ".to_owned(), "第三条".to_owned()];
        let prompt = build_prompt(&messages).expect("应有提示词");
        assert!(prompt.contains("1. 第一条"));
        assert!(prompt.contains("2. 第三条"));
        assert!(prompt.ends_with("只输出标题。"));
        assert_eq!(build_prompt(&["  ".to_owned()]), None);
    }

    #[test]
    fn message_clip_collapses_whitespace() {
        assert_eq!(clip_message("  a \n\n b  "), "a b");
    }
}
