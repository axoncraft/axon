import React from 'react';
import type { DesktopUpdateSnapshot, RestartReadiness } from '@axon/ui-core/types';
import {
  desktopUpdateCancel,
  desktopUpdateCheck,
  desktopUpdateDownload,
  desktopUpdateInspectRestart,
  desktopUpdateInstall,
  desktopUpdateState,
  listenDesktopUpdateState,
  listenOpenUpdateDialog,
} from '@axon/ui-core/updateIpc';

/*
 * 桌面端的版本更新事实。
 *
 * 权威状态机由 Rust 宿主持有，这里通过 Tauri 事件订阅最新快照，
 * 侧栏底部入口、更新弹窗与设置 › 关于共用这一份状态。
 */

export interface DesktopUpdateViewState {
  snapshot: DesktopUpdateSnapshot | null;
  dialogOpen: boolean;
  readiness: RestartReadiness | null;
  probingReadiness: boolean;
  submitting: boolean;
  commandError: string | null;
}

const INITIAL: DesktopUpdateViewState = {
  snapshot: null,
  dialogOpen: false,
  readiness: null,
  probingReadiness: false,
  submitting: false,
  commandError: null,
};

let state: DesktopUpdateViewState = INITIAL;
const listeners = new Set<() => void>();
let initialized = false;
let checkInFlight: Promise<void> | null = null;
let eventSeen = false;
let readinessGen = 0;
const unlistenFns: Array<() => void> = [];

function publish(next: DesktopUpdateViewState): void {
  state = next;
  for (const listener of listeners) listener();
}

function isInstallContext(snapshot: DesktopUpdateSnapshot): boolean {
  return (
    snapshot.phase === 'ready' ||
    (snapshot.phase === 'error' && snapshot.failedOperation === 'install')
  );
}

function updateSnapshot(snapshot: DesktopUpdateSnapshot): void {
  const keepReadiness = isInstallContext(snapshot);
  publish({
    ...state,
    snapshot,
    readiness: keepReadiness ? state.readiness : null,
    commandError: null,
  });
  if (keepReadiness && state.dialogOpen) {
    void refreshRestartReadiness();
  }
}

/** 订阅更新状态，供 useSyncExternalStore 使用。 */
export function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** 读取当前快照。 */
export function snapshot(): DesktopUpdateViewState {
  return state;
}

/** 清理已注册的宿主事件监听（用于热更新或测试收尾）。 */
export function cleanupDesktopUpdateListeners(): void {
  while (unlistenFns.length > 0) {
    const unlisten = unlistenFns.pop();
    try {
      unlisten?.();
    } catch {
      // 忽略清理异常
    }
  }
  initialized = false;
  eventSeen = false;
}

/** 初始化事件订阅与首份状态同步；幂等，进程内只建立一次。 */
export function ensureUpdateChecked(): void {
  if (initialized) return;
  initialized = true;
  eventSeen = false;

  void (async () => {
    try {
      const [unlistenState, unlistenOpen] = await Promise.all([
        listenDesktopUpdateState((next) => {
          eventSeen = true;
          updateSnapshot(next);
        }),
        listenOpenUpdateDialog(() => {
          openUpdateDialog();
        }),
      ]);
      unlistenFns.push(unlistenState, unlistenOpen);
    } catch {
      // 浏览器非 Tauri 环境可能无事件通道
    }

    try {
      const initial = await desktopUpdateState();
      if (!eventSeen) {
        updateSnapshot(initial);
      }
    } catch {
      // 后台 5 秒调度器会在宿主侧自动完成首轮检测
    }
  })();
}

/** 触发一次更新检测；manual=false 时静默执行，manual=true 展示检测中与错误。 */
export function checkForUpdate(manual = true): Promise<void> {
  if (checkInFlight !== null) return checkInFlight;
  const curPhase = state.snapshot?.phase;
  if (
    curPhase === 'downloading' ||
    curPhase === 'verifying' ||
    curPhase === 'ready' ||
    curPhase === 'installing'
  ) {
    return Promise.resolve();
  }

  const prevSnapshot = state.snapshot;
  if (manual && prevSnapshot !== null) {
    publish({
      ...state,
      snapshot: { ...prevSnapshot, phase: 'checking', stageLabel: '正在检测更新…' },
      commandError: null,
    });
  }
  checkInFlight = desktopUpdateCheck(manual)
    .then((next) => {
      updateSnapshot(next);
    })
    .catch((failure: unknown) => {
      publish({
        ...state,
        snapshot: manual ? prevSnapshot : state.snapshot,
        commandError: failure instanceof Error ? failure.message : '检测更新失败',
      });
    })
    .finally(() => {
      checkInFlight = null;
    });
  return checkInFlight;
}

/** 打开更新详情与操作弹窗。 */
export function openUpdateDialog(): void {
  publish({ ...state, dialogOpen: true, commandError: null });
  if (state.snapshot === null) {
    void desktopUpdateState()
      .then((initial) => {
        if (state.snapshot === null) updateSnapshot(initial);
      })
      .catch(() => undefined);
    return;
  }
  if (isInstallContext(state.snapshot)) {
    void refreshRestartReadiness();
  }
}

/** 关闭更新弹窗（后台下载仍继续运行）。 */
export function closeUpdateDialog(): void {
  if (!state.dialogOpen) return;
  publish({ ...state, dialogOpen: false, commandError: null });
}

/** 开始后台下载并预装当前检出的新版本。 */
export async function startUpdateDownload(): Promise<void> {
  if (state.submitting) return;
  const version = state.snapshot?.targetVersion ?? '';
  if (version.length === 0) return;
  publish({ ...state, submitting: true, commandError: null });
  try {
    const next = await desktopUpdateDownload(version);
    updateSnapshot(next);
  } catch (failure: unknown) {
    publish({
      ...state,
      commandError: failure instanceof Error ? failure.message : '启动下载失败',
    });
  } finally {
    if (state.submitting) publish({ ...state, submitting: false });
  }
}

/** 取消正在进行的下载（保留断点文件）。 */
export async function cancelUpdateDownload(): Promise<void> {
  if (state.submitting) return;
  publish({ ...state, submitting: true });
  try {
    const next = await desktopUpdateCancel();
    updateSnapshot(next);
  } catch (failure: unknown) {
    publish({
      ...state,
      commandError: failure instanceof Error ? failure.message : '取消下载失败',
    });
  } finally {
    if (state.submitting) publish({ ...state, submitting: false });
  }
}

/** 重启前刷新活跃任务探查结论（丢弃过期乱序回包）。 */
export async function refreshRestartReadiness(): Promise<void> {
  const gen = ++readinessGen;
  publish({ ...state, probingReadiness: true });
  try {
    const readiness = await desktopUpdateInspectRestart();
    if (gen !== readinessGen) return;
    publish({ ...state, readiness, probingReadiness: false });
  } catch {
    if (gen !== readinessGen) return;
    publish({ ...state, readiness: null, probingReadiness: false });
  }
}

/** 切换版本树并重启到新版本。 */
export async function installUpdateAndRestart(forceStopActive: boolean): Promise<void> {
  if (state.submitting) return;
  const version = state.snapshot?.targetVersion ?? '';
  if (version.length === 0) return;
  publish({ ...state, submitting: true, commandError: null });
  try {
    await desktopUpdateInstall(version, forceStopActive);
  } catch (failure: unknown) {
    publish({
      ...state,
      commandError: failure instanceof Error ? failure.message : '重启更新失败',
    });
    if (state.snapshot && isInstallContext(state.snapshot)) {
      void refreshRestartReadiness();
    }
  } finally {
    if (state.submitting) publish({ ...state, submitting: false });
  }
}

/** 订阅更新事实的 React 接口。 */
export function useDesktopUpdate(): DesktopUpdateViewState {
  return React.useSyncExternalStore(subscribe, snapshot, snapshot);
}

/** 按选择器与自定义浅比较订阅切片，避免后台下载进度流引发无关组件无效重渲染。 */
export function useDesktopUpdateSelector<T>(
  selector: (view: DesktopUpdateViewState) => T,
  equals: (a: T, b: T) => boolean = Object.is,
): T {
  const selectorRef = React.useRef(selector);
  selectorRef.current = selector;
  const equalsRef = React.useRef(equals);
  equalsRef.current = equals;
  const cachedRef = React.useRef<{ initialized: boolean; value: T }>({
    initialized: false,
    value: undefined as T,
  });

  const getSlice = React.useCallback((): T => {
    const next = selectorRef.current(state);
    if (cachedRef.current.initialized && equalsRef.current(cachedRef.current.value, next)) {
      return cachedRef.current.value;
    }
    cachedRef.current = { initialized: true, value: next };
    return next;
  }, []);

  return React.useSyncExternalStore(subscribe, getSlice, getSlice);
}
