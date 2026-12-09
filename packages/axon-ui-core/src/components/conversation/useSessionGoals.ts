import React from 'react';
import * as goalIpc from '../../goalIpc';
import { shouldPollSessionGoals } from '../../conversation/runtimeFacts';
import type { GoalCardView } from '../../goalTypes';

/*
 * 本会话创建的目标清单。
 *
 * 「谁建的」由目标的 `createdFromSessionId` 回答，因此清单只列这条会话自己建过的
 * 目标，别人的目标不会混进来。会话里随时可能新建目标，所以按固定间隔静默刷新；
 * 读失败保留上一次清单，它与正文无关，不该打断阅读。
 *
 * 读取刻意不按工作区收窄：目标归属只由 `createdFromSessionId` 决定，而归在
 * `global` 作用域的目标并不带工作区。一旦带上 `workspaceId`，网关只回该工作区
 * 作用域的那一页，全局目标会被可见集合挡在外面，header 上的目标入口整枚消失。
 */

/** 静默刷新间隔。 */
const GOAL_LIST_REFRESH_MS = 15_000;
const EMPTY_GOALS: GoalCardView[] = [];

export interface UseSessionGoalsOptions {
  /** 当前会话是否在运行中；传入后空闲且全终态目标时自动停表。 */
  working?: boolean;
  /** 外部刷新令牌（如手动重加载或回到前台）。 */
  reloadNonce?: number;
}

interface GoalsState {
  sessionId: string;
  items: GoalCardView[];
}

export function useSessionGoals(
  sessionId: string | null,
  options?: UseSessionGoalsOptions,
): GoalCardView[] {
  const working = options?.working;
  const reloadNonce = options?.reloadNonce ?? 0;
  const [goalsState, setGoalsState] = React.useState<GoalsState | null>(null);
  const sessionIdRef = React.useRef<string | null>(sessionId);
  sessionIdRef.current = sessionId;
  const requestSeqRef = React.useRef(0);

  const goals =
    sessionId !== null && goalsState !== null && goalsState.sessionId === sessionId
      ? goalsState.items
      : EMPTY_GOALS;

  const refresh = React.useCallback(() => {
    const targetSessionId = sessionIdRef.current;
    if (targetSessionId === null) return;
    const seq = ++requestSeqRef.current;
    void goalIpc
      .goalList()
      .then((view) => {
        if (sessionIdRef.current !== targetSessionId || seq !== requestSeqRef.current) return;
        setGoalsState({
          sessionId: targetSessionId,
          items: view.goals.filter((goal) => goal.createdFromSessionId === targetSessionId),
        });
      })
      .catch(() => {
        // 读不到就保留上一次清单。
      });
  }, []);

  React.useEffect(() => {
    if (sessionId === null) {
      requestSeqRef.current += 1;
      setGoalsState(null);
      return undefined;
    }
    refresh();
    return () => {
      requestSeqRef.current += 1;
    };
  }, [sessionId, reloadNonce, refresh]);

  const previousWorkingRef = React.useRef(working);
  const previousSessionRef = React.useRef(sessionId);
  React.useEffect(() => {
    const sameSession = previousSessionRef.current === sessionId;
    if (sameSession && previousWorkingRef.current === true && working === false && sessionId !== null) {
      refresh();
    }
    previousWorkingRef.current = working;
    previousSessionRef.current = sessionId;
  }, [working, sessionId, refresh]);

  const polling =
    sessionId !== null && (working === undefined ? true : shouldPollSessionGoals(working, goals));

  React.useEffect(() => {
    if (!polling) return undefined;
    const timer = window.setInterval(refresh, GOAL_LIST_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [polling, sessionId, refresh]);

  return goals;
}
