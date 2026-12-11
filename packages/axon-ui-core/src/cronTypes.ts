/*
 * 自动化会话列表与进入目标的协议类型。
 *
 * 独立成篇：`types.ts` 已是全仓共享类型的大文件，会话列表这几个类型与
 * CronJob 一并演进但可以单独引用，拆开后主类型文件守住单文件行数硬限。
 */

/** 自动化会话筛选档位：全部、运行中、异常。 */
export type CronSessionFilter = 'all' | 'running' | 'attention';

/** 自动化任务产生的一条会话；字段来自网关 `GET /api/v1/crons/sessions`。 */
export interface CronSessionSummary {
  sessionId: string;
  jobId: string;
  jobName: string;
  jobStatus: 'active' | 'paused' | 'completed';
  schedule: string;
  system: boolean;
  noAgent: boolean;
  workspaceId: string | null;
  workspacePath: string;
  destination: string;
  model?: string | null;
  reasoningEffort?: string | null;
  sessionTitle?: string | null;
  title: string;
  running: boolean;
  turnCount: number;
  interactionCount: number;
  subagentCount: number;
  lastActivityAtMs: number;
  lastRunAtMs?: number | null;
  lastRunDurationMs?: number | null;
  lastRunSuccess?: boolean | null;
  lastRunInterrupted?: boolean | null;
  lastRunError?: string | null;
  nextRunAtMs?: number | null;
}

/** 自动化会话分页回执。 */
export interface CronSessionsResult {
  sessions: CronSessionSummary[];
  total: number;
  runningCount: number;
  page: number;
  pageSize: number;
  hasMore: boolean;
}

/** 进入一条自动化会话所需的稳定事实。 */
export interface CronSessionTarget {
  workspaceId: string;
  workspacePath: string;
  sessionId: string;
  destination: string;
  title: string;
  model?: string | null;
  reasoningEffort?: string | null;
}
