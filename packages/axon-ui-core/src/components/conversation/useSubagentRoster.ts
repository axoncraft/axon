import React from 'react';
import * as ipc from '../../ipc';
import { isActiveSubagent } from '../../conversation/runtimeFacts';
import {
  canonicalAgentId,
  mergeSubagentRoster,
  reconciledSubagentStatus,
  shouldPollSubagentRoster,
} from '../../conversation/subagentRoster';
import type { SubagentRow } from '../../conversation/transcript';
import type { SessionSubagentSummary } from '../../types';

/** 子代理会话状态的对账间隔。 */
const SUBAGENT_ROSTER_REFRESH_MS = 10_000;

export interface UseSubagentRosterOptions {
  /** 当前会话标识；为空或草稿时不做远端对账。 */
  sessionId: string | null;
  /** 转录投影里的子代理行。 */
  subagents: readonly SubagentRow[];
  /** 本视图是否有正在跑的轮次：空闲且全部终态时停表。 */
  working: boolean;
  /** 外部主动刷新令牌（如顶栏重加载或回到前台）。 */
  reloadNonce?: number;
}

export interface SubagentRosterReloadOptions {
  /** 为真时把请求失败抛给调用方（用于面板显式刷新提示），默认静默保留旧状态。 */
  rethrow?: boolean;
}

export interface SubagentRosterResult {
  /** 合并转录行与名册补全行并按最近活跃排序后的子代理列表。 */
  ordered: SubagentRow[];
  /** 按后端名册与本视图运行态对账后的真实状态。 */
  statusOf: (row: SubagentRow) => SubagentRow['status'];
  /** 后端名册原始条目；尚未就绪或不属于当前会话时为 null。 */
  roster: SessionSubagentSummary[] | null;
  /** 对账后仍处于运行中的子代理数量（已结束不计入）。 */
  runningCount: number;
  /** 主动拉取一次最新名册；用于面板打开、手动刷新或追问后同步。 */
  reload: (options?: SubagentRosterReloadOptions) => Promise<void>;
}

interface RosterState {
  sessionId: string;
  items: SessionSubagentSummary[];
}

/**
 * 桌面端与移动端共用的子代理名册对账 hook。
 *
 * 将转录行与服务端持久化名册合并，确保历史轮折叠后入口仍常驻可见，
 * 并在空闲且所有子代理收口后自动停止轮询。
 */
export function useSubagentRoster({
  sessionId,
  subagents,
  working,
  reloadNonce = 0,
}: UseSubagentRosterOptions): SubagentRosterResult {
  const [rosterState, setRosterState] = React.useState<RosterState | null>(null);
  const sessionIdRef = React.useRef<string | null>(sessionId);
  sessionIdRef.current = sessionId;
  const requestSeqRef = React.useRef(0);

  const roster =
    sessionId !== null && rosterState !== null && rosterState.sessionId === sessionId
      ? rosterState.items
      : null;

  const reload = React.useCallback(async (options?: SubagentRosterReloadOptions): Promise<void> => {
    const targetSessionId = sessionIdRef.current;
    if (targetSessionId === null || targetSessionId.trim().length === 0) return;
    const seq = ++requestSeqRef.current;
    try {
      const list = await ipc.conversationSessionSubagents(targetSessionId);
      if (sessionIdRef.current !== targetSessionId || seq !== requestSeqRef.current) return;
      setRosterState({ sessionId: targetSessionId, items: list.subagents });
    } catch (error: unknown) {
      if (options?.rethrow === true) throw error;
      // 对账失败保留上一次结论：宁可短暂显示旧状态，也不要误判成已结束。
    }
  }, []);

  React.useEffect(() => {
    if (sessionId === null) {
      requestSeqRef.current += 1;
      setRosterState(null);
      return undefined;
    }
    void reload();
    return () => {
      requestSeqRef.current += 1;
    };
  }, [sessionId, reloadNonce, reload]);

  const liveSubagents = React.useMemo(() => {
    if (roster === null) return null;
    const map = new Map<string, { status: string; lastTurnStatus: string | null }>();
    for (const item of roster) {
      const agentId = canonicalAgentId(item.agentId);
      if (agentId.length === 0) continue;
      map.set(agentId, {
        status: item.status ?? 'notLoaded',
        lastTurnStatus: item.lastTurnStatus ?? null,
      });
    }
    return map;
  }, [roster]);

  const statusOf = React.useCallback(
    (row: SubagentRow): SubagentRow['status'] =>
      reconciledSubagentStatus(row, liveSubagents?.get(canonicalAgentId(row.agentId)), !working),
    [liveSubagents, working],
  );

  const ordered = React.useMemo(
    () =>
      mergeSubagentRoster(subagents, roster).sort(
        (left, right) => right.lastSeenAtMs - left.lastSeenAtMs || left.order - right.order,
      ),
    [subagents, roster],
  );

  const runningCount = React.useMemo(
    () => ordered.filter((row) => isActiveSubagent(statusOf(row))).length,
    [ordered, statusOf],
  );

  const rosterPolling =
    shouldPollSubagentRoster(working, ordered) &&
    (working || roster === null || runningCount > 0);

  React.useEffect(() => {
    if (sessionId === null || !rosterPolling) return undefined;
    const timer = window.setInterval(() => {
      void reload();
    }, SUBAGENT_ROSTER_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [sessionId, rosterPolling, reload]);

  const previousWorkingRef = React.useRef(working);
  const previousSessionRef = React.useRef(sessionId);
  React.useEffect(() => {
    const sameSession = previousSessionRef.current === sessionId;
    if (sameSession && previousWorkingRef.current && !working && sessionId !== null) {
      void reload();
    }
    previousWorkingRef.current = working;
    previousSessionRef.current = sessionId;
  }, [working, sessionId, reload]);

  return {
    ordered,
    statusOf,
    roster,
    runningCount,
    reload,
  };
}
