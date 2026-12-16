import * as React from 'react';
import type { VoiceDockControls } from '@axon/ui-core/components/conversation/useVoiceDockBridge';

/*
 * 移动端通话控制态与静音/计时轻仓库。
 *
 * 与 callStream 独立分仓：保持 callStream 既有 `{ lines, draft, phase }` 契约不变，
 * 让通话页与 App 内随身微岛直接订阅静音状态、开播时刻与真实语音控制句柄，
 * 避免切换静音或最小化通话时重渲染整棵工作台树。
 */

export interface CallControlSnapshot {
  /** 当前麦克风是否处于静音态。 */
  muted: boolean;
  /** 本通语音通话开始的毫秒时间戳；未通话时为 null。 */
  startedAtMs: number | null;
  /** 起呼准备中（权限弹窗、运行时探活或建会话在途），防止守护器过早收线。 */
  starting: boolean;
}

let snapshot: CallControlSnapshot = { muted: false, startedAtMs: null, starting: false };
let version = 0;
let activeControls: VoiceDockControls | null = null;
const listeners = new Set<() => void>();

function emit(next: CallControlSnapshot): void {
  if (
    snapshot.muted === next.muted &&
    snapshot.startedAtMs === next.startedAtMs &&
    snapshot.starting === next.starting
  ) {
    return;
  }
  snapshot = next;
  version += 1;
  for (const listener of listeners) listener();
}

export function subscribeCallControls(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function readVersion(): number {
  return version;
}

export function getCallControlSnapshot(): CallControlSnapshot {
  return snapshot;
}

/** 同步麦克风静音状态（由 InputDock 语音桥回写）。 */
export function setCallMuted(muted: boolean): void {
  emit({ ...snapshot, muted });
}

/** 同步起呼准备态（授权确认、运行时探测或建会话在途）。 */
export function setCallStarting(starting: boolean): void {
  emit({ ...snapshot, starting });
}

/** 标记本通语音开始（仅在尚未记录开播时刻时写入，收成微岛再还原不重置计时）。 */
export function markCallStarted(nowMs: number = Date.now()): void {
  if (snapshot.startedAtMs !== null) return;
  emit({ ...snapshot, startedAtMs: nowMs });
}

/** 挂断收线时复位静音、起呼准备态与开播时刻。 */
export function resetCallControlState(): void {
  emit({ muted: false, startedAtMs: null, starting: false });
}

/** 注册或注销当前活跃输入坞的语音控制句柄。 */
export function setCallControls(controls: VoiceDockControls | null): void {
  activeControls = controls;
}

/** 播报中显式打断当前朗读。 */
export function triggerCallInterrupt(): void {
  activeControls?.interrupt();
}

/** 切换通话麦克风静音。 */
export function triggerCallToggleMute(): void {
  activeControls?.toggleMute();
}

/** 聆听期已有实时转写时主动提交当前句。 */
export function triggerCallCommitUtterance(): void {
  activeControls?.commitUtterance();
}

/** 订阅静音状态与开播时间戳。 */
export function useCallControlSnapshot(): CallControlSnapshot {
  const liveVersion = React.useSyncExternalStore(
    subscribeCallControls,
    readVersion,
    readVersion,
  );
  return React.useMemo(() => getCallControlSnapshot(), [liveVersion]);
}
