import { useCallback, useState } from 'react';
import { QUESTION_MARK_PREFIX } from './conversation/sessionMarks';
import type { SessionItem, WorkspaceItem } from './types';

/** 侧栏与抽屉的工作区与会话分组方式。 */
export type GroupMode = 'workspace' | 'workspaceTree' | 'status' | 'flat';

/** 按状态分组的三档桶位。 */
export type SessionStatusBucket = 'active' | 'waiting' | 'ended';

/** 跨工作区汇总后的状态分组条目。 */
export interface StatusSessionEntry {
  workspace: WorkspaceItem;
  session: SessionItem;
}

/** 按状态分组的单个分组数据。 */
export interface SessionStatusGroup {
  id: SessionStatusBucket;
  label: string;
  emptyLabel: string;
  entries: StatusSessionEntry[];
}

/** 分组方式的本地缓存键。 */
export const GROUP_MODE_STORAGE_KEY = 'axon.sidebar.groupMode';

/** 固定顺序的三档状态分组定义。 */
export const STATUS_GROUPS: ReadonlyArray<Omit<SessionStatusGroup, 'entries'>> = [
  { id: 'active', label: '活跃', emptyLabel: '暂无活跃会话' },
  { id: 'waiting', label: '待回复', emptyLabel: '暂无待回复会话' },
  { id: 'ended', label: '已结束', emptyLabel: '暂无已结束会话' },
];

/** 把未知或历史持久化值归一化为合法的分组方式。 */
export function normalizeGroupMode(raw: string | null | undefined): GroupMode {
  if (raw === 'workspaceTree' || raw === 'status' || raw === 'flat') return raw;
  return 'workspace';
}

/** 读取持久化的分组方式；存储不可用时安全回落默认档。 */
export function readStoredGroupMode(storage?: Pick<Storage, 'getItem'> | null): GroupMode {
  try {
    const target =
      storage ?? (typeof window !== 'undefined' ? window.localStorage : undefined);
    return normalizeGroupMode(target?.getItem(GROUP_MODE_STORAGE_KEY));
  } catch {
    return 'workspace';
  }
}

/** 写入持久化的分组方式；存储不可用时静默忽略。 */
export function writeStoredGroupMode(
  mode: GroupMode,
  storage?: Pick<Storage, 'setItem'> | null,
): void {
  try {
    const target =
      storage ?? (typeof window !== 'undefined' ? window.localStorage : undefined);
    target?.setItem(GROUP_MODE_STORAGE_KEY, mode);
  } catch {
    // 存储受限或无痕模式下只在当前会话生效。
  }
}

/** 在桌面侧栏与移动端抽屉共用的分组方式状态（带本地持久化）。 */
export function useGroupMode(): [GroupMode, (mode: GroupMode) => void] {
  const [groupBy, setGroupByState] = useState<GroupMode>(() => readStoredGroupMode());
  const setGroupBy = useCallback((mode: GroupMode) => {
    setGroupByState(mode);
    writeStoredGroupMode(mode);
  }, []);
  return [groupBy, setGroupBy];
}

/**
 * 判定单条会话在「按状态」分组中的归属桶位。
 *
 * 待回复（存在未答复提问）优先于运行中：模型等待用户回答期间，服务端轮次可能仍挂在
 * running，与收轨徽标及状态槽保持同一优先级，保证每条会话只落入唯一分组。
 */
export function classifySessionStatus(
  session: Pick<SessionItem, 'id' | 'running' | 'pending_question_count'>,
  activity?: string,
  liveRunningSessionId?: string | null,
): SessionStatusBucket {
  const hasPendingQuestion =
    (session.pending_question_count ?? 0) > 0 || activity?.startsWith(QUESTION_MARK_PREFIX) === true;
  if (hasPendingQuestion) return 'waiting';
  if (session.running || session.id === liveRunningSessionId) return 'active';
  return 'ended';
}

const STATUS_BUCKET_KEYS = ['active', 'waiting', 'ended'] as const;

function compareEntriesByUpdated(left: StatusSessionEntry, right: StatusSessionEntry): number {
  if (left.session.pinned !== right.session.pinned) {
    return left.session.pinned ? -1 : 1;
  }
  return right.session.updated_at - left.session.updated_at;
}

/** 按「活跃 -> 待回复 -> 已结束」聚合全部工作区的可见会话，按 session.id 去重。 */
export function groupSessionsByStatus(
  workspaces: readonly WorkspaceItem[],
  options?: {
    sessionMarks?: Readonly<Record<string, string>>;
    liveRunningSessionId?: string | null;
    orderBy?: 'manual' | 'updated';
  },
): SessionStatusGroup[] {
  const buckets: Record<SessionStatusBucket, StatusSessionEntry[]> = {
    active: [],
    waiting: [],
    ended: [],
  };
  const seen = new Set<string>();
  const marks = options?.sessionMarks;
  const liveId = options?.liveRunningSessionId ?? null;
  const sortUpdated = options?.orderBy !== 'manual';

  for (const workspace of workspaces) {
    for (const session of workspace.sessions) {
      if (seen.has(session.id)) continue;
      seen.add(session.id);
      const bucket = classifySessionStatus(session, marks?.[session.id], liveId);
      buckets[bucket].push({ workspace, session });
    }
  }

  if (sortUpdated) {
    for (const key of STATUS_BUCKET_KEYS) {
      if (buckets[key].length > 1) {
        buckets[key].sort(compareEntriesByUpdated);
      }
    }
  }

  return STATUS_GROUPS.map((meta) => ({
    ...meta,
    entries: buckets[meta.id],
  }));
}

/** 平铺全部工作区的可见会话，按 session.id 去重并按需排序。 */
export function flattenWorkspaces(
  workspaces: readonly WorkspaceItem[],
  orderBy: 'manual' | 'updated' = 'updated',
): StatusSessionEntry[] {
  const entries: StatusSessionEntry[] = [];
  const seen = new Set<string>();
  for (const workspace of workspaces) {
    for (const session of workspace.sessions) {
      if (seen.has(session.id)) continue;
      seen.add(session.id);
      entries.push({ workspace, session });
    }
  }
  if (orderBy !== 'manual' && entries.length > 1) {
    entries.sort(compareEntriesByUpdated);
  }
  return entries;
}

function trimSeparators(path: string): string {
  return path.replace(/[/\\]+$/, '');
}

function isDescendantPath(child: string, parent: string): boolean {
  if (parent.length === 0 || parent === child) return false;
  return child.startsWith(`${parent}/`) || child.startsWith(`${parent}\\`);
}

/** 计算工作区目录树的父子层级：父级取路径上最长的已登记祖先。 */
export function buildWorkspaceTree(workspaces: readonly WorkspaceItem[]): {
  roots: WorkspaceItem[];
  children: Map<string, WorkspaceItem[]>;
} {
  const children = new Map<string, WorkspaceItem[]>();
  const roots: WorkspaceItem[] = [];
  const normalizedPaths = workspaces.map((workspace) => trimSeparators(workspace.path));

  for (let i = 0; i < workspaces.length; i++) {
    const workspace = workspaces[i];
    const childPath = normalizedPaths[i];
    let bestParent: WorkspaceItem | undefined;
    let bestLength = -1;

    for (let j = 0; j < workspaces.length; j++) {
      if (i === j) continue;
      const candidatePath = normalizedPaths[j];
      if (candidatePath.length > bestLength && isDescendantPath(childPath, candidatePath)) {
        bestParent = workspaces[j];
        bestLength = candidatePath.length;
      }
    }

    if (bestParent === undefined) {
      roots.push(workspace);
      continue;
    }
    const bucket = children.get(bestParent.id);
    if (bucket === undefined) {
      children.set(bestParent.id, [workspace]);
    } else {
      bucket.push(workspace);
    }
  }
  return { roots, children };
}
