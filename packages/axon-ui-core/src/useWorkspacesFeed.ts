import { useCallback, useEffect, useRef, useState } from 'react';

import * as ipc from './ipc';
import type { WorkspaceItem } from './types';

/*
 * 工作区与会话清单的唯一读取点。
 *
 * 会话可能由其它渠道产生（例如 TUI 新开一条），界面必须能自己发现，因此有一条静默
 * 轮询。这条轮询此前在侧栏里也有一份：同一份列表每 15 秒被读两次，两边的失败结论还
 * 可能一先一后。现在取数、轮询与失败结论都收在这里，外壳持有、侧栏消费。
 *
 * 失败分两档：轮询与首读静默（连接问题由统一探活呈现），只有用户主动点重试时
 * 才把结论挂出来，因此 return 的失败原因只给重试路径用。
 */

export interface WorkspacesFeedOptions {
  /** 当前是否已连上：未连上时不发请求，等连接结论落地。 */
  connected: () => boolean;
  /** 需要立即重读的外部变化（选中会话、连接状态）；变化时补一次静默刷新。 */
  refreshOn: string;
  /** 静默轮询间隔。 */
  intervalMs: number;
}

export interface WorkspacesFeed {
  workspaces: WorkspaceItem[];
  /** 是否已经成功读过一次：连上但还没读到数据时给骨架而不是空态。 */
  loaded: boolean;
  /** 用户主动重试后的失败原因；轮询失败不进这里。 */
  error: string | null;
  /** 单次动作（新建、置顶、归档）返回的新清单写回这里。 */
  setWorkspaces: (list: WorkspaceItem[]) => void;
  /** 重新读取；返回失败原因，成功为空。 */
  retry: () => Promise<string | null>;
}

/** 判断两份工作区与会话清单快照是否内容完全一致（避免无变化轮询触发整树重渲染）。 */
export function sameWorkspacesSnapshot(
  left: readonly WorkspaceItem[],
  right: readonly WorkspaceItem[],
): boolean {
  if (left === right) return true;
  if (left.length !== right.length) return false;
  for (let i = 0; i < left.length; i += 1) {
    const a = left[i];
    const b = right[i];
    if (
      a.id !== b.id ||
      a.name !== b.name ||
      a.path !== b.path ||
      a.active !== b.active ||
      a.removable !== b.removable ||
      a.sessions.length !== b.sessions.length
    ) {
      return false;
    }
    for (let j = 0; j < a.sessions.length; j += 1) {
      const sa = a.sessions[j];
      const sb = b.sessions[j];
      if (
        sa.id !== sb.id ||
        sa.title !== sb.title ||
        sa.destination !== sb.destination ||
        sa.audience !== sb.audience ||
        sa.interaction_count !== sb.interaction_count ||
        sa.created_at !== sb.created_at ||
        sa.updated_at !== sb.updated_at ||
        sa.running !== sb.running ||
        sa.archived !== sb.archived ||
        sa.pinned !== sb.pinned ||
        sa.pending !== sb.pending ||
        sa.draft !== sb.draft ||
        sa.channel !== sb.channel ||
        sa.pending_question_count !== sb.pending_question_count
      ) {
        return false;
      }
    }
  }
  return true;
}

export function useWorkspacesFeed({
  connected,
  refreshOn,
  intervalMs,
}: WorkspacesFeedOptions): WorkspacesFeed {
  const [workspaces, setWorkspaces] = useState<WorkspaceItem[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** 连接结论与读取函数都经 ref 取当下值：它们换引用不该重启定时器。 */
  const connectedRef = useRef(connected);
  connectedRef.current = connected;
  /** 单飞并发锁：避免慢网关时 15s 轮询与手动刷新并发堆叠。 */
  const inFlightRef = useRef<Promise<string | null> | null>(null);
  /** 窗口隐藏至托盘时降频（跳过偶数拍），恢复可见时立刻补刷一次。 */
  const hiddenSkipRef = useRef(false);

  const load = useCallback(async (reportFailure: boolean): Promise<string | null> => {
    if (!connectedRef.current()) return null;
    if (inFlightRef.current !== null && !reportFailure) {
      return inFlightRef.current;
    }
    const task = (async (): Promise<string | null> => {
      try {
        const next = await ipc.fetchWorkspaces();
        setWorkspaces((previous) => (sameWorkspacesSnapshot(previous, next) ? previous : next));
        setLoaded(true);
        setError(null);
        return null;
      } catch (failure) {
        const message = failure instanceof Error ? failure.message : '读取工作区失败';
        if (reportFailure) setError(message);
        return message;
      }
    })();
    inFlightRef.current = task;
    try {
      return await task;
    } finally {
      if (inFlightRef.current === task) inFlightRef.current = null;
    }
  }, []);

  const refresh = useCallback(() => load(false), [load]);
  const retry = useCallback(() => load(true), [load]);
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;

  // 外部变化（选中会话、连接刚就绪）后补一次：静默，不动界面状态。
  useEffect(() => {
    void refreshRef.current();
  }, [refreshOn]);

  // 静默轮询：内容未变时不换数组引用（零重渲染），窗口隐藏时降频至 2x 间隔并在恢复可见时立即补刷。
  useEffect(() => {
    const timer = window.setInterval(() => {
      if (typeof document !== 'undefined' && document.hidden) {
        hiddenSkipRef.current = !hiddenSkipRef.current;
        if (hiddenSkipRef.current) return;
      }
      void refreshRef.current();
    }, intervalMs);
    const onVisibility = (): void => {
      if (typeof document !== 'undefined' && !document.hidden) {
        hiddenSkipRef.current = false;
        void refreshRef.current();
      }
    };
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', onVisibility);
    }
    return () => {
      window.clearInterval(timer);
      if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', onVisibility);
      }
    };
  }, [intervalMs]);

  return { workspaces, loaded, error, setWorkspaces, retry };
}
