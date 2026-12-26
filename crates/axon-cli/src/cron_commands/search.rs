//! Cron 任务关键词模糊匹配：`cron list --search` 与 `cron inspect <关键词>` 共用同一口径。

use axon_domain::CronJob;

use super::report::wake_text;

/// 关键词是否命中任务。
///
/// 口径：不区分大小写；关键词按空白拆成多个词，每个词都必须命中以下任意字段：
/// job_id、名称、计划表达式、prompt、Skill 名称、workdir、脚本正文与唤醒目标。
pub(super) fn matches_job(job: &CronJob, query: &str) -> bool {
    let tokens: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if tokens.is_empty() {
        return true;
    }
    let haystack = searchable_text(job);
    tokens.iter().all(|token| haystack.contains(token))
}

fn searchable_text(job: &CronJob) -> String {
    let wake = job.wake.as_ref().map(wake_text).unwrap_or_default();
    let mut text = String::new();
    for field in [
        job.job_id.as_str(),
        job.name.as_str(),
        job.schedule.as_str(),
        job.prompt.as_str(),
        wake.as_str(),
        job.workdir.as_deref().unwrap_or_default(),
        job.script.as_deref().unwrap_or_default(),
    ] {
        text.push_str(field);
        text.push('\n');
    }
    for skill in &job.skills {
        text.push_str(skill);
        text.push('\n');
    }
    text.to_lowercase()
}
