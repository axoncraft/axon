import type { MobileConversationMeta } from './mobileConversationViewTypes';

export type SessionEntryKey = 'jobs' | 'subagents' | 'goals';

export interface SessionEntryCounts {
  goalCount: number;
  goalRunningCount: number;
  subagentCount: number;
  subagentRunningCount: number;
  jobCount: number;
  jobRunningCount: number;
}

export interface SessionEntrySummary {
  key: SessionEntryKey;
  label: string;
  totalCount: number;
  runningCount: number;
}

export interface TopBarSessionEntryPlan {
  mode: 'none' | 'single' | 'more';
  entries: SessionEntrySummary[];
  singleEntry: SessionEntrySummary | null;
  totalRunningCount: number;
}

function nonNegativeInt(value: number): number {
  if (!Number.isFinite(value) || value <= 0) return 0;
  return Math.floor(value);
}

/**
 * 决策移动端会话详情右上角入口形态。
 *
 * - 只要某类数据总数大于 0 就常驻展示（已结束也保留入口）；
 * - 仅一类有数据时直接展示该类图标；
 * - 两类及以上有数据时收敛为三个点入口；
 * - 徽标只统计运行中数量，已结束绝不计入。
 */
export function resolveTopBarSessionEntries(
  enabled: boolean,
  counts: SessionEntryCounts,
): TopBarSessionEntryPlan {
  if (!enabled) {
    return {
      mode: 'none',
      entries: [],
      singleEntry: null,
      totalRunningCount: 0,
    };
  }

  const candidates: SessionEntrySummary[] = [
    {
      key: 'jobs',
      label: '后台任务',
      totalCount: nonNegativeInt(counts.jobCount),
      runningCount: nonNegativeInt(counts.jobRunningCount),
    },
    {
      key: 'subagents',
      label: '子代理',
      totalCount: nonNegativeInt(counts.subagentCount),
      runningCount: nonNegativeInt(counts.subagentRunningCount),
    },
    {
      key: 'goals',
      label: '目标',
      totalCount: nonNegativeInt(counts.goalCount),
      runningCount: nonNegativeInt(counts.goalRunningCount),
    },
  ];

  const entries = candidates.filter((entry) => entry.totalCount > 0);
  if (entries.length === 0) {
    return {
      mode: 'none',
      entries: [],
      singleEntry: null,
      totalRunningCount: 0,
    };
  }
  if (entries.length === 1) {
    return {
      mode: 'single',
      entries,
      singleEntry: entries[0],
      totalRunningCount: entries[0].runningCount,
    };
  }
  return {
    mode: 'more',
    entries,
    singleEntry: null,
    totalRunningCount: entries.reduce((sum, entry) => sum + entry.runningCount, 0),
  };
}

/** 角标只呈现运行中数量：0 及以下不显示角标，超过 99 折算为 99+。 */
export function formatEntryBadgeCount(runningCount: number): string | null {
  const normalized = nonNegativeInt(runningCount);
  if (normalized === 0) return null;
  return normalized > 99 ? '99+' : String(normalized);
}

/** 单个入口按钮与菜单行的无障碍标签，同时交代运行中数与历史总数。 */
export function entryAriaLabel(label: string, runningCount: number, totalCount: number): string {
  const running = nonNegativeInt(runningCount);
  const total = nonNegativeInt(totalCount);
  if (running > 0) {
    return `${label}（${running} 个运行中，共 ${total} 个）`;
  }
  return `${label}（共 ${total} 个，全部已结束）`;
}

/** 三个点收敛按钮的无障碍标签。 */
export function moreAriaLabel(totalRunningCount: number, categoryCount: number): string {
  const running = nonNegativeInt(totalRunningCount);
  const categories = nonNegativeInt(categoryCount);
  if (running > 0) {
    return `更多会话入口（${categories} 类，${running} 个运行中）`;
  }
  return `更多会话入口（${categories} 类，全部已结束）`;
}

/** 浅比较会话顶栏元数据，避免字段未变时触发外壳整树重渲染。 */
export function sameMobileConversationMeta(
  previous: MobileConversationMeta,
  next: MobileConversationMeta,
): boolean {
  return (
    previous.modelLabel === next.modelLabel &&
    previous.working === next.working &&
    previous.inSessionDetail === next.inSessionDetail &&
    previous.writable === next.writable &&
    previous.goalCount === next.goalCount &&
    previous.goalRunningCount === next.goalRunningCount &&
    previous.subagentCount === next.subagentCount &&
    previous.subagentRunningCount === next.subagentRunningCount &&
    previous.jobCount === next.jobCount &&
    previous.jobRunningCount === next.jobRunningCount
  );
}
