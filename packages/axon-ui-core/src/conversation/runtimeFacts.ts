import type { GoalStatus } from '../goalTypes';

/**
 * 当前选中会话的运行时事实。
 *
 * 归档是破坏性动作：会话正在跑的时候归档，用户很可能没有意识到任务会被留下。
 * 会话的运行状态只存在于会话视图内部，因此由它把这份最小事实上报给外壳，
 * 侧栏据此决定是否需要二次确认，以及确认后该停止什么。
 */
export interface SessionRuntimeFacts {
  /** 事实所属的车道；没有选中会话时为 null。 */
  sessionId: string | null;
  /** 主轮是否仍在推进。 */
  turnRunning: boolean;
  /** 进行中的子代理数量。 */
  activeSubagents: number;
  /** 进行中的后台任务数量。 */
  activeJobs: number;
  /** 当前会话是否还有在等用户回答的提问；待答标识的清除以它为准。 */
  hasPendingQuestion: boolean;
  /** 停止本轮及其派生的子任务；归档前调用。 */
  stop: () => Promise<void>;
}

/** 是否真的有什么在跑。 */
export function isRunning(facts: SessionRuntimeFacts | null): boolean {
  if (facts === null) return false;
  return facts.turnRunning || facts.activeSubagents > 0 || facts.activeJobs > 0;
}

/**
 * 两份运行态事实是否等价。
 *
 * `stop` 回调不参与比较：它每轮渲染都会换一次引用，而它换引用不代表事实变了。
 * 上报方每次都会新建一个事实对象，若照单全收地换引用，外壳就会每轮重渲染，
 * 而重渲染又让上报方的回调再次换引用并再上报一次，形成自激循环（实测能把
 * 渲染进程一路推到内存耗尽）。
 */
export function sameRuntimeFacts(
  previous: SessionRuntimeFacts | null,
  next: SessionRuntimeFacts | null,
): boolean {
  if (previous === null || next === null) return previous === next;
  return (
    previous.sessionId === next.sessionId &&
    previous.turnRunning === next.turnRunning &&
    previous.activeSubagents === next.activeSubagents &&
    previous.activeJobs === next.activeJobs &&
    previous.hasPendingQuestion === next.hasPendingQuestion
  );
}

/** 进行中的作业状态；其余状态一律视为已结束。 */
const ACTIVE_JOB_STATUS = new Set(['running', 'starting', 'stopping', 'pending']);

/** 作业是否仍在进行。 */
export function isActiveJob(status: string): boolean {
  return ACTIVE_JOB_STATUS.has(status);
}

/**
 * 活作业名册的刷新周期。
 *
 * 名册是「后端此刻是否还持有」的唯一权威，转录里的状态只是历史快照，
 * 所以面板与归档判断共用同一个周期。
 */
export const JOB_ROSTER_REFRESH_MS = 10_000;

/**
 * 真正还在跑的作业数量。
 *
 * 转录里的 `jobStatus` 是启动那一刻的快照：作业结束后这一行不会自己更新，
 * 只看状态会把已经收口的任务永久算成进行中。后端名册才是权威判据；
 * 名册尚未对账（`null`）时退回状态判断，宁可多算一次也不误判成「没有任务」。
 * 同一个 `jobId` 在进程重启后可能被重用，仅认最后一次出现的那一行，防止重复计数。
 */
export function activeJobCount(
  jobs: ReadonlyArray<{ status: string; jobId: string | null }>,
  liveJobIds: ReadonlySet<string> | null,
): number {
  const lastIndexByJobId = new Map<string, number>();
  for (let index = 0; index < jobs.length; index += 1) {
    const jobId = jobs[index].jobId;
    if (jobId !== null) lastIndexByJobId.set(jobId, index);
  }
  let active = 0;
  for (let index = 0; index < jobs.length; index += 1) {
    const job = jobs[index];
    if (job.jobId !== null && lastIndexByJobId.get(job.jobId) !== index) continue;
    if (!isActiveJob(job.status)) continue;
    if (job.jobId === null || liveJobIds === null) {
      active += 1;
      continue;
    }
    if (liveJobIds.has(job.jobId)) active += 1;
  }
  return active;
}

/**
 * 计算仍声称进行中的作业稳定签名。
 *
 * 仅在有新的活跃作业加入或状态变化时变化，流式输出正文时保持恒定，
 * 用于驱动按需对账而不被增量输出帧反复触发。
 */
export function activeJobSnapshotKey(
  jobs: ReadonlyArray<{ id?: string; status: string; jobId: string | null }>,
): string {
  const lastIndexByJobId = new Map<string, number>();
  for (let index = 0; index < jobs.length; index += 1) {
    const jobId = jobs[index].jobId;
    if (jobId !== null) lastIndexByJobId.set(jobId, index);
  }
  const tokens: string[] = [];
  for (let index = 0; index < jobs.length; index += 1) {
    const job = jobs[index];
    if (job.jobId !== null && lastIndexByJobId.get(job.jobId) !== index) continue;
    if (!isActiveJob(job.status)) continue;
    tokens.push(`${job.id ?? String(index)}:${job.jobId ?? ''}:${job.status}`);
  }
  return tokens.join('|');
}

/**
 * 是否需要继续轮询活作业名册。
 *
 * 没有活跃作业或当前快照已经完成对账且后端无活作业时停表，避免历史会话空转打接口。
 */
export function shouldPollLiveJobs(
  jobs: ReadonlyArray<{ status: string; jobId: string | null }>,
  liveJobIds: ReadonlySet<string> | null,
  reconciledForKey: boolean,
): boolean {
  const hasActiveSnapshot = jobs.some((job) => isActiveJob(job.status));
  if (!hasActiveSnapshot) return false;
  if (!reconciledForKey || liveJobIds === null) return true;
  return activeJobCount(jobs, liveJobIds) > 0;
}

/** 子代理是否仍在进行。 */
export function isActiveSubagent(status: string): boolean {
  return status === 'starting' || status === 'running' || status === 'waiting';
}

/** 目标是否处于运行中（进行中或等待中）。 */
export function isRunningGoal(status: GoalStatus): boolean {
  return status === 'active' || status === 'waiting';
}

/** 仍在运行中的目标数量，已结束与暂停不计入。 */
export function activeGoalCount(goals: ReadonlyArray<{ status: GoalStatus }>): number {
  let count = 0;
  for (const goal of goals) {
    if (isRunningGoal(goal.status)) count += 1;
  }
  return count;
}

/** 目标是否尚未落入终态（完成/失败/取消），存在推进可能时需要继续轮询。 */
function isNonTerminalGoal(status: GoalStatus): boolean {
  return status === 'proposed' || status === 'active' || status === 'waiting' || status === 'paused';
}

/** 会话空闲且全部目标已收口时停止轮询目标列表。 */
export function shouldPollSessionGoals(
  working: boolean,
  goals: ReadonlyArray<{ status: GoalStatus }>,
): boolean {
  return working || goals.some((goal) => isNonTerminalGoal(goal.status));
}
