//! Cron 会话首次使用时固化模型与思考强度，后续交互复用同一配置。
use rusqlite::{OptionalExtension as _, params};
use std::path::Path;

use super::{CRON_AGENT_DESTINATION_PREFIX, repository::CronRepository};

pub(crate) fn cron_agent_config(
    config_path: &Path,
    destination: &str,
) -> Result<Option<(String, String)>, String> {
    let Some(job_id) = destination.strip_prefix(CRON_AGENT_DESTINATION_PREFIX) else {
        return Ok(None);
    };
    let adapter = crate::cron_commands::load_cron_adapter(Some(config_path))?;
    let repository = CronRepository::open(super::CronExecutionAdapter::axon_root(&adapter))?;
    if repository.find_job_any_status(job_id)?.is_none() {
        return Ok(None);
    }
    if let Some(fixed) = repository.read_agent_config(job_id)? {
        return Ok(Some(fixed));
    }
    let config = axon_config::ConfigLoader::load_from_path(config_path)
        .map_err(|error| format!("{error:?}"))?;
    repository
        .agent_config(
            job_id,
            &config.config.agent.default_model,
            &config.config.agent.reasoning_effort,
        )
        .map(Some)
}

/// 配置里的默认模型与思考强度：只读一次配置，不写任何固化记录。
///
/// 列表类投影只需要「这一轮会用哪个组合」的现值；固化发生在首次真正执行时，
/// 由 [`cron_agent_config`] 负责。把两者拆开，列表请求就不会产生写副作用。
pub(crate) fn default_agent_config(config_path: &Path) -> Option<(String, String)> {
    let config = axon_config::ConfigLoader::load_from_path(config_path).ok()?;
    Some((
        config.config.agent.default_model.clone(),
        config.config.agent.reasoning_effort.clone(),
    ))
}

impl CronRepository {
    /// 一次读出所有任务已固化的模型与思考强度；供列表类投影批量填充。
    pub(crate) fn all_agent_configs(
        &self,
    ) -> Result<std::collections::HashMap<String, (String, String)>, String> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare("SELECT job_id, model, reasoning_effort FROM cron_agent_config")
            .map_err(|error| format!("读取 Cron 模型配置失败：{error}"))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get::<_, String>(1)?, row.get::<_, String>(2)?),
                ))
            })
            .map_err(|error| format!("读取 Cron 模型配置失败：{error}"))?;
        let mut map = std::collections::HashMap::new();
        for row in rows {
            let (job_id, config) =
                row.map_err(|error| format!("读取 Cron 模型配置失败：{error}"))?;
            map.insert(job_id, config);
        }
        Ok(map)
    }

    pub(crate) fn read_agent_config(
        &self,
        job_id: &str,
    ) -> Result<Option<(String, String)>, String> {
        self.connection()?
            .query_row(
                "SELECT model, reasoning_effort FROM cron_agent_config WHERE job_id = ?1",
                [job_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| format!("读取 Cron 模型配置失败：{error}"))
    }
    pub(crate) fn agent_config(
        &self,
        job_id: &str,
        model: &str,
        effort: &str,
    ) -> Result<(String, String), String> {
        let connection = self.connection()?;
        connection
            .execute(
                "INSERT OR IGNORE INTO cron_agent_config VALUES (?1, ?2, ?3)",
                params![job_id, model, effort],
            )
            .map_err(|error| format!("保存 Cron 模型配置失败：{error}"))?;
        connection
            .query_row(
                "SELECT model, reasoning_effort FROM cron_agent_config WHERE job_id = ?1",
                [job_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| format!("读取 Cron 模型配置失败：{error}"))?
            .ok_or_else(|| "Cron 模型配置不存在".to_owned())
    }
}
