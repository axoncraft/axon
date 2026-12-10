import React from 'react';
import * as ipc from '@axon/ui-core/ipc';
import type { MobileUpdateProgress, UpdateCheck } from '@axon/ui-core/types';
import {
  listenMobileUpdateProgress,
  mobileCanInstallPackages,
  mobileUpdateCancel,
  mobileUpdateDownload,
  mobileUpdateInstallStatus,
} from '@axon/ui-core/updateIpc';
import { registerForegroundHandler, registerOpenUpdateHandler } from '../layout/nativeBridge';

/*
 * 移动端的版本更新状态机。
 *
 * 判据与桌面端同源：启动自动检测一次，抽屉入口、底部确认层与关于页共用同一份状态。
 * 下载支持优先直连 GitHub、失败或用户开启「经主机代理下载」时自动切换至已配对
 * Daemon 网关代理；下载完成后在权限不足时引导跳转系统设置，回到前台自动续接安装。
 */

const SKIPPED_VERSION_KEY = 'axon.mobile.skippedUpdateVersion';
const PREFER_PROXY_KEY = 'axon.mobile.preferProxyUpdate';
/** 自动检查的节流窗口：6 小时。GitHub 匿名 API 每小时只有 60 次，重开 App 不该每次都打。 */
const AUTO_CHECK_INTERVAL_MS = 6 * 60 * 60 * 1000;
const LAST_CHECKED_AT_KEY = 'axon.mobile.lastUpdateCheckedAt';

/** 移动端更新阶段。 */
export type MobileUpdatePhase =
  | 'idle'
  | 'checking'
  | 'available'
  | 'downloading'
  | 'verifying'
  | 'ready'
  | 'waiting_permission'
  | 'installing'
  | 'error';

/** 一份移动端更新事实。 */
export interface MobileUpdateState {
  phase: MobileUpdatePhase;
  result: UpdateCheck | null;
  error: string | null;
  acting: string | null;
  cancelling: boolean;
  promptOpen: boolean;
  downloadedBytes: number;
  totalBytes: number;
  percent: number;
  speedBps: number;
  source: 'direct' | 'proxy' | 'cache' | '';
  downloadedPath: string | null;
  preferProxy: boolean;
  skippedVersion: string | null;
}

function readStoredString(key: string): string | null {
  try {
    if (typeof localStorage === 'undefined') return null;
    const raw = localStorage.getItem(key);
    return raw !== null && raw.length > 0 ? raw : null;
  } catch {
    return null;
  }
}

function readStoredBool(key: string): boolean {
  try {
    if (typeof localStorage === 'undefined') return false;
    return localStorage.getItem(key) === 'true';
  } catch {
    return false;
  }
}

function writeStoredString(key: string, value: string | null): void {
  try {
    if (typeof localStorage === 'undefined') return;
    if (value === null || value.length === 0) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    // 忽略受限存储异常
  }
}

function readStoredNumber(key: string): number | null {
  const raw = readStoredString(key);
  if (raw === null) return null;
  const value = Number(raw);
  return Number.isFinite(value) ? value : null;
}

function writeStoredNumber(key: string, value: number): void {
  writeStoredString(key, String(value));
}

const INITIAL: MobileUpdateState = {
  phase: 'idle',
  result: null,
  error: null,
  acting: null,
  cancelling: false,
  promptOpen: false,
  downloadedBytes: 0,
  totalBytes: 0,
  percent: 0,
  speedBps: 0,
  source: '',
  downloadedPath: null,
  preferProxy: readStoredBool(PREFER_PROXY_KEY),
  skippedVersion: readStoredString(SKIPPED_VERSION_KEY),
};

let state: MobileUpdateState = INITIAL;
const listeners = new Set<() => void>();
let inFlight: Promise<void> | null = null;
let actionInFlight: Promise<void> | null = null;
let pendingRetryProxy: boolean | undefined;
let lastCheckedAt: number | null = null;
let bridgeWired = false;
const cleanupHandlers: Array<() => void> = [];

function publish(next: MobileUpdateState): void {
  state = next;
  for (const listener of listeners) listener();
}

function normalizeTag(value: string): string {
  return value.trim().replace(/^v/, '');
}

/** 该版本是否被用户手动跳过（抽屉角标隐藏，但关于页仍可手动更新）。 */
export function isVersionSkipped(result: UpdateCheck | null, skippedVersion: string | null): boolean {
  if (result === null || !result.update_available || skippedVersion === null) return false;
  return normalizeTag(result.latest) === normalizeTag(skippedVersion);
}

/** 清理全局原生事件订阅（用于测试或热重载收尾）。 */
export function cleanupMobileUpdateListeners(): void {
  while (cleanupHandlers.length > 0) {
    const off = cleanupHandlers.pop();
    try {
      off?.();
    } catch {
      // 忽略清理异常
    }
  }
  bridgeWired = false;
}

function wireNativeListeners(): void {
  if (bridgeWired) return;
  bridgeWired = true;

  void listenMobileUpdateProgress((progress: MobileUpdateProgress) => {
    if (progress.phase === 'downloading') {
      if (state.cancelling) return;
      publish({
        ...state,
        phase: 'downloading',
        acting: `正在下载 ${progress.percent}%`,
        downloadedBytes: progress.downloadedBytes,
        totalBytes: progress.totalBytes,
        percent: progress.percent,
        speedBps: progress.speedBps,
        source: progress.source,
        error: null,
      });
    } else if (progress.phase === 'verifying') {
      if (state.cancelling) return;
      publish({
        ...state,
        phase: 'verifying',
        acting: '正在校验安装包…',
        downloadedBytes: progress.downloadedBytes,
        totalBytes: progress.totalBytes,
        percent: 100,
        speedBps: 0,
        source: progress.source,
      });
    } else if (progress.phase === 'ready') {
      publish({
        ...state,
        phase: 'ready',
        acting: null,
        cancelling: false,
        downloadedBytes: progress.downloadedBytes,
        totalBytes: progress.totalBytes,
        percent: 100,
        speedBps: 0,
        source: progress.source,
        downloadedPath: progress.localPath || state.downloadedPath,
        error: null,
      });
    } else if (progress.phase === 'cancelled') {
      publish({
        ...state,
        phase: state.result?.update_available ? 'available' : 'idle',
        acting: null,
        speedBps: 0,
      });
    } else if (progress.phase === 'error') {
      publish({
        ...state,
        phase: 'error',
        acting: null,
        cancelling: false,
        speedBps: 0,
        error: progress.error || '更新失败',
      });
    }
  })
    .then((unlisten) => {
      cleanupHandlers.push(unlisten);
    })
    .catch(() => undefined);

  const handleForeground = (): void => {
    if (
      state.phase !== 'waiting_permission' ||
      state.downloadedPath === null ||
      actionInFlight !== null
    ) {
      return;
    }
    void mobileCanInstallPackages()
      .then((granted) => {
        if (
          granted &&
          state.phase === 'waiting_permission' &&
          state.downloadedPath !== null &&
          actionInFlight === null
        ) {
          void installUpdate();
        }
      })
      .catch(() => undefined);
  };

  cleanupHandlers.push(registerForegroundHandler(handleForeground));
  cleanupHandlers.push(
    registerOpenUpdateHandler(() => {
      openUpdatePrompt();
    }),
  );
  if (typeof document !== 'undefined') {
    const onVisibility = (): void => {
      if (document.visibilityState === 'visible') handleForeground();
    };
    document.addEventListener('visibilitychange', onVisibility);
    cleanupHandlers.push(() => document.removeEventListener('visibilitychange', onVisibility));
  }
}

/** 订阅更新事实，供 useSyncExternalStore 使用。 */
export function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** 当前快照。 */
export function snapshot(): MobileUpdateState {
  return state;
}

/** 检测一次更新。 */
export function checkForUpdate(): Promise<void> {
  wireNativeListeners();
  if (inFlight !== null) return inFlight;
  if (
    state.phase === 'downloading' ||
    state.phase === 'verifying' ||
    state.phase === 'installing' ||
    state.cancelling
  ) {
    return Promise.resolve();
  }
  publish({ ...state, phase: 'checking', error: null });
  inFlight = ipc
    .checkUpdate()
    .then((result) => {
      const nextPhase: MobileUpdatePhase = result.error.length > 0
        ? 'error'
        : result.update_available
          ? 'available'
          : 'idle';
      // 只有拿到可信结果才记账：失败或服务端报错时留空，下次回前台还能立刻重试。
      if (result.error.length === 0) {
        lastCheckedAt = Date.now();
        writeStoredNumber(LAST_CHECKED_AT_KEY, lastCheckedAt);
      }
      publish({
        ...state,
        phase: nextPhase,
        result,
        totalBytes: result.asset_size ?? 0,
        error: result.error.length > 0 ? result.error : null,
      });
    })
    .catch((failure: unknown) => {
      publish({
        ...state,
        phase: 'error',
        result: null,
        error: failure instanceof Error ? failure.message : '检测更新失败',
      });
    })
    .finally(() => {
      inFlight = null;
    });
  return inFlight;
}

/** 启动与回到前台时自动检测；距上次成功检测不足 6 小时则跳过，避免打爆匿名 API 限流。 */
export function ensureUpdateChecked(): void {
  wireNativeListeners();
  if (lastCheckedAt === null) lastCheckedAt = readStoredNumber(LAST_CHECKED_AT_KEY);
  if (lastCheckedAt !== null && Date.now() - lastCheckedAt < AUTO_CHECK_INTERVAL_MS) return;
  void checkForUpdate();
}

/** 打开确认/进度底部弹层。 */
export function openUpdatePrompt(): void {
  if (state.result === null || !state.result.update_available) return;
  publish({ ...state, promptOpen: true, error: null });
}

/** 关闭确认层（下载期间关闭不中断后台下载）。 */
export function closeUpdatePrompt(): void {
  if (!state.promptOpen) return;
  publish({ ...state, promptOpen: false });
}

/** 切换是否优先经已配对主机代理下载。 */
export function setPreferProxy(preferProxy: boolean): void {
  writeStoredString(PREFER_PROXY_KEY, preferProxy ? 'true' : null);
  publish({ ...state, preferProxy });
}

/** 跳过当前发现的新版本（仅隐藏侧栏提醒，关于页仍可查看）。 */
export function skipCurrentVersion(): void {
  const ver = state.result?.latest ?? '';
  if (ver.length === 0) return;
  writeStoredString(SKIPPED_VERSION_KEY, ver);
  publish({ ...state, skippedVersion: ver, promptOpen: false });
}

async function triggerApkInstall(path: string): Promise<void> {
  publish({ ...state, phase: 'installing', acting: '正在拉起系统安装器…', error: null });
  const outcome = await mobileUpdateInstallStatus(path);
  if (outcome.status === 'launched') {
    publish({ ...state, phase: 'ready', acting: null, error: null });
    return;
  }
  if (outcome.status === 'permission_required') {
    publish({
      ...state,
      phase: 'waiting_permission',
      acting: null,
      error: outcome.message,
      promptOpen: true,
    });
    return;
  }
  publish({
    ...state,
    phase: 'error',
    acting: null,
    error: outcome.message,
  });
}

/** 下载 APK 并拉起系统安装器（已下载完成或待授权时直接拉起安装）。 */
export function installUpdate(overridePreferProxy?: boolean): Promise<void> {
  wireNativeListeners();
  if (state.cancelling) {
    if (overridePreferProxy !== undefined) {
      pendingRetryProxy = overridePreferProxy;
    }
    return actionInFlight ?? Promise.resolve();
  }
  if (actionInFlight !== null) return actionInFlight;
  if (
    (state.phase === 'ready' || state.phase === 'waiting_permission') &&
    state.downloadedPath !== null
  ) {
    actionInFlight = triggerApkInstall(state.downloadedPath)
      .catch((failure: unknown) => {
        publish({
          ...state,
          phase: 'error',
          acting: null,
          error: failure instanceof Error ? failure.message : '安装失败',
        });
      })
      .finally(() => {
        actionInFlight = null;
      });
    return actionInFlight;
  }
  const result = state.result;
  const url = result?.download_url ?? '';
  const preferProxy = overridePreferProxy ?? state.preferProxy;
  if (url.length === 0 && !preferProxy) {
    publish({
      ...state,
      phase: 'error',
      acting: null,
      error: '这次发布没有可安装的 APK 资产',
    });
    return Promise.resolve();
  }
  publish({
    ...state,
    phase: 'downloading',
    acting: '正在准备下载…',
    cancelling: false,
    downloadedBytes: 0,
    totalBytes: result?.asset_size ?? 0,
    percent: 0,
    speedBps: 0,
    error: null,
  });
  actionInFlight = mobileUpdateDownload({
    url,
    version: result?.latest ?? '',
    expectedSha256: result?.asset_sha256 ?? '',
    preferProxy,
  })
    .then((localPath) => {
      publish({ ...state, downloadedPath: localPath, phase: 'ready', acting: null });
      return triggerApkInstall(localPath);
    })
    .catch((failure: unknown) => {
      const message = failure instanceof Error ? failure.message : '更新失败';
      const cancelled = message.includes('已取消');
      publish({
        ...state,
        phase: cancelled ? 'available' : 'error',
        acting: null,
        speedBps: 0,
        error: cancelled ? null : message,
      });
    })
    .finally(() => {
      actionInFlight = null;
      if (state.cancelling) {
        const queuedProxy = pendingRetryProxy;
        pendingRetryProxy = undefined;
        publish({ ...state, cancelling: false });
        if (queuedProxy !== undefined) {
          void installUpdate(queuedProxy);
        }
      }
    });
  return actionInFlight;
}

/** 取消正在进行的下载（保留断点文件）。 */
export async function cancelMobileUpdateDownload(): Promise<void> {
  if (state.cancelling) return;
  pendingRetryProxy = undefined;
  publish({
    ...state,
    cancelling: actionInFlight !== null,
    acting: actionInFlight !== null ? '正在取消下载…' : null,
    speedBps: 0,
  });
  await mobileUpdateCancel().catch(() => undefined);
  if (actionInFlight === null) {
    publish({
      ...state,
      cancelling: false,
      phase: state.result?.update_available ? 'available' : 'idle',
      acting: null,
      speedBps: 0,
    });
  }
}

/** 订阅更新事实的 React 接口。 */
export function useMobileUpdate(): MobileUpdateState {
  return React.useSyncExternalStore(subscribe, snapshot, snapshot);
}
