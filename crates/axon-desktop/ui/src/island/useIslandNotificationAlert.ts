import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import * as ipc from '@axon/ui-core/ipc';
import {
  installIslandCueUnlock,
  normalizeIslandSound,
  playIslandCue,
} from '@axon/ui-core/speech/islandCueAudio';
import type { IslandNotificationPayload, IslandNotificationSound } from '@axon/ui-core/types';
import type { IslandRecentNotice } from './IslandDrawer';

/** 同步测量灵动岛浮动面板或消息横幅真实高度（取 offsetHeight 避开入场 scale 缩放误差）。 */
export function useMeasuredIslandHeight(
  active: boolean,
  ref: React.RefObject<HTMLDivElement | null>,
  minHeight: number,
  maxHeight: number,
  rebindKey: string | number,
): number | null {
  const [measured, setMeasured] = useState<number | null>(null);
  useLayoutEffect(() => {
    if (!active) {
      setMeasured(null);
      return;
    }
    const node = ref.current;
    if (node === null) return;
    const measure = (): void => {
      const raw = Math.ceil(node.offsetHeight || node.getBoundingClientRect().height);
      const clamped = Math.max(minHeight, Math.min(maxHeight, raw));
      setMeasured((prev) => (prev === null || Math.abs(prev - clamped) >= 4 ? clamped : prev));
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, [active, maxHeight, minHeight, rebindKey, ref]);
  return measured;
}

/*
 * 独立灵动岛实时消息调度与音效 Hook。
 *
 * - 监听宿主定向推送的 `axon://island-notification`，按序号去重并驱动接收微动画；
 * - 折叠或贴边隐身态弹出紧凑消息横幅，悬停暂停 6.5s 自动收起计时，退场走 130ms 平滑淡缩；
 * - 展开态不强行打断当前抽屉或通话，同步刷新抽屉回执并触发内联微动画；
 * - 通话期自动静音防串音；若本窗 Web Audio 尚未解锁则委托主窗口播放同一套本地合成音效。
 */

export const ISLAND_ALERT_DURATION_MS = 6_500;
const ALERT_EXIT_MS = 130;

interface UseIslandNotificationAlertParams {
  enabled: boolean;
  expanded: boolean;
  hovered: boolean;
  sound: IslandNotificationSound | undefined;
  voiceActive: boolean;
  onNoticeReceived: (notice: IslandRecentNotice) => void;
}

export interface IslandNotificationAlertState {
  activeAlert: IslandNotificationPayload | null;
  alertExiting: boolean;
  dismissAlert: () => void;
}

function toRecentNotice(payload: IslandNotificationPayload): IslandRecentNotice {
  const status =
    payload.tone === 'danger'
      ? 'failed'
      : payload.tone === 'warning'
        ? 'interrupted'
        : 'completed';
  return {
    seq: payload.seq,
    status,
    title: payload.title,
    body: payload.body,
    sessionId: payload.sessionId ?? '',
    action: payload.action ?? null,
    settingsSection: payload.settingsSection ?? null,
  };
}

export function useIslandNotificationAlert({
  enabled,
  expanded,
  hovered,
  sound,
  voiceActive,
  onNoticeReceived,
}: UseIslandNotificationAlertParams): IslandNotificationAlertState {
  const [activeAlert, setActiveAlert] = useState<IslandNotificationPayload | null>(null);
  const [alertExiting, setAlertExiting] = useState(false);

  const enabledRef = useRef(enabled);
  enabledRef.current = enabled;
  const expandedRef = useRef(expanded);
  expandedRef.current = expanded;
  const soundRef = useRef<IslandNotificationSound>(normalizeIslandSound(sound));
  soundRef.current = normalizeIslandSound(sound);
  const voiceActiveRef = useRef(voiceActive);
  voiceActiveRef.current = voiceActive;
  const onNoticeReceivedRef = useRef(onNoticeReceived);
  onNoticeReceivedRef.current = onNoticeReceived;

  const lastSeqRef = useRef(0);
  const remainingMsRef = useRef(ISLAND_ALERT_DURATION_MS);
  const startedAtRef = useRef<number | null>(null);
  const autoTimerRef = useRef<number | null>(null);
  const exitTimerRef = useRef<number | null>(null);

  const clearTimers = useCallback(() => {
    if (autoTimerRef.current !== null) {
      window.clearTimeout(autoTimerRef.current);
      autoTimerRef.current = null;
    }
    if (exitTimerRef.current !== null) {
      window.clearTimeout(exitTimerRef.current);
      exitTimerRef.current = null;
    }
    startedAtRef.current = null;
  }, []);

  const dismissAlert = useCallback(() => {
    clearTimers();
    setActiveAlert((current) => {
      if (current === null) return null;
      setAlertExiting(true);
      exitTimerRef.current = window.setTimeout(() => {
        exitTimerRef.current = null;
        setActiveAlert(null);
        setAlertExiting(false);
      }, ALERT_EXIT_MS);
      return current;
    });
  }, [clearTimers]);

  /* 首次手势预解锁本窗 AudioContext。 */
  useEffect(() => installIslandCueUnlock(), []);

  /* 订阅宿主定向投递的灵动岛系统消息事件。 */
  useEffect(() => {
    let cancelled = false;
    let dispose: (() => void) | null = null;

    void ipc
      .listenIslandNotification((payload) => {
        if (cancelled || !enabledRef.current) return;
        const seq = typeof payload.seq === 'number' ? payload.seq : 0;
        if (seq > 0 && seq <= lastSeqRef.current) return;
        if (seq > 0) lastSeqRef.current = seq;

        if (payload.kind !== 'test') {
          onNoticeReceivedRef.current(toRecentNotice(payload));
        }

        const shouldPlaySound = payload.silent !== true && !voiceActiveRef.current;
        if (shouldPlaySound) {
          const targetSound = soundRef.current;
          if (targetSound !== 'off') {
            void playIslandCue(targetSound, payload.tone).then((result) => {
              if (!cancelled && !result.played && result.reason === 'suspended') {
                void ipc
                  .islandPlayAudioFallback({ sound: targetSound, tone: payload.tone })
                  .catch(() => undefined);
              }
            });
          }
        }

        // 抽屉已展开或免提通话中不强行切回紧凑消息横幅，避免打断输入与语音交互。
        if (!expandedRef.current && !voiceActiveRef.current) {
          clearTimers();
          remainingMsRef.current = ISLAND_ALERT_DURATION_MS;
          setAlertExiting(false);
          setActiveAlert(payload);
        }
      })
      .then((unlisten) => {
        if (cancelled) unlisten();
        else dispose = unlisten;
      })
      .catch(() => undefined);

    return () => {
      cancelled = true;
      dispose?.();
      clearTimers();
    };
  }, [clearTimers]);

  /* 展开抽屉、关闭灵动岛或进入免提通话时立即清场消息横幅。 */
  useEffect(() => {
    if (!enabled || expanded || voiceActive) {
      clearTimers();
      setActiveAlert(null);
      setAlertExiting(false);
    }
  }, [clearTimers, enabled, expanded, voiceActive]);

  /* 自动收起计时器：悬停期间暂停，移出后继续走完剩余时长。 */
  useEffect(() => {
    if (activeAlert === null || alertExiting) return;
    if (hovered) {
      if (autoTimerRef.current !== null) {
        window.clearTimeout(autoTimerRef.current);
        autoTimerRef.current = null;
      }
      if (startedAtRef.current !== null) {
        const elapsed = Date.now() - startedAtRef.current;
        remainingMsRef.current = Math.max(900, remainingMsRef.current - elapsed);
        startedAtRef.current = null;
      }
      return;
    }

    startedAtRef.current = Date.now();
    autoTimerRef.current = window.setTimeout(() => {
      autoTimerRef.current = null;
      startedAtRef.current = null;
      dismissAlert();
    }, remainingMsRef.current);

    return () => {
      if (autoTimerRef.current !== null) {
        window.clearTimeout(autoTimerRef.current);
        autoTimerRef.current = null;
      }
    };
  }, [activeAlert, alertExiting, dismissAlert, hovered]);

  return { activeAlert, alertExiting, dismissAlert };
}
