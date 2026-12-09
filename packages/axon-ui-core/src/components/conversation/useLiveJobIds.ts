import React from 'react';
import * as ipc from '../../ipc';
import {
  JOB_ROSTER_REFRESH_MS,
  activeJobSnapshotKey,
  shouldPollLiveJobs,
} from '../../conversation/runtimeFacts';

/*
 * 活作业名册的对账。
 *
 * 转录状态只是作业启动那一刻的快照，作业收口后那一行不会自己更新。归档判断拿
 * 名册当权威，避免把已经跑完的后台任务算成「还在运行」。
 */

interface LiveJobsState {
  sessionId: string;
  activeKey: string | null;
  ids: Set<string>;
}

export function useLiveJobIds(
  sessionId: string | null,
  jobs?: ReadonlyArray<{ id?: string; status: string; jobId: string | null }>,
  reloadNonce = 0,
): Set<string> | null {
  const [liveState, setLiveState] = React.useState<LiveJobsState | null>(null);
  const sessionIdRef = React.useRef<string | null>(sessionId);
  sessionIdRef.current = sessionId;

  const hasJobsParam = jobs !== undefined;
  const activeKey = hasJobsParam ? activeJobSnapshotKey(jobs) : null;
  const activeKeyRef = React.useRef<string | null>(activeKey);
  activeKeyRef.current = activeKey;
  const requestSeqRef = React.useRef(0);

  const liveJobIds =
    sessionId !== null && liveState !== null && liveState.sessionId === sessionId
      ? liveState.ids
      : null;
  const reconciledForKey =
    !hasJobsParam ||
    (liveState !== null &&
      liveState.sessionId === sessionId &&
      liveState.activeKey === activeKey);

  const refresh = React.useCallback(() => {
    const targetSessionId = sessionIdRef.current;
    const targetKey = activeKeyRef.current;
    if (targetSessionId === null) return;
    const seq = ++requestSeqRef.current;
    void ipc
      .conversationSessionJobs(targetSessionId)
      .then((roster) => {
        if (sessionIdRef.current !== targetSessionId || seq !== requestSeqRef.current) return;
        setLiveState({
          sessionId: targetSessionId,
          activeKey: targetKey,
          ids: new Set(roster.jobIds),
        });
      })
      .catch(() => {
        // 对账失败保留上一次结论：宁可多提示一次，也不要误判成没有任务。
      });
  }, []);

  const shouldFetchNow = sessionId !== null && (!hasJobsParam || activeKey !== '');
  React.useEffect(() => {
    if (sessionId === null) {
      requestSeqRef.current += 1;
      setLiveState(null);
      return undefined;
    }
    if (!shouldFetchNow) return undefined;
    refresh();
    return () => {
      requestSeqRef.current += 1;
    };
  }, [sessionId, shouldFetchNow, activeKey, reloadNonce, refresh]);

  const polling =
    sessionId !== null &&
    (hasJobsParam ? shouldPollLiveJobs(jobs, liveJobIds, reconciledForKey) : true);

  React.useEffect(() => {
    if (!polling) return undefined;
    const timer = window.setInterval(refresh, JOB_ROSTER_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [polling, sessionId, activeKey, refresh]);

  return liveJobIds;
}
