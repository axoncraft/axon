use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

use crate::OutputFormat;

/// `axon cron` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct CronCommand {
    /// 输出格式：text 或 json。
    ///
    /// 与全局 `--format` 等价，可写在 `cron` 或子命令之后；两处都给时以这里的值为准。
    #[arg(long, value_enum, global = true)]
    pub(crate) format: Option<OutputFormat>,
    #[command(subcommand)]
    pub(crate) action: CronAction,
}

#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub(crate) enum CronAction {
    /// 创建用户级 Agent Cron。
    Create(CronCreateCommand),
    /// 更新用户级 Agent Cron。
    Update(CronUpdateCommand),
    /// 列出用户级 Agent Cron（支持模糊搜索与状态过滤）。
    List(CronListCommand),
    /// 查看 Cron 任务的配置详情、运行状态与最近执行记录，也支持用关键词模糊搜索。
    Inspect(CronInspectCommand),
    /// 暂停用户级 Agent Cron（保留配置与历史，可再 resume）。
    Pause(CronJobIdCommand),
    /// 恢复已暂停的用户级 Agent Cron。
    Resume(CronJobIdCommand),
    /// 移除用户级 Agent Cron（状态转为 removed，系统任务不可移除）。
    Remove(CronJobIdCommand),
    /// 立即手动执行一次用户级 Agent Cron（不推进计划，不改变下次触发时间）。
    Run(CronRunCommand),
    /// 立即扫描并执行一轮到期任务（与 Daemon 调度共用触发点判定）。
    Tick(CronTickCommand),
    /// 同步或查看法定节假日年历。
    Holiday(CronHolidayCommand),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub(crate) struct CronHolidayCommand {
    #[command(subcommand)]
    pub(crate) action: CronHolidayAction,
}

#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub(crate) enum CronHolidayAction {
    /// 从远端年历同步节假日安排。
    Sync(CronHolidaySyncCommand),
    /// 查看已同步年份、数据目录与数据源。
    Status,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub(crate) struct CronHolidaySyncCommand {
    /// 指定年份，可重复；省略时同步当前年与次年。
    #[arg(long = "year")]
    pub(crate) years: Vec<i32>,
}

/// `axon cron create` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub(crate) struct CronCreateCommand {
    /// 任务名称（列表与搜索结果里用来识别任务）。
    #[arg(long)]
    pub(crate) name: String,
    /// 计划表达式，三类写法。
    ///
    /// 固定间隔：`interval:<数值><单位>`，单位 ms、s、m、h，例如 interval:30m。
    ///
    /// 一次性任务：`once:YYYY-MM-DDTHH:MM:SS`，按本机时区解析。
    ///
    /// cron 计划：`[日历前缀:]分 时 日 月 星期`，五个字段均支持 * 与 ?、
    /// 单值、区间 1-9、步长 */5、范围步长 9-18/2、单值步长 9/2、逗号组合 9,12-14；
    /// 星期 0 表示周日。日与星期一侧为 * 或 ? 时只按另一侧判定，
    /// 两侧都具体时任一满足即触发。
    ///
    /// 日历前缀可选且能与任意字段自由组合，按中国日历筛选日期
    /// （weekday 只按周一到周五，不读年历）：
    /// workday 表示工作日（排除法定节假日，含调休上班日），
    /// weekday 表示周一至周五（不看节假日），
    /// holiday 表示法定节假日，weekend 表示周末（排除调休上班日）。
    ///
    /// 例：`workday:0 8-20 * * *` 工作日 8 点到 20 点每个整点；
    /// `workday:*/30 9-18 * * *` 工作日 9 点到 18 点每半小时；
    /// `holiday:0 10 * * *` 法定节假日 10 点；
    /// `weekend:0 9 * * *` 周末 9 点。
    ///
    /// 另支持标准别名 @hourly、@daily、@midnight、@weekly、@monthly、
    /// @yearly、@annually，也可加日历前缀，例如 `workday:@daily`。
    ///
    /// 日历按本机时区判定，年历数据用 axon cron holiday sync 更新。
    #[arg(long, verbatim_doc_comment)]
    pub(crate) schedule: String,
    /// Agent 型任务的提示词；默认创建 Agent 型任务，此值必须非空。
    ///
    /// `--no-agent` 脚本型任务可以省略。
    #[arg(long, default_value = "")]
    pub(crate) prompt: String,
    /// 显式加载的 Skill 名称，可重复指定；省略时不加载 Skill。
    #[arg(long = "skill")]
    pub(crate) skills: Vec<String>,
    /// 完成后的通知目标。
    ///
    /// `session:<session-id>`：向该会话注入一轮主 turn，用于让发布任务的会话自己跟进结果，
    /// 按一轮对话计费。给的是已经登记的既有会话标识（会话清单里可见的 `sessionId`），
    /// 不是渠道与车道标识：会话标识即会话身份。
    ///
    /// 省略时任务执行完只记录运行事实，不产生任何投递。
    #[arg(long, verbatim_doc_comment)]
    pub(crate) wake: Option<String>,
    /// 执行工作目录；脚本中的相对路径以它为准。省略时使用 Axon 运行根目录。
    #[arg(long)]
    pub(crate) workdir: Option<PathBuf>,
    /// 只运行脚本、不调用 Agent 模型；必须同时用 `--script` 提供脚本文本。
    #[arg(long)]
    pub(crate) no_agent: bool,
    /// 脚本正文（不是脚本文件路径）；`--no-agent` 任务必填。
    ///
    /// Windows 下由 PowerShell 7（pwsh）执行，其它平台由 sh 执行。
    #[arg(long)]
    pub(crate) script: Option<String>,
}

/// `axon cron update` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub(crate) struct CronUpdateCommand {
    /// 要更新的任务 ID（`axon cron list` 或 `axon cron inspect` 可查到）。
    pub(crate) job_id: String,
    /// 新任务名称。
    #[arg(long)]
    pub(crate) name: Option<String>,
    /// 新计划表达式，语法与 create 的 `--schedule` 完全一致：
    /// `interval:<数值><单位>`、`once:YYYY-MM-DDTHH:MM:SS`、或
    /// `[日历前缀:]分 时 日 月 星期`，也接受 @hourly、@daily 等标准别名。
    ///
    /// 五个字段均支持 * 与 ?、单值、区间 1-9、步长 */5、范围步长 9-18/2、
    /// 单值步长 9/2、逗号组合 9,12-14；日与星期一侧为 * 或 ? 时只按另一侧判定。
    /// 日历前缀 workday、weekday、holiday、weekend 可与任意字段组合，
    /// 例如 workday:0 8-20 * * *；weekday 只按周一到周五，不读年历。
    #[arg(long, verbatim_doc_comment)]
    pub(crate) schedule: Option<String>,
    /// 新的 Agent 型任务提示词。
    #[arg(long)]
    pub(crate) prompt: Option<String>,
    /// 新的 Skill 名称，可重复；只要出现就整体替换原 Skill 列表。
    #[arg(long = "skill", conflicts_with = "clear_skills")]
    pub(crate) skills: Vec<String>,
    /// 清空全部 Skill。
    #[arg(long)]
    pub(crate) clear_skills: bool,
    /// 新的通知目标，语义与 create 的 `--wake` 一致：
    /// `session:<session-id>` 向该已登记会话注入一轮主 turn。
    #[arg(long, verbatim_doc_comment, conflicts_with = "clear_wake")]
    pub(crate) wake: Option<String>,
    /// 清空通知目标；此后的执行不再产生任何投递。
    #[arg(long)]
    pub(crate) clear_wake: bool,
    /// 新的执行工作目录。
    #[arg(long, conflicts_with = "clear_workdir")]
    pub(crate) workdir: Option<PathBuf>,
    /// 清空工作目录（回到默认 Axon 运行根目录）。
    #[arg(long)]
    pub(crate) clear_workdir: bool,
    /// 切换任务类型：true 只跑脚本（须配合 --script），false 走 Agent（须有 --prompt）。
    ///
    /// 可省略取值写作 `--no-agent`，等价于 `--no-agent true`。
    #[arg(long, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
    pub(crate) no_agent: Option<bool>,
    /// 新的脚本正文（不是文件路径）；出现即替换原脚本。
    #[arg(long, conflicts_with = "clear_script")]
    pub(crate) script: Option<String>,
    /// 清空脚本正文。
    #[arg(long)]
    pub(crate) clear_script: bool,
}

/// `axon cron list` 的状态过滤取值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum CronStatusArg {
    /// 等待调度。
    Active,
    /// 已暂停。
    Paused,
    /// 一次性任务已完成。
    Completed,
    /// 已移除（自动包含已移除任务）。
    Removed,
}

impl CronStatusArg {
    /// 对应的持久化状态名。
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Removed => "removed",
        }
    }
}

/// `axon cron list` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub(crate) struct CronListCommand {
    /// 最多列出多少个任务（1..=100，默认 20）。
    #[arg(long)]
    pub(crate) limit: Option<usize>,
    /// 同时列出已移除（removed）的任务。
    #[arg(long)]
    pub(crate) include_removed: bool,
    /// 按关键词模糊过滤：不区分大小写，匹配 job_id、名称、计划、prompt、Skill、workdir 与脚本。
    #[arg(long)]
    pub(crate) search: Option<String>,
    /// 只看指定状态的任务；省略时列出全部未移除任务。
    #[arg(long, value_enum)]
    pub(crate) status: Option<CronStatusArg>,
}

/// `axon cron inspect` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub(crate) struct CronInspectCommand {
    /// 任务 ID 或搜索关键词。
    ///
    /// 先按完整 job_id 精确匹配（已移除任务也能查到）；未命中时按不区分大小写的子串模糊匹配
    /// job_id、名称、计划、prompt、Skill、workdir 与脚本：
    /// 唯一命中直接给出详情与执行记录；多个命中列出候选；零命中返回错误。省略时列出任务概览。
    pub(crate) query: Option<String>,
    /// 详情模式附带最近多少条执行记录；0 表示不列（0..=100，默认 10）。
    #[arg(long, default_value_t = 10)]
    pub(crate) runs: usize,
    /// 概览或候选模式最多列出多少个任务（1..=100，默认 20）。
    #[arg(long, default_value_t = 20)]
    pub(crate) limit: usize,
}

/// 单个任务 ID 参数（pause / resume / remove 共用）。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub(crate) struct CronJobIdCommand {
    /// 任务 ID（`axon cron list` 或 `axon cron inspect` 可查到）。
    pub(crate) job_id: String,
}

/// `axon cron run` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub(crate) struct CronRunCommand {
    /// 任务 ID（`axon cron list` 或 `axon cron inspect` 可查到）。
    pub(crate) job_id: String,
}

/// `axon cron tick` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub(crate) struct CronTickCommand {
    /// 本轮最多领取多少个到期任务（1..=100，默认 20）。
    #[arg(long)]
    pub(crate) limit: Option<usize>,
}
