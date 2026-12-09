use serde_json::json;

use super::{ROLLOVER_SKELETON_MAX_CHARS, collect_recent_turn_skeletons};
use crate::AgentModelMessage;

fn read_output(path: &str) -> String {
    json!({
        "tool": "builtin.read_file",
        "status": "completed",
        "summary": "ok",
        "metadata": { "path": path, "lineStart": 1, "lineEnd": 40 }
    })
    .to_string()
}

fn turn(user: &str, path: &str, reply: &str) -> Vec<AgentModelMessage> {
    vec![
        AgentModelMessage::text("user", user),
        AgentModelMessage::tool_result(format!("call-{path}"), read_output(path), true),
        AgentModelMessage::text("assistant", reply),
    ]
}

#[test]
fn keeps_only_the_two_latest_completed_turns_and_excludes_the_active_one() {
    let mut messages = Vec::new();
    messages.extend(turn("第一轮诉求", "crates/a.rs", "第一轮结论"));
    messages.extend(turn("第二轮诉求", "crates/b.rs", "第二轮结论"));
    messages.extend(turn("第三轮诉求", "crates/c.rs", "第三轮结论"));
    messages.push(AgentModelMessage::text("user", "当前活动轮"));

    let skeletons = collect_recent_turn_skeletons(&messages);

    assert_eq!(skeletons.len(), 2);
    assert!(
        skeletons[0].text.contains("第二轮诉求"),
        "{}",
        skeletons[0].text
    );
    assert!(
        !skeletons[0].text.contains("第二轮结论"),
        "assistant 结论应留在归档：{}",
        skeletons[0].text
    );
    assert!(skeletons[0].text.contains("path=crates/b.rs lines=1-40"));
    assert!(skeletons[1].text.contains("第三轮诉求"));
    assert!(
        skeletons
            .iter()
            .all(|skeleton| !skeleton.text.contains("第一轮")
                && !skeleton.text.contains("当前活动轮"))
    );
    assert_eq!(
        skeletons[1].locators,
        vec!["builtin.read_file: path=crates/c.rs lines=1-40".to_owned()]
    );
}

#[test]
fn single_user_request_has_no_completed_turn() {
    let messages = turn("唯一一轮", "crates/a.rs", "结论");
    assert!(collect_recent_turn_skeletons(&messages).is_empty());
}

#[test]
fn assistant_conclusion_never_enters_the_skeleton() {
    let messages = vec![
        AgentModelMessage::text("user", "先问"),
        AgentModelMessage::text("assistant", "真正的结论"),
        AgentModelMessage::text("assistant", "   "),
        AgentModelMessage::text("user", "再问"),
    ];

    let skeletons = collect_recent_turn_skeletons(&messages);

    assert_eq!(skeletons.len(), 1);
    assert!(
        !skeletons[0].text.contains("真正的结论"),
        "assistant 结论应留在归档：{}",
        skeletons[0].text
    );
    assert!(skeletons[0].text.contains("先问"));
}

#[test]
fn skeleton_is_bounded_and_single_line_per_field() {
    let long_user = format!("需求\n{}", "很长的诉求".repeat(500));
    let long_reply = "冗长结论\n".repeat(800);
    let mut messages = Vec::new();
    messages.extend(turn(&long_user, "crates/a.rs", &long_reply));
    messages.extend(turn(&long_user, "crates/b.rs", &long_reply));
    messages.push(AgentModelMessage::text("user", "当前活动轮"));

    let skeletons = collect_recent_turn_skeletons(&messages);

    let total: usize = skeletons
        .iter()
        .map(|skeleton| skeleton.text.chars().count())
        .sum();
    assert!(
        total <= ROLLOVER_SKELETON_MAX_CHARS,
        "总量 {total} 超出预算"
    );
    for skeleton in &skeletons {
        assert!(
            skeleton
                .text
                .lines()
                .all(|line| line.chars().count() <= 700),
            "单行过长：{}",
            skeleton.text
        );
        assert!(skeleton.text.contains('…'));
    }
}
