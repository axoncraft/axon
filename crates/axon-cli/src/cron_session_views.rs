//! 自动化任务关联会话的批量读模型与 HTTP 列表装配。
//!
//! 数据来源于 `cron.sqlite3` 的任务绑定与运行态 `sessions` / `session_metrics` / `inbox` / `work_items`：
//! 仅读取控制面索引与运行计数，不扫描任何 JSONL 事件流。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axon_domain::{CronJob, CronRunRecord};
use axon_session::WorkspaceResolver;
use serde_json::{Value, json};

use crate::cron_commands::{is_system_job, local_cron_session_key, repository::CronJobRead};
use crate::run_commands::run_thread_children::is_internal_agent_path;

/// 一条自动化会话在运行态数据库中的聚合事实。
#[derive(Debug, Clone, Default)]
pub(crate) struct CronSessionFacts {
    pub(crate) title: Option<String>,
    pub(crate) workspace_id: Option<String>,
    pub(crate) cwd: String,
    pub(crate) last_activity_at_ms: u64,
    pub(crate) turn_count: u64,
    pub(crate) interaction_count: u64,
    pub(crate) session_running: bool,
    pub(crate) subagent_count: u64,
    pub(crate) model: Option<String>,
    pub(crate) model_name: Option<String>,
}

/// `GET /api/v1/crons/sessions` 查询参数。
#[derive(Debug, Clone, Default)]
pub(crate) struct CronSessionListQuery {
    pub(crate) page: usize,
    pub(crate) page_size: usize,
    pub(crate) search: String,
    pub(crate) job_id: Option<String>,
    pub(crate) filter: String,
    pub(crate) include_empty: bool,
}

/// 按会话标识批量读取运行态聚合事实；运行库尚未初始化时返回空表而不是报错。
pub(crate) fn read_cron_session_facts(
    axon_root: &Path,
    session_ids: &[&str],
) -> HashMap<String, CronSessionFacts> {
    if session_ids.is_empty() {
        return HashMap::new();
    }
    let store = crate::workbench_http_adapter::runtime_store(axon_root);
    let Ok(result) = store.with_snapshot_connection(|connection| {
        let placeholders = (1..=session_ids.len())
            .map(|index| format!("(?{index})"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "WITH scoped(session_id) AS (VALUES {placeholders}),
                  runs AS (
                      SELECT i.session_id, COUNT(*) AS running_count
                        FROM work_items AS w
                        JOIN inbox AS i ON i.interaction_id = w.inbox_id
                       WHERE w.status = 'running'
                         AND i.kind = 'user_input'
                         AND i.session_id IN (SELECT session_id FROM scoped)
                       GROUP BY i.session_id
                  )
             SELECT sc.session_id,
                    s.title,
                    s.workspace_id,
                    s.cwd,
                    s.last_activity_at_ms,
                    COALESCE(m.turn_count, 0),
                    (SELECT COUNT(*) FROM inbox AS i
                      WHERE i.session_id = sc.session_id AND i.kind = 'user_input'),
                    COALESCE(r.running_count, 0),
                    s.model,
                    s.model_name
               FROM scoped AS sc
               JOIN sessions AS s ON s.session_id = sc.session_id
               LEFT JOIN session_metrics AS m ON m.session_id = s.session_id
               LEFT JOIN runs AS r ON r.session_id = sc.session_id"
        );
        let mut statement = connection.prepare(&sql)?;
        let mut map: HashMap<String, CronSessionFacts> = statement
            .query_map(rusqlite::params_from_iter(session_ids.iter()), |row| {
                let sid: String = row.get(0)?;
                let title: Option<String> = row.get(1)?;
                let workspace_id: Option<String> = row.get(2)?;
                let cwd: String = row.get(3)?;
                let last_activity_at_ms = u64::try_from(row.get::<_, i64>(4)?).unwrap_or(0);
                let turn_count = u64::try_from(row.get::<_, i64>(5)?).unwrap_or(0);
                let interaction_count = u64::try_from(row.get::<_, i64>(6)?).unwrap_or(0);
                let running_count = u64::try_from(row.get::<_, i64>(7)?).unwrap_or(0);
                let model: Option<String> = row.get(8)?;
                let model_name: Option<String> = row.get(9)?;
                Ok((
                    sid,
                    CronSessionFacts {
                        title: title.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()),
                        workspace_id: workspace_id
                            .map(|v| v.trim().to_owned())
                            .filter(|v| !v.is_empty()),
                        cwd,
                        last_activity_at_ms,
                        turn_count,
                        interaction_count,
                        session_running: running_count > 0,
                        subagent_count: 0,
                        model: model.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()),
                        model_name: model_name
                            .map(|v| v.trim().to_owned())
                            .filter(|v| !v.is_empty()),
                    },
                ))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        if !map.is_empty() {
            let sub_sql = format!(
                "WITH scoped(session_id) AS (VALUES {placeholders})
                 SELECT root_session_id, COALESCE(agent_path, '')
                   FROM sessions
                  WHERE kind = 'subagent'
                    AND root_session_id IN (SELECT session_id FROM scoped)"
            );
            let mut sub_stmt = connection.prepare(&sub_sql)?;
            let sub_rows = sub_stmt
                .query_map(rusqlite::params_from_iter(session_ids.iter()), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
            for item in sub_rows {
                let (root_id, agent_path) = item?;
                if !is_internal_agent_path(&agent_path)
                    && let Some(entry) = map.get_mut(&root_id)
                {
                    entry.subagent_count = entry.subagent_count.saturating_add(1);
                }
            }
        }
        Ok(map)
    }) else {
        return HashMap::new();
    };
    result
}

/// 解析任务对应的工作区坐标；优先采用会话已登记的工作区与目录，避免重复扫描磁盘与 git。
pub(crate) fn resolve_job_workspace(
    axon_root: &Path,
    job: &CronJob,
    facts: Option<&CronSessionFacts>,
    cache: &mut HashMap<PathBuf, String>,
) -> (String, String) {
    if let Some(facts) = facts
        && let Some(workspace_id) = facts.workspace_id.as_ref()
    {
        let path = if !facts.cwd.trim().is_empty() {
            facts.cwd.clone()
        } else {
            job.workdir
                .clone()
                .unwrap_or_else(|| axon_root.to_string_lossy().into_owned())
        };
        return (workspace_id.clone(), path);
    }
    let preferred = job
        .workdir
        .as_deref()
        .map(Path::new)
        .filter(|path| path.is_dir())
        .unwrap_or(axon_root);
    let path_buf = preferred.to_path_buf();
    if let Some(cached) = cache.get(&path_buf) {
        return (cached.clone(), path_buf.to_string_lossy().into_owned());
    }
    let workspace_id = WorkspaceResolver
        .resolve(&path_buf, axon_time::unix_now_ms())
        .map(|record| record.workspace_id.as_str().to_owned())
        .unwrap_or_default();
    cache.insert(path_buf.clone(), workspace_id.clone());
    (workspace_id, path_buf.to_string_lossy().into_owned())
}

struct SessionCandidate {
    job: CronJob,
    latest_run: Option<CronRunRecord>,
    session_id: String,
    facts: CronSessionFacts,
    running: bool,
    last_activity_at_ms: u64,
    display_title: String,
}

/// 组装自动化会话分页列表载荷。
pub(crate) fn build_cron_sessions_payload(
    axon_root: &Path,
    reads: Vec<CronJobRead>,
    query: &CronSessionListQuery,
) -> Result<Value, String> {
    let job_id_filter = query
        .job_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    /*
     * 聚焦某条任务时先收窄待读任务：会话事实按 IN 列表一次批量查，
     * 1 条与全量（含历史任务）的查询规模差一个量级，而结果毫无差别。
     */
    let reads: Vec<CronJobRead> = match job_id_filter {
        Some(target) => reads
            .into_iter()
            .filter(|read| read.job.job_id == target)
            .collect(),
        None => reads,
    };
    let session_ids: Vec<&str> = reads
        .iter()
        .filter_map(|read| read.session_id.as_deref())
        .collect();
    let facts_map = read_cron_session_facts(axon_root, &session_ids);
    // 模型与思考强度一次批量读：逐条调用 cron_agent_config 会为每条会话重载配置。
    let agent_configs = crate::cron_commands::repository::CronRepository::open(axon_root)
        .and_then(|repository| repository.all_agent_configs())
        .unwrap_or_default();
    let search_lower = query.search.trim().to_lowercase();

    let mut pre_status_filtered: Vec<SessionCandidate> = Vec::new();
    for read in reads {
        let Some(session_id) = read.session_id else {
            continue;
        };
        let facts = facts_map.get(&session_id).cloned().unwrap_or_default();
        let running = read.running || facts.session_running;
        let has_activity = facts.interaction_count > 0 || facts.turn_count > 0 || running;
        if !query.include_empty && !has_activity {
            continue;
        }
        let display_title = facts.title.clone().unwrap_or_else(|| read.job.name.clone());
        if !search_lower.is_empty() {
            let hit = display_title.to_lowercase().contains(&search_lower)
                || read.job.name.to_lowercase().contains(&search_lower)
                || read.job.job_id.to_lowercase().contains(&search_lower)
                || session_id.to_lowercase().contains(&search_lower);
            if !hit {
                continue;
            }
        }
        let last_activity_at_ms = facts
            .last_activity_at_ms
            .max(read.job.last_run_at_ms.unwrap_or(0))
            .max(read.latest_run.as_ref().map_or(0, |run| run.finished_at_ms));
        pre_status_filtered.push(SessionCandidate {
            job: read.job,
            latest_run: read.latest_run,
            session_id,
            facts,
            running,
            last_activity_at_ms,
            display_title,
        });
    }

    let running_count = pre_status_filtered
        .iter()
        .filter(|item| item.running)
        .count();

    let filter = query.filter.trim();
    let mut filtered: Vec<SessionCandidate> = pre_status_filtered
        .into_iter()
        .filter(|item| match filter {
            "running" => item.running,
            "attention" => item.latest_run.as_ref().is_some_and(|run| !run.success),
            _ => true,
        })
        .collect();

    filtered.sort_by(|left, right| {
        right
            .running
            .cmp(&left.running)
            .then_with(|| right.last_activity_at_ms.cmp(&left.last_activity_at_ms))
            .then_with(|| left.job.job_id.cmp(&right.job.job_id))
    });

    let total = filtered.len();
    let page = query.page.max(1);
    let page_size = query.page_size.clamp(1, 200);
    let offset = page.saturating_sub(1).saturating_mul(page_size);
    let mut workspace_cache = HashMap::new();

    let items: Vec<Value> = filtered
        .into_iter()
        .skip(offset)
        .take(page_size)
        .map(|item| {
            let (workspace_id, workspace_path) =
                resolve_job_workspace(axon_root, &item.job, Some(&item.facts), &mut workspace_cache);
            let destination = local_cron_session_key(&item.job);
            let fixed = if item.job.no_agent {
                None
            } else {
                agent_configs.get(&item.job.job_id).cloned()
            };
            let model = fixed
                .as_ref()
                .map(|(m, _)| m.clone())
                .or_else(|| item.facts.model_name.clone())
                .or_else(|| item.facts.model.clone());
            let reasoning_effort = fixed.as_ref().map(|(_, effort)| effort.clone());
            let latest_run = item.latest_run.as_ref();
            json!({
                "sessionId": item.session_id,
                "jobId": item.job.job_id,
                "jobName": item.job.name,
                "jobStatus": item.job.status.as_str(),
                "schedule": item.job.schedule,
                "system": is_system_job(&item.job.job_id),
                "noAgent": item.job.no_agent,
                "workspaceId": if workspace_id.is_empty() { Value::Null } else { Value::String(workspace_id) },
                "workspacePath": workspace_path,
                "destination": destination,
                "model": model,
                "reasoningEffort": reasoning_effort,
                "sessionTitle": item.facts.title,
                "title": item.display_title,
                "running": item.running,
                "turnCount": item.facts.turn_count,
                "interactionCount": item.facts.interaction_count,
                "subagentCount": item.facts.subagent_count,
                "lastActivityAtMs": item.last_activity_at_ms,
                "lastRunAtMs": item.job.last_run_at_ms,
                "lastRunDurationMs": latest_run.map(|run| run.finished_at_ms.saturating_sub(run.started_at_ms)),
                "lastRunSuccess": latest_run.map(|run| run.success),
                "lastRunInterrupted": latest_run.map(|run| run.interrupted),
                "lastRunError": latest_run.and_then(|run| run.error_summary.as_ref()),
                "nextRunAtMs": item.job.next_run_at_ms,
            })
        })
        .collect();
    let has_more = offset.saturating_add(items.len()) < total;
    Ok(json!({
        "sessions": items,
        "total": total,
        "runningCount": running_count,
        "page": page,
        "pageSize": page_size,
        "hasMore": has_more,
    }))
}

#[cfg(test)]
#[path = "cron_session_views_tests.rs"]
mod tests;
