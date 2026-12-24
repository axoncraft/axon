//! 会话态前台线索与承诺的 JSON 文件存储与纯函数规则（从长期记忆库剥离，避免跨会话污染）。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// 承诺处于待办状态。
pub(crate) const COMMITMENT_STATUS_OPEN: &str = "open";
/// 承诺已关闭。
pub(crate) const COMMITMENT_STATUS_DONE: &str = "done";
/// 线索处于前台活跃状态。
pub(crate) const THREAD_STATUS_OPEN: &str = "open";
/// 承诺段最多条目数。
pub(crate) const P2_MAX_COMMITMENTS: usize = 5;
/// 线索与承诺默认开启。
pub(crate) const THREADS_ENABLED_DEFAULT: bool = true;

const THREAD_TOPIC_MAX_CHARS: usize = 40;
const P2_THREAD_MAX_BYTES: usize = 320;
const P2_COMMITMENT_MAX_BYTES: usize = 800;
const CLOSURE_MAX_CHARS: usize = 20;
const ONE_OFF_MAX_CHARS: usize = 20;

const ANAPHORA_MARKERS: [&str; 10] = [
    "这个",
    "那个",
    "它",
    "继续",
    "接着",
    "上面",
    "刚才",
    "然后呢",
    "再来",
    "同上",
];
const ANCHOR_MARKERS: [&str; 10] = [
    "上周",
    "昨天",
    "前天",
    "大前天",
    "本月",
    "上月",
    "第",
    "版",
    "方案",
    "文档",
];
const ONE_OFF_MARKERS: [&str; 12] = [
    "天气",
    "气温",
    "汇率",
    "几点",
    "当前时间",
    "你好",
    "您好",
    "谢谢",
    "在吗",
    "早安",
    "晚安",
    "再见",
];
const COMMITMENT_OPEN_MARKERS_ZH: [&str; 8] = [
    "我明天提醒你",
    "提醒我",
    "回头给你",
    "我记下了",
    "我稍后",
    "明天提醒",
    "记得提醒",
    "我记一下",
];
const COMMITMENT_OPEN_MARKERS_EN: [&str; 3] = ["remind me", "i will remind", "i'll remind"];
const COMMITMENT_CLOSE_MARKERS: [&str; 11] = [
    "搞定",
    "好了",
    "不用了",
    "交了",
    "交完了",
    "完成了",
    "已经完成",
    "done",
    "finished",
    "never mind",
    "算了",
];

/// 一条承诺记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemoryCommitment {
    pub commitment_id: String,
    pub thread_id: Option<String>,
    pub namespace_ref: String,
    pub user_ref: String,
    pub text: String,
    pub status: String,
    pub channel: String,
    pub created_at_ms: i64,
    pub closed_at_ms: Option<i64>,
}

/// 一条前台线索记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemoryThread {
    pub thread_id: String,
    pub namespace_ref: String,
    pub user_ref: String,
    pub session_ref: String,
    pub topic: String,
    pub signature: String,
    pub label: String,
    pub summary: String,
    pub status: String,
    pub hit_count: i64,
    pub last_event_at_ms: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionThreadFile {
    pub thread: Option<MemoryThread>,
    #[serde(default)]
    pub commitments: Vec<MemoryCommitment>,
}

/// 线索与承诺的归属范围。
#[derive(Debug, Clone, Copy)]
pub(crate) struct ThreadScope<'a> {
    pub namespace_ref: &'a str,
    pub user_ref: &'a str,
    pub session_ref: &'a str,
}

fn session_file_path(axon_root: &Path, scope: &ThreadScope<'_>) -> PathBuf {
    let key = format!(
        "{}|{}|{}",
        scope.namespace_ref, scope.user_ref, scope.session_ref
    );
    let digest = hex::encode(Sha256::digest(key.as_bytes()));
    axon_root
        .join("data")
        .join("session-threads")
        .join(format!("{}.json", &digest[..16]))
}

pub(crate) fn load_session_state(axon_root: &Path, scope: &ThreadScope<'_>) -> SessionThreadFile {
    let path = session_file_path(axon_root, scope);
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_session_state(
    axon_root: &Path,
    scope: &ThreadScope<'_>,
    state: &SessionThreadFile,
) -> Result<(), String> {
    let path = session_file_path(axon_root, scope);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建 session-threads 目录失败: {e}"))?;
    }
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    let text = serde_json::to_string(state).map_err(|e| format!("序列化线索失败: {e}"))?;
    fs::write(&tmp, text).map_err(|e| format!("写入临时线索文件失败: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("替换线索文件失败: {e}"))
}

/// 测试夹具：直接写入会话态文件（仅测试使用）。
#[cfg(test)]
pub(crate) fn seed_session_thread(
    axon_root: &Path,
    scope: &ThreadScope<'_>,
    thread: MemoryThread,
    commitment: MemoryCommitment,
) {
    let mut state = SessionThreadFile {
        thread: Some(thread),
        commitments: vec![commitment],
    };
    state.commitments.truncate(16);
    save_session_state(axon_root, scope, &state).expect("写入测试会话线索");
}

fn is_anaphora(text: &str) -> bool {
    let t = text.trim();
    if !ANAPHORA_MARKERS.iter().any(|m| t.contains(m)) {
        return false;
    }
    !ANCHOR_MARKERS.iter().any(|m| t.contains(m))
}

fn is_one_off_leaf(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.chars().count() > ONE_OFF_MAX_CHARS {
        return false;
    }
    ONE_OFF_MARKERS.iter().any(|m| t.contains(m))
}

fn detects_commitment(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    !t.is_empty()
        && (COMMITMENT_OPEN_MARKERS_ZH.iter().any(|m| t.contains(m))
            || COMMITMENT_OPEN_MARKERS_EN.iter().any(|m| t.contains(m)))
}

fn detects_closure(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > CLOSURE_MAX_CHARS {
        return false;
    }
    let lowered = trimmed.to_lowercase();
    COMMITMENT_CLOSE_MARKERS.iter().any(|m| lowered.contains(m))
}

fn topic_of(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(THREAD_TOPIC_MAX_CHARS)
        .collect()
}

/// 维护一轮会话线索与承诺；返回新写入的承诺 ID。
pub(crate) fn maintain_session_thread(
    axon_root: &Path,
    scope: &ThreadScope<'_>,
    prompt: &str,
    now_ms: i64,
) -> Option<String> {
    let mut state = load_session_state(axon_root, scope);
    if !is_one_off_leaf(prompt) {
        if let Some(current) = state.thread.as_mut() {
            if !is_anaphora(prompt) {
                let topic = topic_of(prompt);
                if current.topic.trim() != topic.trim() {
                    current.topic = topic;
                    current.label.clear();
                    current.summary.clear();
                    current.hit_count = 1;
                } else {
                    current.hit_count = current.hit_count.saturating_add(1);
                }
            } else {
                current.hit_count = current.hit_count.saturating_add(1);
            }
            current.last_event_at_ms = now_ms;
            current.updated_at_ms = now_ms;
            current.status = THREAD_STATUS_OPEN.to_owned();
        } else if !is_anaphora(prompt) {
            let signature = format!(
                "{}|{}|{}|{}",
                scope.namespace_ref,
                scope.user_ref,
                scope.session_ref,
                prompt.split_whitespace().collect::<Vec<_>>().join(" ")
            );
            let thread_digest = hex::encode(Sha256::digest(signature.as_bytes()));
            state.thread = Some(MemoryThread {
                thread_id: format!("thread-{}", &thread_digest[..16]),
                namespace_ref: scope.namespace_ref.to_owned(),
                user_ref: scope.user_ref.to_owned(),
                session_ref: scope.session_ref.to_owned(),
                topic: topic_of(prompt),
                signature,
                label: String::new(),
                summary: String::new(),
                status: THREAD_STATUS_OPEN.to_owned(),
                hit_count: 1,
                last_event_at_ms: now_ms,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            });
        }
    }

    let thread_id = state.thread.as_ref().map(|t| t.thread_id.clone());
    if detects_closure(prompt) {
        for commitment in &mut state.commitments {
            if commitment.status == COMMITMENT_STATUS_OPEN {
                commitment.status = COMMITMENT_STATUS_DONE.to_owned();
                commitment.closed_at_ms = Some(now_ms);
            }
        }
    }

    let mut new_commitment_id = None;
    if detects_commitment(prompt) {
        // 同一前台线索只保留一条 open 承诺（单例语义：新承诺替换旧 open 文本）。
        for existing in &mut state.commitments {
            if existing.status == COMMITMENT_STATUS_OPEN {
                existing.status = COMMITMENT_STATUS_DONE.to_owned();
                existing.closed_at_ms = Some(now_ms);
            }
        }
        let digest = hex::encode(Sha256::digest(
            format!(
                "{}|{}|{}|{}",
                scope.namespace_ref, scope.user_ref, now_ms, prompt
            )
            .as_bytes(),
        ));
        let cid = format!("commitment-{}", &digest[..16]);
        state.commitments.retain(|c| c.commitment_id != cid);
        state.commitments.push(MemoryCommitment {
            commitment_id: cid.clone(),
            thread_id,
            namespace_ref: scope.namespace_ref.to_owned(),
            user_ref: scope.user_ref.to_owned(),
            text: prompt.trim().to_owned(),
            status: COMMITMENT_STATUS_OPEN.to_owned(),
            channel: "cli_run".to_owned(),
            created_at_ms: now_ms,
            closed_at_ms: None,
        });
        new_commitment_id = Some(cid);
    }

    save_session_state(axon_root, scope, &state).ok()?;
    new_commitment_id
}

/// 只读渲染会话线索与未闭合承诺；无内容返回 None，重复调用逐字节一致。
pub(crate) fn render_session_thread(
    axon_root: &Path,
    scope: &ThreadScope<'_>,
    tz_offset_min: i32,
) -> Option<String> {
    let state = load_session_state(axon_root, scope);
    let mut sections = Vec::new();
    if let Some(thread) = state
        .thread
        .as_ref()
        .filter(|t| t.status == THREAD_STATUS_OPEN)
    {
        let label = if thread.label.trim().is_empty() {
            thread.topic.trim()
        } else {
            thread.label.trim()
        };
        if !label.is_empty() {
            sections.push(truncate_bytes(
                format!("## 当前线索\n{label}"),
                P2_THREAD_MAX_BYTES,
            ));
        }
    }
    let mut open: Vec<&MemoryCommitment> = state
        .commitments
        .iter()
        .filter(|c| c.status == COMMITMENT_STATUS_OPEN)
        .collect();
    if !open.is_empty() {
        open.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| a.commitment_id.cmp(&b.commitment_id))
        });
        let mut block = String::from("## 未完成承诺");
        for c in open.into_iter().take(P2_MAX_COMMITMENTS) {
            let text = c.text.trim();
            if text.is_empty() {
                continue;
            }
            block.push_str(&format!(
                "\n- {text}（{}）",
                format_local_minute(c.created_at_ms, tz_offset_min)
            ));
        }
        if block.lines().count() > 1 {
            sections.push(truncate_bytes(block, P2_COMMITMENT_MAX_BYTES));
        }
    }
    let joined = sections.join("\n");
    let trimmed = joined.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn format_local_minute(ms: i64, tz_offset_min: i32) -> String {
    const MS_PER_DAY: i64 = 86_400_000;
    const MS_PER_MINUTE: i64 = 60_000;
    const MS_PER_HOUR: i64 = 3_600_000;
    let local_ms = ms.saturating_add(i64::from(tz_offset_min) * MS_PER_MINUTE);
    let day = local_ms.div_euclid(MS_PER_DAY);
    let remainder = local_ms.rem_euclid(MS_PER_DAY);
    let (year, month, date) = civil_from_days(day);
    let hour = remainder / MS_PER_HOUR;
    let minute = (remainder % MS_PER_HOUR) / MS_PER_MINUTE;
    format!("{year:04}-{month:02}-{date:02} {hour:02}:{minute:02}")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let date = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    let year = year + i64::from(month <= 2);
    (year, month as u32, date as u32)
}

fn truncate_bytes(text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let mut boundary = max_bytes;
    while boundary > 0 && !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    text[..boundary].trim_end().to_owned()
}
