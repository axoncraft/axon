use axon_daemon::{GatewayHttpResponse, GatewayHttpRouteHandler};
use axon_domain::{CronJob, CronJobInput, CronJobStatus, CronJobUpdate, CronRunRecord};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;

#[path = "cron_session_views.rs"]
mod cron_session_views;

use crate::cron_commands::{
    MEMORY_CONSOLIDATION_CRON_JOB_ID, SESSION_CLEANUP_CRON_JOB_ID, execute_and_persist,
    is_system_job, load_cron_adapter, local_cron_session_key, parse_wake,
    repository::CronRepository,
    schedule::{parse_schedule, require_next_run},
    wake_text,
};
use crate::usage_statistics::USAGE_ROLLUP_CRON_JOB_ID;

const CRON_PATH: &str = "/api/v1/crons";
const DEFAULT_HISTORY_LIMIT: usize = 50;
const MAX_HISTORY_LIMIT: usize = 200;
const MAX_LIST_LIMIT: usize = 500;
const DEFAULT_LIST_LIMIT: usize = 20;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CronCreateRequest {
    name: String,
    schedule: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    skills: Vec<String>,
    /// 唤醒目标：`session:<channel>:<destination>[:<workspace>]`；省略时不投递。
    wake: Option<String>,
    workdir: Option<String>,
    #[serde(default)]
    no_agent: bool,
    script: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CronUpdateRequest {
    name: Option<String>,
    schedule: Option<String>,
    prompt: Option<String>,
    skills: Option<Vec<String>>,
    /// 新的唤醒目标。
    wake: Option<String>,
    /// 是否替换唤醒目标；传 `wake` 时自动视为替换。
    #[serde(default)]
    replace_wake: bool,
    workdir: Option<String>,
    #[serde(default)]
    replace_workdir: bool,
    no_agent: Option<bool>,
    script: Option<String>,
    #[serde(default)]
    replace_script: bool,
}

pub struct CronHttpAdapter {
    axon_root: PathBuf,
    config_path: PathBuf,
}

impl CronHttpAdapter {
    pub fn new(axon_root: impl Into<PathBuf>, config_path: impl Into<PathBuf>) -> Self {
        Self {
            axon_root: axon_root.into(),
            config_path: config_path.into(),
        }
    }

    fn repository(&self) -> Result<CronRepository, String> {
        CronRepository::open(&self.axon_root)
    }

    fn response(result: Result<serde_json::Value, CronHttpError>) -> GatewayHttpResponse {
        match result {
            Ok(payload) => GatewayHttpResponse::json(200, &payload),
            Err(error) => GatewayHttpResponse::json(
                error.status(),
                &serde_json::json!({ "error": error.message() }),
            ),
        }
    }

    fn list(&self, query: Option<&str>) -> Result<serde_json::Value, CronHttpError> {
        let page_size = query_value(query, "pageSize")
            .or_else(|| query_value(query, "limit"))
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(DEFAULT_LIST_LIMIT)
            .clamp(1, MAX_LIST_LIMIT);
        let page = query_value(query, "page")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(1)
            .max(1);
        let offset = page.saturating_sub(1).saturating_mul(page_size);
        let status = query_value(query, "status").unwrap_or_default();
        if !matches!(status.as_str(), "" | "active" | "paused" | "completed") {
            return Err(CronHttpError::bad_request("任务状态筛选无效"));
        }
        let search = query_value(query, "search").unwrap_or_default();
        let repository = self.repository()?;
        let (jobs, total) = repository
            .jobs_page(&status, search.trim(), page_size, offset)
            .map_err(CronHttpError::internal)?;
        let session_ids: Vec<&str> = jobs
            .iter()
            .filter_map(|read| read.session_id.as_deref())
            .collect();
        let facts_map = cron_session_views::read_cron_session_facts(&self.axon_root, &session_ids);
        /*
         * 模型配置一次批量读：逐条调用 cron_agent_config 会为每条任务重载配置并
         * 打开一次连接，20 条任务就是 20 次。未固化的任务用配置默认值补位，
         * 但不在列表请求里写库：固化发生在首次真正执行时。
         */
        let mut agent_configs = repository.all_agent_configs().unwrap_or_default();
        let default_fixed = if jobs
            .iter()
            .any(|read| !read.job.no_agent && !agent_configs.contains_key(&read.job.job_id))
        {
            crate::cron_commands::default_agent_config(&self.config_path)
        } else {
            None
        };
        let mut workspace_cache = HashMap::new();
        let jobs = jobs
            .into_iter()
            .map(|read| {
                let fixed = if read.job.no_agent {
                    None
                } else {
                    agent_configs
                        .remove(&read.job.job_id)
                        .or_else(|| default_fixed.clone())
                };
                let facts = read
                    .session_id
                    .as_deref()
                    .and_then(|sid| facts_map.get(sid));
                self.render_job(
                    read.job,
                    read.latest_run,
                    read.running,
                    read.session_id.clone(),
                    facts,
                    &mut workspace_cache,
                    fixed,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(serde_json::json!({
            "jobs": jobs, "total": total, "page": page, "pageSize": page_size,
            "hasMore": offset.saturating_add(jobs.len()) < total,
        }))
    }

    fn get(&self, job_id: &str) -> Result<serde_json::Value, CronHttpError> {
        let job = self
            .repository()?
            .find_job(job_id)
            .map_err(CronHttpError::internal)?
            .ok_or_else(|| CronHttpError::not_found("未找到 Cron 任务"))?;
        self.job_payload(job)
    }

    fn job_payload(&self, job: CronJob) -> Result<serde_json::Value, CronHttpError> {
        let latest_run = self
            .repository()?
            .latest_run_for_job(&job.job_id)
            .map_err(CronHttpError::internal)?;
        let running = self
            .repository()?
            .is_running(&job.job_id, axon_time::unix_now_ms())?;
        let session_id = crate::cron_commands::find_cron_session(&self.axon_root, &job.job_id)
            .ok()
            .flatten()
            .map(|id| id.as_str().to_owned());
        let facts_map = match session_id.as_deref() {
            Some(sid) => cron_session_views::read_cron_session_facts(&self.axon_root, &[sid]),
            None => HashMap::new(),
        };
        let facts = session_id.as_deref().and_then(|sid| facts_map.get(sid));
        let mut workspace_cache = HashMap::new();
        // 详情页沿用首次使用即固化的语义：列表只读现值，这里才落固定组合。
        let destination = local_cron_session_key(&job);
        let fixed = if job.no_agent {
            None
        } else {
            crate::cron_commands::cron_agent_config(&self.config_path, &destination)?
        };
        self.render_job(
            job,
            latest_run,
            running,
            session_id.clone(),
            facts,
            &mut workspace_cache,
            fixed,
        )
    }

    fn render_job(
        &self,
        job: CronJob,
        latest_run: Option<CronRunRecord>,
        running: bool,
        session_id: Option<String>,
        facts: Option<&cron_session_views::CronSessionFacts>,
        workspace_cache: &mut HashMap<PathBuf, String>,
        fixed: Option<(String, String)>,
    ) -> Result<serde_json::Value, CronHttpError> {
        let system = is_system_job(&job.job_id);
        let (workspace_id, workspace_path) = cron_session_views::resolve_job_workspace(
            &self.axon_root,
            &job,
            facts,
            workspace_cache,
        );
        let destination = local_cron_session_key(&job);
        let mut payload =
            serde_json::to_value(&job).map_err(|e| CronHttpError::internal(e.to_string()))?;
        if let Some(object) = payload.as_object_mut() {
            // 对外契约与 `--wake` 同款字符串；domain 的序列化形态是带标签对象，
            // 直接透出会让前端与 CLI 拿到两种形状。
            object.insert(
                "wake".to_owned(),
                match job.wake.as_ref() {
                    Some(wake) => serde_json::Value::String(wake_text(wake)),
                    None => serde_json::Value::Null,
                },
            );
            object.insert("system".to_owned(), serde_json::Value::Bool(system));
            object.insert(
                "sessionId".to_owned(),
                session_id.map_or(serde_json::Value::Null, serde_json::Value::String),
            );
            object.insert(
                "workspaceId".to_owned(),
                if workspace_id.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::Value::String(workspace_id)
                },
            );
            object.insert(
                "workspacePath".to_owned(),
                serde_json::json!(workspace_path),
            );
            object.insert("destination".to_owned(), serde_json::json!(destination));
            let effective_running = running || facts.is_some_and(|f| f.session_running);
            object.insert("running".to_owned(), serde_json::json!(effective_running));
            object.insert(
                "sessionTitle".to_owned(),
                facts
                    .and_then(|f| f.title.as_ref())
                    .map_or(serde_json::Value::Null, |v| {
                        serde_json::Value::String(v.clone())
                    }),
            );
            object.insert(
                "sessionTurnCount".to_owned(),
                serde_json::json!(facts.map_or(0, |f| f.turn_count)),
            );
            object.insert(
                "sessionInteractionCount".to_owned(),
                serde_json::json!(facts.map_or(0, |f| f.interaction_count)),
            );
            object.insert(
                "sessionSubagentCount".to_owned(),
                serde_json::json!(facts.map_or(0, |f| f.subagent_count)),
            );
            object.insert(
                "sessionLastActivityAtMs".to_owned(),
                facts
                    .map(|f| f.last_activity_at_ms)
                    .filter(|ms| *ms > 0)
                    .map_or(serde_json::Value::Null, |ms| serde_json::json!(ms)),
            );
            object.insert(
                "model".to_owned(),
                serde_json::json!(fixed.as_ref().map(|(model, _)| model)),
            );
            object.insert(
                "reasoningEffort".to_owned(),
                serde_json::json!(fixed.as_ref().map(|(_, effort)| effort)),
            );
            object.insert("canDelete".to_owned(), serde_json::Value::Bool(!system));
            object.insert(
                "lastRunSuccess".to_owned(),
                latest_run
                    .as_ref()
                    .map(|run| serde_json::Value::Bool(run.success))
                    .unwrap_or(serde_json::Value::Null),
            );
            object.insert(
                "lastRunInterrupted".to_owned(),
                latest_run
                    .as_ref()
                    .map(|run| serde_json::Value::Bool(run.interrupted))
                    .unwrap_or(serde_json::Value::Null),
            );
            object.insert(
                "lastRunDurationMs".to_owned(),
                latest_run
                    .as_ref()
                    .map(|run| {
                        serde_json::json!(run.finished_at_ms.saturating_sub(run.started_at_ms))
                    })
                    .unwrap_or(serde_json::Value::Null),
            );
            object.insert(
                "lastRunError".to_owned(),
                latest_run
                    .and_then(|run| run.error_summary)
                    .map_or(serde_json::Value::Null, serde_json::Value::String),
            );
        }
        Ok(payload)
    }

    fn create(&self, body: &[u8]) -> Result<serde_json::Value, CronHttpError> {
        let request: CronCreateRequest = serde_json::from_slice(body)
            .map_err(|e| CronHttpError::bad_request(format!("解析 Cron 创建请求失败：{e}")))?;
        let now = axon_time::unix_now_ms();
        let schedule = parse_schedule(&request.schedule).map_err(CronHttpError::bad_request)?;
        let job_id = format!(
            "axon.user.{}",
            axon_crypto::sha256_hex_prefix(format!("{}:{now}", request.name.trim()).as_bytes(), 20)
        );
        let wake = request
            .wake
            .as_deref()
            .map(parse_wake)
            .transpose()
            .map_err(CronHttpError::bad_request)?;
        let job = CronJob::new(
            CronJobInput {
                job_id,
                name: request.name,
                schedule: request.schedule,
                prompt: request.prompt,
                skills: request.skills,
                wake,
                workdir: request.workdir,
                no_agent: request.no_agent,
                script: request.script,
            },
            now,
            Some(require_next_run(&schedule, now).map_err(CronHttpError::bad_request)?),
        )
        .map_err(|e| CronHttpError::bad_request(e.to_string()))?;
        // 创建即绑定会话：与 CLI 共用同一处逻辑，任务一存在就有自己那条 cron 会话。
        // 必须先保存任务行再写 session_id 列，否则行不存在时写入会直接报错。
        self.repository()?
            .save_job(&job)
            .map_err(CronHttpError::internal)?;
        crate::cron_commands::bind_new_job_session(&self.config_path, &self.axon_root, &job, now)
            .map_err(CronHttpError::internal)?;
        self.job_payload(job)
    }

    fn update(&self, job_id: &str, body: &[u8]) -> Result<serde_json::Value, CronHttpError> {
        if is_system_job(job_id) {
            return Err(CronHttpError::conflict("系统 Cron 只能由 Axon 管理"));
        }
        let request: CronUpdateRequest = serde_json::from_slice(body)
            .map_err(|e| CronHttpError::bad_request(format!("解析 Cron 更新请求失败：{e}")))?;
        let repository = self.repository()?;
        let current = repository
            .find_job(job_id)
            .map_err(CronHttpError::internal)?
            .ok_or_else(|| CronHttpError::not_found("未找到 Cron 任务"))?;
        let schedule_text = request.schedule.as_deref().unwrap_or(&current.schedule);
        let schedule = parse_schedule(schedule_text).map_err(CronHttpError::bad_request)?;
        let has_schedule = request.schedule.is_some();
        let wake = request
            .wake
            .as_deref()
            .map(parse_wake)
            .transpose()
            .map_err(CronHttpError::bad_request)?;
        let update = CronJobUpdate {
            name: request.name,
            schedule: request.schedule,
            prompt: request.prompt,
            skills: request.skills,
            wake,
            replace_wake: request.replace_wake || request.wake.is_some(),
            workdir: request.workdir,
            replace_workdir: request.replace_workdir,
            no_agent: request.no_agent,
            script: request.script,
            replace_script: request.replace_script,
        };
        let now = axon_time::unix_now_ms();
        let next_run_at_ms = if has_schedule {
            Some(require_next_run(&schedule, now).map_err(CronHttpError::bad_request)?)
        } else {
            current.next_run_at_ms
        };
        let updated = current
            .with_update(update, now, next_run_at_ms)
            .map_err(|e| CronHttpError::bad_request(e.to_string()))?;
        repository
            .save_job(&updated)
            .map_err(CronHttpError::internal)?;
        self.job_payload(updated)
    }

    fn set_status(
        &self,
        job_id: &str,
        status: CronJobStatus,
    ) -> Result<serde_json::Value, CronHttpError> {
        let repository = self.repository()?;
        let current = repository
            .find_job(job_id)
            .map_err(CronHttpError::internal)?
            .ok_or_else(|| CronHttpError::not_found("未找到 Cron 任务"))?;
        let updated = current.with_status(status, axon_time::unix_now_ms());
        repository
            .save_job(&updated)
            .map_err(CronHttpError::internal)?;
        self.job_payload(updated)
    }

    fn remove(&self, job_id: &str) -> Result<serde_json::Value, CronHttpError> {
        if is_system_job(job_id) {
            return Err(CronHttpError::conflict("系统 Cron 无法删除"));
        }
        self.set_status(job_id, CronJobStatus::Removed)
    }

    fn runs(&self, job_id: &str, query: Option<&str>) -> Result<serde_json::Value, CronHttpError> {
        let page_size = query_value(query, "pageSize")
            .or_else(|| query_value(query, "limit"))
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_HISTORY_LIMIT)
            .clamp(1, MAX_HISTORY_LIMIT);
        let page = query_value(query, "page")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(1)
            .max(1);
        let offset = page.saturating_sub(1).saturating_mul(page_size);
        let repository = self.repository()?;
        if repository
            .find_job_any_status(job_id)
            .map_err(CronHttpError::internal)?
            .is_none()
        {
            return Err(CronHttpError::not_found("未找到 Cron 任务"));
        }
        let (runs, total) = repository
            .runs_page(job_id, page_size, offset)
            .map_err(CronHttpError::internal)?;
        Ok(serde_json::json!({
            "jobId": job_id,
            "runs": runs,
            "total": total,
            "page": page,
            "pageSize": page_size,
            "hasMore": offset.saturating_add(runs.len()) < total,
        }))
    }

    fn run_now(&self, job_id: &str) -> Result<serde_json::Value, CronHttpError> {
        let repository = self.repository()?;
        let adapter =
            load_cron_adapter(Some(&self.config_path)).map_err(CronHttpError::internal)?;
        let claim = repository
            .claim_manual(job_id, axon_time::unix_now_ms())
            .map_err(CronHttpError::conflict)?;
        let job = self.job_payload(claim.job.clone())?;
        std::thread::spawn(move || {
            if let Err(error) = execute_and_persist(&adapter, &repository, &claim, false) {
                axon_logger::error(&format!("手动 Cron 执行收尾失败：{error}"));
            }
        });
        Ok(serde_json::json!({ "accepted": true, "job": job }))
    }

    fn config(&self) -> Result<serde_json::Value, CronHttpError> {
        Ok(serde_json::json!({
            "axonRoot": self.axon_root,
            "configPath": self.config_path,
            "storePath": self.repository()?.path(),
            "systemJobIds": [
                MEMORY_CONSOLIDATION_CRON_JOB_ID,
                SESSION_CLEANUP_CRON_JOB_ID,
                USAGE_ROLLUP_CRON_JOB_ID,
            ],
        }))
    }

    fn sessions(&self, query: Option<&str>) -> Result<serde_json::Value, CronHttpError> {
        let page_size = query_value(query, "pageSize")
            .or_else(|| query_value(query, "limit"))
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(DEFAULT_LIST_LIMIT)
            .clamp(1, MAX_HISTORY_LIMIT);
        let page = query_value(query, "page")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(1)
            .max(1);
        let filter = query_value(query, "filter").unwrap_or_default();
        if !matches!(filter.as_str(), "" | "all" | "running" | "attention") {
            return Err(CronHttpError::bad_request("会话状态筛选无效"));
        }
        let include_empty = query_value(query, "includeEmpty")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let reads = self
            .repository()?
            .jobs_with_sessions()
            .map_err(CronHttpError::internal)?;
        cron_session_views::build_cron_sessions_payload(
            &self.axon_root,
            reads,
            &cron_session_views::CronSessionListQuery {
                page,
                page_size,
                search: query_value(query, "search").unwrap_or_default(),
                job_id: query_value(query, "jobId"),
                filter,
                include_empty,
            },
        )
        .map_err(CronHttpError::internal)
    }
}

impl GatewayHttpRouteHandler for CronHttpAdapter {
    fn handle_request(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        body: &[u8],
    ) -> Option<GatewayHttpResponse> {
        let suffix = path.strip_prefix(CRON_PATH)?;
        let parts = suffix
            .trim_matches('/')
            .split('/')
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>();
        let result = match (method, parts.as_slice()) {
            ("GET", []) => self.list(query),
            ("GET", ["config"]) => self.config(),
            ("GET", ["sessions"]) => self.sessions(query),
            ("POST", []) => self.create(body),
            ("GET", [id]) => self.get(id),
            ("POST", [id]) => self.update(id, body),
            ("DELETE", [id]) => self.remove(id),
            ("GET", [id, "runs"]) => self.runs(id, query),
            ("POST", [id, "pause"]) => self.set_status(id, CronJobStatus::Paused),
            ("POST", [id, "resume"]) => self.set_status(id, CronJobStatus::Active),
            ("POST", [id, "run"]) => self.run_now(id),
            _ => return None,
        };
        if method == "POST" && matches!(parts.as_slice(), [_, "run"]) {
            return Some(match result {
                Ok(payload) => GatewayHttpResponse::json(202, &payload),
                Err(error) => Self::response(Err(error)),
            });
        }
        Some(Self::response(result))
    }
}

fn query_value(query: Option<&str>, key: &str) -> Option<String> {
    url::form_urlencoded::parse(query?.as_bytes())
        .find_map(|(name, value)| (name == key).then(|| value.into_owned()))
}

#[derive(Debug)]
struct CronHttpError {
    status: u16,
    message: String,
}
impl CronHttpError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            message: message.into(),
        }
    }
    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: 404,
            message: message.into(),
        }
    }
    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: 409,
            message: message.into(),
        }
    }
    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: 500,
            message: message.into(),
        }
    }
    fn status(&self) -> u16 {
        self.status
    }
    fn message(&self) -> &str {
        &self.message
    }
}
impl From<String> for CronHttpError {
    fn from(message: String) -> Self {
        Self::internal(message)
    }
}
