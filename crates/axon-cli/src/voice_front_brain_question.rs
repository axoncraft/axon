//! 语音前脑提问查找与口头选项匹配（严格会话隔离 + 多问拒签 + 否定词防护）。

use axon_domain::{UserAnswerItem, UserQuestionItem, UserQuestionRecord, UserQuestionState};
use axon_session::UserQuestionStore;

const TRAILING_PUNCT: [char; 10] = ['。', '！', '？', '.', '!', '?', '，', ',', ';', '；'];
const CLAUSE_SEPS: [char; 10] = ['，', ',', '。', '.', '；', ';', '！', '!', '？', '?'];
const ZH_NEG_CHARS: [char; 7] = ['不', '别', '非', '没', '无', '莫', '勿'];
const ZH_NEG_PHRASES: [&str; 14] = [
    "不要",
    "不想",
    "不能",
    "不用",
    "不选",
    "不是",
    "别再",
    "别选",
    "没有",
    "并不",
    "切勿",
    "不要再",
    "不要选",
    "取消",
];
const EN_NEG_WORDS: [&str; 6] = ["not", "no", "don't", "dont", "never", "cancel"];

pub(super) fn resolve_target_question(
    store: &dyn UserQuestionStore,
    session_id: &str,
    call_id: Option<&str>,
) -> Result<UserQuestionRecord, String> {
    let list = store
        .list_questions_by_session(session_id, None, 20)
        .map_err(|error| format!("读取会话提问列表失败：{error}"))?;
    if let Some(cid) = call_id.map(str::trim).filter(|value| !value.is_empty()) {
        let Some(record) = list.into_iter().find(|record| record.tool_call_id == cid) else {
            return Err("没有找到对应的待确认问题".to_owned());
        };
        if !matches!(
            record.state,
            UserQuestionState::Pending | UserQuestionState::Suspended
        ) {
            return Err("该确认问题已结束，无法重复作答".to_owned());
        }
        return Ok(record);
    }
    list.into_iter()
        .find(|record| {
            matches!(
                record.state,
                UserQuestionState::Pending | UserQuestionState::Suspended
            )
        })
        .ok_or_else(|| "当前没有等待确认的问题".to_owned())
}

pub(super) fn map_spoken_answer_to_items(
    questions: &[UserQuestionItem],
    answer_text: &str,
) -> Result<Vec<UserAnswerItem>, String> {
    if questions.is_empty() {
        return Err("提问记录缺少问题条目".to_owned());
    }
    if questions.len() > 1 {
        return Err(format!(
            "该提问卡片包含 {} 个子问题，请用户在界面卡片中逐项选择确认，暂不支持用单句语音统一作答。",
            questions.len()
        ));
    }
    let question = &questions[0];
    let normalized = normalize_spoken(answer_text);

    if let Some(exact) = question.options.iter().find(|option| {
        let label = normalize_spoken(&option.label);
        !label.is_empty() && label == normalized
    }) {
        return Ok(vec![UserAnswerItem {
            id: question.id.clone(),
            selected: vec![exact.label.clone()],
            custom: None,
        }]);
    }

    let matched: Vec<_> = question
        .options
        .iter()
        .filter(|option| {
            let label = normalize_spoken(&option.label);
            !label.is_empty() && option_matches_non_negated(&normalized, &label)
        })
        .collect();

    if matched.len() == 1 {
        return Ok(vec![UserAnswerItem {
            id: question.id.clone(),
            selected: vec![matched[0].label.clone()],
            custom: Some(answer_text.to_owned()),
        }]);
    }

    Ok(vec![UserAnswerItem {
        id: question.id.clone(),
        selected: Vec::new(),
        custom: Some(answer_text.to_owned()),
    }])
}

fn normalize_spoken(text: &str) -> String {
    text.trim()
        .trim_end_matches(TRAILING_PUNCT)
        .trim()
        .to_ascii_lowercase()
}

fn option_matches_non_negated(text: &str, label: &str) -> bool {
    let mut has_positive = false;
    for (idx, _) in text.match_indices(label) {
        let before = &text[..idx];
        let after = &text[idx + label.len()..];
        if label
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
            && before
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_alphanumeric())
        {
            continue;
        }
        if label
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
            && after
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphanumeric())
        {
            continue;
        }
        let clause_before = before
            .rsplit(CLAUSE_SEPS)
            .next()
            .unwrap_or(before)
            .trim_end();
        if has_negation_prefix(clause_before) {
            return false;
        }
        has_positive = true;
    }
    has_positive
}

fn has_negation_prefix(clause_before: &str) -> bool {
    if clause_before.is_empty() {
        return false;
    }
    if clause_before.ends_with(ZH_NEG_CHARS)
        || ZH_NEG_PHRASES
            .iter()
            .any(|phrase| clause_before.ends_with(phrase))
    {
        return true;
    }
    EN_NEG_WORDS.iter().any(|word| {
        clause_before.strip_suffix(word).is_some_and(|prefix| {
            prefix
                .chars()
                .next_back()
                .is_none_or(|ch| !ch.is_ascii_alphanumeric())
        })
    })
}
