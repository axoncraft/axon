use super::{canonical_checkpoint, policy};
use crate::insert_then_compress::WindowRolloverPolicyRuntime;
use crate::{AgentModelMessage, AgentModelMessageKind};

/// 换窗说明（低权威运行态 note）之外的消息正文。
///
/// 更早轮次只允许以骨架形式出现在换窗说明里，不得再作为独立的 user/assistant 消息回到窗口。
fn contents_outside_digest(messages: &[AgentModelMessage]) -> Vec<&str> {
    messages
        .iter()
        .filter(|message| {
            message.kind
                != AgentModelMessageKind::RuntimeNote(crate::AgentRuntimeNoteKind::RolloverDigest)
        })
        .map(|message| message.content.as_str())
        .collect()
}

#[test]
fn compaction_preserves_stable_prefix_and_reloads_active_turn_context() {
    let mut runtime = WindowRolloverPolicyRuntime::new(policy(4_000));
    let messages = vec![
        AgentModelMessage::context("system", "稳定系统"),
        AgentModelMessage::context(
            "system",
            "<assistant-profile-context>soul</assistant-profile-context>",
        ),
        AgentModelMessage::context(
            "developer",
            "<user-agents-context>global rules</user-agents-context>",
        ),
        AgentModelMessage::injected_context(
            "developer",
            "# AGENTS.md instructions\n<INSTRUCTIONS>workspace rules</INSTRUCTIONS>",
        ),
        AgentModelMessage::injected_context(
            "developer",
            "<agent-context-snapshot>ledger=task memory=memory result=result</agent-context-snapshot>",
        ),
        AgentModelMessage::text("user", "当前任务"),
        AgentModelMessage::text("assistant", "处理中"),
    ];
    runtime.refresh_fresh_window_context(&messages);

    let rebuilt =
        runtime.rebuild_with_compression(&messages, &canonical_checkpoint(&messages, "轮转摘要"));

    let prefix = rebuilt
        .messages
        .iter()
        .take(3)
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        prefix,
        vec![
            "稳定系统",
            "<assistant-profile-context>soul</assistant-profile-context>",
            "<user-agents-context>global rules</user-agents-context>",
        ]
    );
    assert!(
        rebuilt
            .messages
            .iter()
            .any(|message| { message.content.contains("# AGENTS.md instructions") })
    );
    assert!(
        rebuilt
            .messages
            .iter()
            .any(|message| message.content.contains("ledger=task"))
    );
    let checkpoint_index = rebuilt
        .messages
        .iter()
        .position(|message| message.kind == AgentModelMessageKind::ConversationCheckpoint)
        .expect("新窗口应包含 checkpoint");
    let workspace_context_index = rebuilt
        .messages
        .iter()
        .position(|message| message.content.contains("# AGENTS.md instructions"))
        .expect("active turn Workspace 上下文应被重装");
    assert!(checkpoint_index < workspace_context_index);
    assert_eq!(
        rebuilt
            .messages
            .last()
            .map(|message| message.content.as_str()),
        Some("当前任务")
    );
}

/// 换窗边界以 kind 为准：紧邻用户请求的注入带入，遇到 assistant 立即截断。
#[test]
fn fresh_window_keeps_injected_context_and_stops_at_assistant_boundary() {
    let mut runtime = WindowRolloverPolicyRuntime::new(policy(8_000));
    let messages = vec![
        AgentModelMessage::context("system", "稳定系统"),
        AgentModelMessage::injected_context(
            "developer",
            "<environment-context>旧轮环境</environment-context>",
        ),
        AgentModelMessage::text("user", "上一轮问题"),
        AgentModelMessage::text("assistant", "上一轮回答"),
        AgentModelMessage::injected_context(
            "developer",
            "<environment-context>本轮环境</environment-context>",
        ),
        AgentModelMessage::text("user", "本轮问题"),
    ];
    runtime.refresh_fresh_window_context(&messages);

    let rebuilt =
        runtime.rebuild_with_compression(&messages, &canonical_checkpoint(&messages, "轮转摘要"));
    let contents = rebuilt
        .messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>();

    assert!(
        contents.iter().any(|content| content.contains("本轮环境")),
        "紧邻用户请求的注入上下文必须随 turn 一起带入：{contents:?}"
    );
    assert!(
        contents.contains(&"本轮问题"),
        "当前用户请求必须在：{contents:?}"
    );
    assert!(
        !contents_outside_digest(&rebuilt.messages)
            .iter()
            .any(|content| content.contains("上一轮问题")),
        "上一轮问题只能以骨架出现在换窗说明里，不得作为独立消息回到窗口：{contents:?}"
    );
    assert!(
        !contents.iter().any(|content| content.contains("旧轮环境")),
        "旧轮环境块不得被带入新窗口：{contents:?}"
    );

    /*
     * 最后一条回复按新契约只出现在换窗说明的「最后一条回复」段里，不能再作为独立消息
     * 回到 tail：那等于把上一轮整段对话重新装回来，换窗就没意义了。
     */
    let digest_index = rebuilt
        .messages
        .iter()
        .position(|message| {
            message.kind
                == crate::AgentModelMessageKind::RuntimeNote(
                    crate::AgentRuntimeNoteKind::RolloverDigest,
                )
        })
        .expect("换窗说明必须存在");
    assert!(
        rebuilt.messages[digest_index]
            .content
            .contains("上一轮回答"),
        "最后一条回复必须出现在换窗说明里：{}",
        rebuilt.messages[digest_index].content
    );
    assert!(
        rebuilt.messages[digest_index]
            .content
            .contains("用户：上一轮问题"),
        "最近已完成轮次的骨架必须带上用户诉求：{}",
        rebuilt.messages[digest_index].content
    );
    let tail = &rebuilt.messages[digest_index + 1..];
    assert_eq!(tail.len(), 2, "tail 只留注入上下文 + 当前用户请求");
    assert!(tail[0].content.contains("本轮环境"));
    assert_eq!(tail[1].content, "本轮问题");
}

/// 端到端：长会话换窗后，仍能回答「换窗前的决定是什么」，且能指向回读来源。
#[test]
fn fresh_window_can_still_answer_the_decision_made_before_rollover() {
    use crate::session_notes::{GoalAnchor, SessionNotes};
    use crate::session_notes_store::NotesStore;

    let directory = axon_test_support::test_temp_dir();
    let session_dir = directory.path();
    // 关键决策写进自由格式工作便签：换窗后要么内联在摘要里，要么能按路径回读。
    let decision = "决定：换窗契约采用模型提交优先、运行时只校验预算";
    NotesStore::write_file(session_dir, "checkpoint.md", decision, 1_000).expect("写入工作便签");
    let notes = SessionNotes::new(GoalAnchor::new("上下文换窗改造", Vec::new()), 1_000);

    let mut runtime = WindowRolloverPolicyRuntime::new(policy(4_000));
    let messages = vec![
        AgentModelMessage::context("system", "稳定系统"),
        AgentModelMessage::context(
            "system",
            "<assistant-profile-context>soul</assistant-profile-context>",
        ),
        AgentModelMessage::text("user", "先看长日志"),
        AgentModelMessage::text("assistant", "x".repeat(4_000)),
        AgentModelMessage::injected_context(
            "developer",
            "<environment-context>shell=pwsh</environment-context>",
        ),
        AgentModelMessage::text("user", "继续，按刚才的决定做"),
    ];
    runtime.refresh_fresh_window_context(&messages);

    let summary = notes
        .try_render_canonical_summary(session_dir, &messages)
        .expect("生成交接摘要");
    assert!(
        summary.contains(decision),
        "短便签正文必须内联进摘要，新窗口才能直接读到决定：{summary}"
    );

    let checkpoint =
        crate::CanonicalCheckpoint::parse(&summary, &messages).expect("摘要必须通过完整性门禁");
    let rebuilt = runtime.rebuild_with_compression(&messages, &checkpoint);
    let window_text = rebuilt
        .messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<String>();

    assert!(
        window_text.contains(decision),
        "新窗口必须能直接回答换窗前的决定：{window_text}"
    );
    assert!(
        window_text.contains("当前窗口交接事实"),
        "新窗口必须带上交接摘要标记：{window_text}"
    );
    assert!(
        !contents_outside_digest(&rebuilt.messages)
            .iter()
            .any(|content| content.contains("先看长日志")),
        "更早的 turn 只能以骨架出现在换窗说明里，不得作为独立消息搬进新窗口：{window_text}"
    );
    assert!(
        window_text.contains("用户：先看长日志"),
        "换窗说明必须带上最近已完成轮次的骨架：{window_text}"
    );
    let read_back =
        NotesStore::read_file(session_dir, "checkpoint.md", None, None).expect("回读工作便签");
    assert!(
        read_back.text.contains(decision),
        "即使摘要被裁剪，也必须能按路径回读到原始决定"
    );
}

/// 端到端：长便签换窗后只留路径，但按路径回读仍能拿到决策原文。
#[test]
fn fresh_window_points_to_long_note_and_decision_stays_readable() {
    use crate::session_notes::{GoalAnchor, SessionNotes};
    use crate::session_notes_store::NotesStore;

    let directory = axon_test_support::test_temp_dir();
    let session_dir = directory.path();
    let decision = "决定：长便签只给路径，细节由新窗口回读";
    let long_note = format!("{decision}\n{}", "补充细节".repeat(2_000));
    // 绕过写入闸门直接落盘，构造「历史遗留的长便签」：本用例验证渲染侧只留路径、不内联正文。
    let notes_dir = NotesStore::notes_root(session_dir);
    std::fs::create_dir_all(&notes_dir).expect("创建便签目录");
    std::fs::write(notes_dir.join("checkpoint.md"), &long_note).expect("写入长便签");
    let notes = SessionNotes::new(GoalAnchor::new("上下文换窗改造", Vec::new()), 1_000);

    let summary = notes
        .try_render_canonical_summary(session_dir, &[])
        .expect("生成交接摘要");

    assert!(
        summary.contains("便签 checkpoint.md"),
        "长便签必须在摘要里留下可定位的路径：{summary}"
    );
    assert!(!summary.contains(&long_note), "长便签正文不得整段塞进摘要");
    assert!(
        summary.len() <= crate::session_notes::SESSION_NOTES_CHECKPOINT_MAX_BYTES,
        "摘要必须落在字节硬上限内"
    );

    let read_back =
        NotesStore::read_file(session_dir, "checkpoint.md", None, None).expect("回读长便签");
    assert!(
        read_back.text.contains(decision),
        "换窗后必须能按路径读到决策原文"
    );
}

#[test]
fn fresh_window_carries_latest_workspace_and_skills_when_deduped_in_turn() {
    let mut runtime = WindowRolloverPolicyRuntime::new(policy(8_000));
    let messages = vec![
        AgentModelMessage::context("system", "稳定系统"),
        AgentModelMessage::injected_context(
            "developer",
            "# AGENTS.md instructions for /ws\n<INSTRUCTIONS>规则</INSTRUCTIONS>",
        ),
        AgentModelMessage::injected_context(
            "developer",
            "<available-skills-context>\n- name: review\n</available-skills-context>",
        ),
        AgentModelMessage::injected_context(
            "developer",
            "<environment-context>旧轮环境</environment-context>",
        ),
        AgentModelMessage::text("user", "第一轮问题"),
        AgentModelMessage::text("assistant", "第一轮回答"),
        AgentModelMessage::injected_context(
            "developer",
            "<clock-context>\nnow: 2\n</clock-context>",
        ),
        AgentModelMessage::text("user", "第二轮问题"),
    ];
    runtime.refresh_fresh_window_context(&messages);

    let rebuilt =
        runtime.rebuild_with_compression(&messages, &canonical_checkpoint(&messages, "轮转摘要"));
    let contents = rebuilt
        .messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>();

    let agents_pos = contents
        .iter()
        .position(|content| content.contains("# AGENTS.md instructions"))
        .expect("去重场景换窗后必须携带最新 AGENTS.md");
    let skills_pos = contents
        .iter()
        .position(|content| content.contains("<available-skills-context>"))
        .expect("去重场景换窗后必须携带最新 available-skills-context");
    let clock_pos = contents
        .iter()
        .position(|content| content.contains("<clock-context>"))
        .expect("本轮时钟块必须在");
    assert!(agents_pos < skills_pos);
    assert!(skills_pos < clock_pos);
    assert!(
        contents.iter().all(|content| !content.contains("旧轮环境")),
        "不得把旧轮环境块一并带入新窗口：{contents:?}"
    );
}

#[test]
fn fresh_window_preserves_recent_tool_locators_without_leaking_prior_user_prompt() {
    let mut runtime = WindowRolloverPolicyRuntime::new(policy(8_000));
    let messages = vec![
        AgentModelMessage::context("system", "稳定系统"),
        AgentModelMessage::text("user", "上一轮排查任务"),
        AgentModelMessage::text("assistant", "").with_tool_calls(vec![
            crate::AgentModelToolCallMetadata {
                id: "call-read".to_owned(),
                name: "builtin.read_file".to_owned(),
                input: axon_domain::ToolCallInput::Text(r#"{"path":"src/router.rs"}"#.to_owned()),
            },
            crate::AgentModelToolCallMetadata {
                id: "call-notes".to_owned(),
                name: "builtin.notes_write_file".to_owned(),
                input: axon_domain::ToolCallInput::Text(r#"{"path":"checkpoint.md"}"#.to_owned()),
            },
        ]),
        AgentModelMessage::tool_result(
            "call-read",
            serde_json::json!({
                "tool": "builtin.read_file",
                "status": "completed",
                "metadata": {
                    "kind": "read_file",
                    "path": "src/router.rs",
                    "page": { "lineStart": 10, "lineEnd": 85 }
                }
            })
            .to_string(),
            true,
        ),
        AgentModelMessage::tool_result(
            "call-notes",
            serde_json::json!({
                "tool": "builtin.notes_write_file",
                "status": "completed",
                "metadata": { "path": "checkpoint.md" }
            })
            .to_string(),
            true,
        ),
        AgentModelMessage::text("assistant", "已记录断点"),
        AgentModelMessage::text("user", "继续修复"),
    ];
    runtime.refresh_fresh_window_context(&messages);

    let rebuilt =
        runtime.rebuild_with_compression(&messages, &canonical_checkpoint(&messages, "轮转摘要"));
    let digest = rebuilt
        .messages
        .iter()
        .find(|message| {
            message.kind
                == crate::AgentModelMessageKind::RuntimeNote(
                    crate::AgentRuntimeNoteKind::RolloverDigest,
                )
        })
        .expect("换窗说明必须存在");

    assert!(digest.content.contains("src/router.rs"));
    assert!(digest.content.contains("10-85"));
    assert!(!digest.content.contains("builtin.notes_write_file"));
    assert!(
        contents_outside_digest(&rebuilt.messages)
            .iter()
            .all(|content| !content.contains("上一轮排查任务")),
        "上一轮用户消息只能以骨架出现在换窗说明里，不得作为独立消息回到窗口"
    );
    assert!(
        digest.content.contains("用户：上一轮排查任务"),
        "换窗说明必须带上最近已完成轮次的骨架：{}",
        digest.content
    );
}

#[test]
fn fresh_window_keeps_cacheable_workspace_prefix_before_checkpoint_without_duplicating() {
    let mut runtime = WindowRolloverPolicyRuntime::new(policy(8_000));
    let messages = vec![
        AgentModelMessage::context("system", "稳定系统"),
        AgentModelMessage::context(
            "developer",
            "# AGENTS.md instructions\n\n<INSTRUCTIONS>repo rules</INSTRUCTIONS>",
        ),
        AgentModelMessage::context(
            "developer",
            "<available-skills-context>\nskill-a\n</available-skills-context>",
        ),
        AgentModelMessage::text("user", "上一轮问题"),
        AgentModelMessage::text("assistant", "上一轮回答"),
        AgentModelMessage::injected_context(
            "developer",
            "<clock-context>\nnow: 2\n</clock-context>",
        ),
        AgentModelMessage::text("user", "本轮问题"),
    ];
    runtime.refresh_fresh_window_context(&messages);

    let rebuilt =
        runtime.rebuild_with_compression(&messages, &canonical_checkpoint(&messages, "轮转摘要"));
    let agents_positions = rebuilt
        .messages
        .iter()
        .enumerate()
        .filter_map(|(idx, msg)| {
            msg.content
                .contains("# AGENTS.md instructions")
                .then_some((idx, msg))
        })
        .collect::<Vec<_>>();
    let skills_positions = rebuilt
        .messages
        .iter()
        .enumerate()
        .filter_map(|(idx, msg)| {
            msg.content
                .contains("<available-skills-context>")
                .then_some((idx, msg))
        })
        .collect::<Vec<_>>();
    let checkpoint_pos = rebuilt
        .messages
        .iter()
        .position(|msg| msg.kind == crate::AgentModelMessageKind::ConversationCheckpoint)
        .expect("checkpoint 必须存在");
    let clock_pos = rebuilt
        .messages
        .iter()
        .position(|msg| msg.content.contains("<clock-context>"))
        .expect("clock 必须存在");

    assert_eq!(agents_positions.len(), 1);
    assert_eq!(skills_positions.len(), 1);
    assert!(!agents_positions[0].1.cache_excluded);
    assert!(!skills_positions[0].1.cache_excluded);
    assert!(agents_positions[0].0 < skills_positions[0].0);
    assert!(skills_positions[0].0 < checkpoint_pos);
    assert!(checkpoint_pos < clock_pos);
}
