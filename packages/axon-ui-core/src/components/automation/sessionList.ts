import type { CronJob, CronSessionFilter, CronSessionSummary, CronSessionTarget } from "../../types";
import { formatDuration } from "../pageFormat";

/*
 * 自动化会话列表的纯函数层：标题口径、状态点、读数文案与空态去向。
 *
 * 会话与任务一一对应（任务创建时绑定一条 kind='cron' 会话，复跑复用），
 * 因此标题优先读会话自己生成的名字，没有名字时才用任务名，两者相同时
 * 副行不再重复同一句话。
 */

/** 会话筛选档位：全部、运行中、异常。 */
export const SESSION_FILTERS: readonly { value: CronSessionFilter; label: string }[] = [
  { value: "all", label: "全部" },
  { value: "running", label: "运行中" },
  { value: "attention", label: "异常" },
];

/** 会话主标题：会话自身标题优先，否则任务名。 */
export function sessionTitleOf(
  session: Pick<CronSessionSummary, "sessionTitle" | "jobName">,
): string {
  const own = (session.sessionTitle ?? "").trim();
  return own.length > 0 ? own : session.jobName;
}

/** 副行任务名：只在与主标题不同时返回，同名不重复。 */
export function sessionJobLabel(
  session: Pick<CronSessionSummary, "sessionTitle" | "jobName">,
): string | null {
  const own = (session.sessionTitle ?? "").trim();
  return own.length > 0 && own !== session.jobName ? session.jobName : null;
}

/** 会话状态点：运行中优先，其次中断（琥珀）、失败（红）、成功（绿）。 */
export function sessionRunState(
  session: Pick<CronSessionSummary, "running" | "lastRunSuccess" | "lastRunInterrupted">,
): "ongoing" | "done" | "warning" | "error" | "idle" {
  if (session.running) return "ongoing";
  if (session.lastRunInterrupted === true) return "warning";
  if (session.lastRunSuccess === false) return "error";
  if (session.lastRunSuccess === true) return "done";
  return "idle";
}

/** 轮次读数：优先轮次，没有轮次时退回入站条数。 */
export function sessionCountText(
  session: Pick<CronSessionSummary, "turnCount" | "interactionCount">,
): string {
  if (session.turnCount > 0) return `${session.turnCount} 轮`;
  if (session.interactionCount > 0) return `${session.interactionCount} 条消息`;
  return "尚无轮次";
}

/** 上次运行结论文案；从未执行时返回 null（不占位）。 */
export function sessionResultText(
  session: Pick<CronSessionSummary, "lastRunSuccess" | "lastRunInterrupted" | "lastRunDurationMs">,
): string | null {
  const duration =
    session.lastRunDurationMs != null ? ` · ${formatDuration(session.lastRunDurationMs)}` : "";
  if (session.lastRunInterrupted === true) return `上次已中断${duration}`;
  if (session.lastRunSuccess === true) return `上次成功${duration}`;
  if (session.lastRunSuccess === false) return `上次失败${duration}`;
  return null;
}

/** 会话空态：按筛选档说明去向。 */
export function sessionEmptyState(
  filter: CronSessionFilter,
  searching: boolean,
): { title: string; description: string } {
  if (searching) {
    return {
      title: "没有匹配的会话",
      description: "换个关键词，或清除搜索看全部自动化会话。",
    };
  }
  switch (filter) {
    case "running":
      return {
        title: "没有运行中的会话",
        description: "任务开始执行后，它的会话会出现在这里。",
      };
    case "attention":
      return {
        title: "没有异常的会话",
        description: "最近一次执行失败或被中断的会话会收进这一档。",
      };
    default:
      return {
        title: "还没有自动化会话",
        description: "新建一个调用 Agent 的任务，首次执行后这里会出现它的会话。",
      };
  }
}

/** 会话转「进入会话」目标；没有可解析工作区时返回 null。 */
export function sessionTargetOf(session: CronSessionSummary): CronSessionTarget | null {
  if (session.workspaceId === null || session.workspaceId.length === 0) return null;
  return {
    workspaceId: session.workspaceId,
    workspacePath: session.workspacePath,
    sessionId: session.sessionId,
    destination: session.destination,
    title: sessionTitleOf(session),
    model: session.model ?? null,
    reasoningEffort: session.reasoningEffort ?? null,
  };
}

/** 任务转「进入会话」目标：任务已绑定会话且工作区可解析时给出。 */
export function jobTargetOf(job: CronJob): CronSessionTarget | null {
  if (!job.sessionId || !job.workspaceId) return null;
  return {
    workspaceId: job.workspaceId,
    workspacePath: job.workspacePath ?? "",
    sessionId: job.sessionId,
    destination: job.destination ?? "",
    title: job.name,
    model: job.model ?? null,
    reasoningEffort: job.reasoningEffort ?? null,
  };
}

/** 任务副行读数：计划 + 有会话时补一句会话事实。 */
export function taskSessionHint(
  job: Pick<CronJob, "sessionId" | "sessionTurnCount" | "running">,
): string | null {
  if (job.running === true) return "正在运行";
  const turns = job.sessionTurnCount ?? 0;
  if (turns > 0) return `${turns} 轮会话`;
  if (job.sessionId) return "已绑定会话";
  return null;
}
