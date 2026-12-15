import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import * as ipc from '@axon/ui-core/ipc';
import type { IslandRuntimeSyncState, IslandWakeCallPayload } from '@axon/ui-core/ipcPreferences';
import { listenSessionActivity } from '@axon/ui-core/sessionEvents';
import { applyTheme, cachedTheme, currentTheme, normalizeThemeId } from '@axon/ui-core/theme';
import {
  ensurePersonaProfileLoaded,
  invalidatePersonaProfileCache,
  usePersonaProfile,
} from '@axon/ui-core/personaAssets';
import { useComposerVoice } from '@axon/ui-core/components/conversation/useComposerVoice';
import { startWakeWordListener, type WakeListenerStatus } from '@axon/ui-core/speech/wakeWord';
import type { IslandNotificationPayload, IslandPreferences } from '@axon/ui-core/types';
import { installDesktopGuards } from '../desktopGuards';
import { IslandAlertCard } from './IslandAlertCard';
import { IslandPill } from './IslandPill';
import {
  useIslandNotificationAlert,
  useMeasuredIslandHeight,
} from './useIslandNotificationAlert';
import {
  IslandDrawer,
  type IslandDrawerTab,
  type IslandRecentNotice,
} from './IslandDrawer';
import { useIslandDrawerActions } from './useIslandDrawerActions';
import {
  DEFAULT_ISLAND_PREFS,
  EMPTY_ISLAND_SYNC_STATE,
  deriveIslandMood,
  derivePillStatusLine,
  deriveVerticalShortLabel,
  pickWorkspaceSessionTarget,
  resolveActiveIslandTarget,
  shouldTuckIsland,
  type ResolvedSessionTarget,
} from './islandModel';

/*
 * 独立系统级桌面灵动岛应用根（加载自 `index.html?surface=island`）。
 *
 * 独立于主窗口运行，主窗口收进托盘后依然常驻桌面：
 * - 首帧完成主题校正后调用 `islandNotifyReady` 静默显现并消费冷启唤醒载荷；
 * - 展开态经 `useLayoutEffect` + `ResizeObserver` 先量高再向宿主上报外框，消除展开二次跳动；
 * - 折叠态胶囊与展开态面板均支持外部文件拖放，拖到胶囊上即自动展开并暂存附件；
 * - 实时感知主窗口语音通话归属（`voiceOwner`），主窗通话期自动暂停唤醒监听杜绝抢麦与误杀；
 * - 灵动岛被关闭隐藏时立即收口自身通话与动效，确保待机/隐藏零资源泄漏。
 */

const AUTO_SLEEP_INITIAL_MS = 1_200;
const AUTO_SLEEP_LEAVE_MS = 650;
const MAIN_FOCUS_TUCK_MS = 120;
const MIN_MEASURED_HEIGHT = 220;
const MAX_MEASURED_HEIGHT = 540;
const MIN_ALERT_HEIGHT = 68;
const MAX_ALERT_HEIGHT = 132;

export const CompanionIslandApp: React.FC = () => {
  const persona = usePersonaProfile();
  const [prefs, setPrefs] = useState<IslandPreferences>(DEFAULT_ISLAND_PREFS);
  const [syncState, setSyncState] = useState<IslandRuntimeSyncState>(EMPTY_ISLAND_SYNC_STATE);
  const [expanded, setExpanded] = useState(false);
  const [tab, setTab] = useState<IslandDrawerTab>('chat');
  const [hovered, setHovered] = useState(false);
  const [tucked, setTucked] = useState(false);
  const [dragOver, setDragOver] = useState(false);
  const [hasDraft, setHasDraft] = useState(false);
  const [interrupting, setInterrupting] = useState(false);
  const [recentNotice, setRecentNotice] = useState<IslandRecentNotice | null>(null);
  const [lastWakeWord, setLastWakeWord] = useState<string | null>(null);
  const [voiceOwner, setVoiceOwner] = useState<string | null>(null);
  const [wakeStatus, setWakeStatus] = useState<WakeListenerStatus>({
    state: 'off',
    engine: 'none',
    detail: '未开启语音唤醒',
  });
  const [fallbackTarget, setFallbackTarget] = useState<ResolvedSessionTarget | null>(null);

  const drawerRef = useRef<HTMLDivElement | null>(null);
  const alertRef = useRef<HTMLDivElement | null>(null);
  const dragDepthRef = useRef(0);
  const hadHoverRef = useRef(false);
  const lastHandledWakeSeqRef = useRef(0);
  const lastReportedSurfaceRef = useRef('');
  const hydrationRef = useRef<Promise<void>>(Promise.resolve());

  /* 主窗口切换工作区或进入真实会话后立即失效旧兜底目标，防止错发到旧工作区。 */
  useEffect(() => {
    setFallbackTarget((prev) => {
      if (prev === null) return null;
      if (syncState.sessionId !== null) return null;
      if (syncState.workspaceId !== null && prev.workspaceId !== syncState.workspaceId) return null;
      return prev;
    });
  }, [syncState.sessionId, syncState.workspaceId]);

  const activeTarget = resolveActiveIslandTarget(syncState, fallbackTarget);
  const activeWorkspaceId = activeTarget?.workspaceId ?? syncState.workspaceId ?? null;
  const activeSessionId = activeTarget?.sessionId ?? '';
  const activeDestination = activeTarget?.destination ?? '';

  /* 确保任何工作区目标在首屏或主窗隐藏时都可解析；优先复用当前工作区既有会话，按需创建。 */
  const resolveSessionTarget = useCallback(
    async (createIfMissing: boolean) => {
      const resolvedNow = resolveActiveIslandTarget(syncState, fallbackTarget);
      if (resolvedNow !== null) {
        return {
          workspaceId: resolvedNow.workspaceId,
          sessionId: resolvedNow.sessionId,
          replyDestination: resolvedNow.destination,
        };
      }
      const workspaces = await ipc.fetchWorkspaces();
      const { workspace, existing } = pickWorkspaceSessionTarget(workspaces, syncState.workspaceId);
      if (existing !== null) {
        setFallbackTarget(existing);
        return {
          workspaceId: existing.workspaceId,
          sessionId: existing.sessionId,
          replyDestination: existing.destination,
        };
      }
      if (!createIfMissing) return null;
      if (workspace === null) {
        throw new Error('请先在主窗口添加至少一个工作区');
      }
      const createdResult = await ipc.createSession(workspace.id);
      const createdWs = createdResult.sessions.find((item) => item.id === workspace.id);
      const created =
        createdWs?.sessions.find((item) => item.id === createdResult.sessionId) ??
        createdWs?.sessions[0];
      if (created === undefined) {
        throw new Error('无法为灵动岛创建会话');
      }
      const resolved: ResolvedSessionTarget = {
        workspaceId: workspace.id,
        sessionId: created.id,
        destination: created.destination,
      };
      setFallbackTarget(resolved);
      void ipc.islandNotifySessionChanged(created.id).catch(() => undefined);
      return {
        workspaceId: resolved.workspaceId,
        sessionId: resolved.sessionId,
        replyDestination: resolved.destination,
      };
    },
    [fallbackTarget, syncState],
  );

  const ensureTargetSession = useCallback(async () => {
    const target = await resolveSessionTarget(true);
    if (target === null) throw new Error('无法解析灵动岛目标会话');
    return target;
  }, [resolveSessionTarget]);

  const revealChatDrawer = useCallback(() => {
    setTucked(false);
    setTab('chat');
    setExpanded(true);
  }, []);

  const clearRecentNotice = useCallback(() => setRecentNotice(null), []);
  const clearPendingQuestion = useCallback((callId: string) => {
    setSyncState((prev) =>
      prev.pendingQuestion?.callId === callId ? { ...prev, pendingQuestion: null } : prev,
    );
  }, []);

  const {
    stagedFiles,
    submitting,
    answering,
    feedback,
    error,
    pickingFilesRef,
    removeFile,
    handleDropFiles,
    handlePickFiles,
    handleSubmitPrompt,
    handleAnswerQuestion,
  } = useIslandDrawerActions({
    pendingQuestion: syncState.pendingQuestion,
    ensureTargetSession,
    onRevealChatDrawer: revealChatDrawer,
    onClearRecentNotice: clearRecentNotice,
    onClearPendingQuestion: clearPendingQuestion,
  });

  /* 唤醒词 VAD 校验专用：仅复用已有未归档会话，绝不因环境杂音凭空创建空会话。 */
  const resolveWakeTargetRef = useRef(() => resolveSessionTarget(false));
  resolveWakeTargetRef.current = () => resolveSessionTarget(false);

  const voice = useComposerVoice({
    enabled: syncState.gatewayAvailable && prefs.enabled,
    workspaceId: activeWorkspaceId,
    replyDestination: activeDestination,
    sessionId: activeSessionId,
    text: '',
    commit: () => undefined,
    mode: 'conversation',
    readAloud: true,
    keepAliveOnBlur: true,
    ensureSession: ensureTargetSession,
    onTurn: (_interactionId, _utterance, targetSessionId) => {
      void ipc.islandNotifySessionChanged(targetSessionId ?? null).catch(() => undefined);
    },
  });

  const voiceRef = useRef(voice);
  voiceRef.current = voice;

  /* 独立灵动岛窗口同样压制浏览器右键菜单、刷新、打印与生产 DevTools，保持原生桌面质感。 */
  useEffect(() => installDesktopGuards(), []);

  /* 灵动岛被关闭隐藏时立即结束本窗免提通话并收起面板，防止隐藏窗口持续占麦。 */
  useEffect(() => {
    if (prefs.enabled) return;
    setExpanded(false);
    setTucked(false);
    if (voiceRef.current.phase !== 'idle') {
      voiceRef.current.cancel();
    }
  }, [prefs.enabled]);

  const activateWakeCall = useCallback((payload: IslandWakeCallPayload | null) => {
    if (payload === null) return;
    const seq = typeof payload.seq === 'number' ? payload.seq : 0;
    if (seq > 0 && seq <= lastHandledWakeSeqRef.current) return;
    if (seq > 0) lastHandledWakeSeqRef.current = seq;
    const word = (payload.wakeWord ?? '').trim();
    setLastWakeWord(word.length > 0 ? word : null);
    setTucked(false);
    setExpanded(true);
    setTab('call');
    // 等待冷启状态水合与语音事件监听注册完成，再启动通话，杜绝冷启试唤丢帧。
    void hydrationRef.current.finally(() => {
      window.setTimeout(() => {
        if (voiceRef.current.phase === 'idle') {
          voiceRef.current.toggle();
        }
      }, 30);
    });
  }, []);

  /* 向宿主同步灵动岛语音活跃态，避免主窗收进托盘时误挂断免提通话。 */
  useEffect(() => {
    const active = voice.phase !== 'idle';
    void ipc.islandSetVoiceActive(active).catch(() => undefined);
    return () => {
      if (active) void ipc.islandSetVoiceActive(false).catch(() => undefined);
    };
  }, [voice.phase]);

  /* 向「设置 › 系统设置」广播语音唤醒监听器的实时状态。 */
  useEffect(() => {
    void ipc.islandSyncWakeStatus(wakeStatus).catch(() => undefined);
  }, [wakeStatus]);

  /* 主题、偏好、运行态摘要、唤醒、语音归属、人格刷新与轮次完成通知订阅 + 单次合并首帧水合。 */
  useEffect(() => {
    let cancelled = false;
    const hydrate = async (): Promise<void> => {
      const [prefResult, stateResult, ownerResult] = await Promise.all([
        ipc.desktopPreferences().catch(() => null),
        ipc.islandGetState().catch(() => null),
        ipc.voiceActiveOwner().catch(() => null),
      ]);
      if (cancelled) return;
      if (prefResult !== null) {
        const theme = normalizeThemeId(prefResult.theme);
        if (cachedTheme() !== theme || currentTheme() !== theme) applyTheme(theme);
        if (prefResult.island !== undefined) setPrefs(prefResult.island);
      }
      if (stateResult !== null && typeof stateResult === 'object') {
        setSyncState((prev) => ({ ...prev, ...stateResult }));
      }
      setVoiceOwner(typeof ownerResult === 'string' ? ownerResult : null);
      const pendingWake = await ipc.islandNotifyReady().catch(() => null);
      if (!cancelled && pendingWake !== null) {
        activateWakeCall(pendingWake);
      }
    };
    hydrationRef.current = hydrate();

    const disposers: (() => void)[] = [];
    const register = (promise: Promise<() => void>): void => {
      void promise
        .then((dispose) => {
          if (cancelled) dispose();
          else disposers.push(dispose);
        })
        .catch(() => undefined);
    };

    register(ipc.listenThemeChanged((theme) => applyTheme(theme)));
    register(
      ipc.listenIslandPreferencesChanged((next) => {
        if (!cancelled) setPrefs(next);
      }),
    );
    register(
      ipc.listenIslandState((next) => {
        if (!cancelled) setSyncState(next);
      }),
    );
    register(
      ipc.listenIslandWakeCall((payload) => {
        if (!cancelled) activateWakeCall(payload);
      }),
    );
    register(
      ipc.listenVoiceOwnerChanged((owner) => {
        if (!cancelled) setVoiceOwner(owner);
      }),
    );
    register(
      ipc.listenPersonaUpdated(() => {
        if (cancelled) return;
        invalidatePersonaProfileCache();
        void ensurePersonaProfileLoaded(true);
      }),
    );
    register(
      listenSessionActivity((activity) => {
        if (cancelled) return;
        if (
          activity.status === 'completed' ||
          activity.status === 'failed' ||
          activity.status === 'interrupted'
        ) {
          setRecentNotice({
            status: activity.status,
            title: activity.title || '会话已更新',
            sessionId: activity.sessionId,
          });
        }
      }),
    );

    return () => {
      cancelled = true;
      for (const dispose of disposers) dispose();
    };
  }, [activateWakeCall]);

  /* 按内容稳定化唤醒词数组引用：拖拽/换边等无关偏好更新绝不重启麦克风监听。 */
  const wakeWordsKey = prefs.wakeWords.join('\n');
  const stableWakeWords = useMemo(
    () => (wakeWordsKey.length > 0 ? wakeWordsKey.split('\n') : []),
    [wakeWordsKey],
  );

  /* 仅当主窗口持有语音会话时才暂停唤醒监听：绝不把本窗自身 VAD 校验的 voiceOwner 当成冲突！ */
  const mainVoiceBusy = voiceOwner === 'main';

  /* 语音唤醒词监听：灵动岛开启且主窗/本窗均未通话时守护；任一窗口通话中立即让出麦克风。 */
  useEffect(() => {
    if (!prefs.enabled || !prefs.wakeWordEnabled || stableWakeWords.length === 0) {
      setWakeStatus({ state: 'off', engine: 'none', detail: '未开启语音唤醒' });
      return;
    }
    if (voice.phase !== 'idle' || mainVoiceBusy) {
      setWakeStatus({ state: 'paused', engine: 'none', detail: '通话中已暂停唤醒监听' });
      return;
    }
    const stop = startWakeWordListener({
      wakeWords: stableWakeWords,
      resolveTarget: async () => {
        try {
          return await resolveWakeTargetRef.current();
        } catch {
          return null;
        }
      },
      onWake: (word) => {
        void ipc.islandTriggerWakeCall({ wakeWord: word, source: 'voice-wake' });
      },
      onStatus: setWakeStatus,
    });
    return () => stop();
  }, [mainVoiceBusy, prefs.enabled, prefs.wakeWordEnabled, stableWakeWords, voice.phase]);

  /* 原生键盘与失焦收起手感：Esc 收起抽屉；对话页完全空闲且未在选文件/看回执时失焦自动收起。 */
  useEffect(() => {
    if (!expanded) return;
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape' && !event.isComposing && voiceRef.current.phase === 'idle') {
        event.preventDefault();
        setExpanded(false);
      }
    };
    const onBlur = (): void => {
      const canAutoCollapse =
        tab === 'chat' &&
        !hasDraft &&
        !submitting &&
        !answering &&
        !pickingFilesRef.current &&
        stagedFiles.length === 0 &&
        recentNotice === null &&
        error === null &&
        syncState.pendingQuestion === null &&
        voiceRef.current.phase === 'idle';
      if (canAutoCollapse) {
        setExpanded(false);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('blur', onBlur);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('blur', onBlur);
    };
  }, [
    answering,
    error,
    expanded,
    hasDraft,
    recentNotice,
    stagedFiles.length,
    submitting,
    syncState.pendingQuestion,
    tab,
  ]);

  const { activeAlert, alertExiting, dismissAlert } = useIslandNotificationAlert({
    enabled: prefs.enabled,
    expanded,
    hovered,
    sound: prefs.notificationSound,
    voiceActive: voice.phase !== 'idle' || voiceOwner === 'main',
    onNoticeReceived: setRecentNotice,
  });

  const measuredHeight = useMeasuredIslandHeight(
    expanded,
    drawerRef,
    MIN_MEASURED_HEIGHT,
    MAX_MEASURED_HEIGHT,
    tab,
  );
  const alertHeight = useMeasuredIslandHeight(
    !expanded && activeAlert !== null,
    alertRef,
    MIN_ALERT_HEIGHT,
    MAX_ALERT_HEIGHT,
    activeAlert?.seq ?? 0,
  );

  /* 窗口级鼠标离场与失焦兜底：鼠标快速划出透明窗口时确保 hovered 归位并自动吸边隐身。 */
  useEffect(() => {
    const clearHover = (): void => setHovered(false);
    document.addEventListener('mouseleave', clearHover);
    window.addEventListener('blur', clearHover);
    return () => {
      document.removeEventListener('mouseleave', clearHover);
      window.removeEventListener('blur', clearHover);
    };
  }, []);

  /* 极限吸边自动隐身调度：主窗唤醒前台即刻吸边；开启自动隐身时即使任务执行中，只要鼠标未聚焦亦自动隐身。 */
  useEffect(() => {
    if (hovered) hadHoverRef.current = true;
    const mainFocused = syncState.mainFocused === true;
    const wantTuck = shouldTuckIsland({
      autoSleep: prefs.autoSleep,
      mainFocused,
      expanded,
      hasAlert: activeAlert !== null,
      hovered,
      dragOver,
      voiceActive: voice.phase !== 'idle',
    });
    if (!wantTuck) {
      setTucked(false);
      return;
    }
    const delay = mainFocused
      ? MAIN_FOCUS_TUCK_MS
      : hadHoverRef.current
        ? AUTO_SLEEP_LEAVE_MS
        : AUTO_SLEEP_INITIAL_MS;
    const timer = window.setTimeout(() => setTucked(true), delay);
    return () => window.clearTimeout(timer);
  }, [
    activeAlert,
    dragOver,
    expanded,
    hovered,
    prefs.autoSleep,
    syncState.mainFocused,
    voice.phase,
  ]);

  /* 动态同步 Tauri 透明窗口逻辑像素外框（展开态与消息横幅等实测高度就绪后再发，防二次跳变）。 */
  useEffect(() => {
    const showingAlert = !expanded && activeAlert !== null;
    if (expanded && measuredHeight === null) return;
    if (showingAlert && alertHeight === null) return;
    const isTucked = !expanded && !showingAlert && tucked && !dragOver;
    const height = expanded ? (measuredHeight ?? 268) : showingAlert ? (alertHeight ?? 80) : 0;
    const signature = `${prefs.edge}:${expanded ? '1' : '0'}:${showingAlert ? '1' : '0'}:${isTucked ? '1' : '0'}:${height}`;
    if (signature === lastReportedSurfaceRef.current) return;
    lastReportedSurfaceRef.current = signature;
    void ipc
      .islandSetSurface({
        expanded,
        alert: showingAlert,
        tucked: isTucked,
        height: expanded || showingAlert ? height : undefined,
        focus: expanded ? true : false,
      })
      .catch(() => undefined);
  }, [activeAlert, alertHeight, dragOver, expanded, measuredHeight, prefs.edge, tucked]);

  const handleInterruptTurn = useCallback(() => {
    const sid = syncState.sessionId ?? activeSessionId;
    if (!sid || interrupting) return;
    setInterrupting(true);
    void ipc
      .conversationInterrupt(sid)
      .catch(() => undefined)
      .finally(() => setInterrupting(false));
  }, [activeSessionId, interrupting, syncState.sessionId]);

  const handleOpenAlert = useCallback(
    (notice: IslandNotificationPayload) => {
      dismissAlert();
      setRecentNotice(null);
      if (notice.kind === 'test') return;
      if (notice.sessionId && notice.sessionId.length > 0) {
        void ipc.islandOpenMain({ action: 'open_session', sessionId: notice.sessionId });
        return;
      }
      if (notice.action === 'open_settings') {
        void ipc.islandOpenMain({
          action: 'open_settings',
          settingsSection: notice.settingsSection ?? 'about',
        });
        return;
      }
      void ipc.islandOpenMain({ action: 'show' });
    },
    [dismissAlert],
  );

  const displayName = persona.name || 'Axon';
  const mood = deriveIslandMood(voice.phase, syncState);
  const pillStatusLine = derivePillStatusLine(voice.phase, syncState, recentNotice, wakeStatus);
  const verticalShortLabel = deriveVerticalShortLabel(voice.phase, syncState, recentNotice, dragOver);

  const alignClass =
    prefs.edge === 'bottom'
      ? 'items-end justify-center'
      : prefs.edge === 'left'
        ? 'items-center justify-start'
        : prefs.edge === 'right'
          ? 'items-center justify-end'
          : 'items-start justify-center';

  const isTuckedSurface = !expanded && activeAlert === null && tucked && !dragOver;

  return (
    <div
      onMouseEnter={() => setHovered(true)}
      onPointerEnter={() => setHovered(true)}
      onMouseMove={() => {
        if (!hovered) setHovered(true);
      }}
      onMouseLeave={() => setHovered(false)}
      onDragEnter={(event) => {
        event.preventDefault();
        dragDepthRef.current += 1;
        if (!dragOver) setDragOver(true);
      }}
      onDragOver={(event) => {
        event.preventDefault();
        if (!dragOver) setDragOver(true);
      }}
      onDragLeave={(event) => {
        event.preventDefault();
        dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
        if (dragDepthRef.current === 0) setDragOver(false);
      }}
      onDrop={(event) => {
        event.preventDefault();
        dragDepthRef.current = 0;
        setDragOver(false);
        if (event.dataTransfer.files.length > 0) {
          void handleDropFiles(event.dataTransfer.files);
        }
      }}
      className={`h-full w-full ${isTuckedSurface ? 'p-0' : 'p-[18px]'} flex overflow-clip ${alignClass}`}
    >
      {expanded ? (
        <IslandDrawer
          visuals={persona.visuals}
          name={displayName}
          edge={prefs.edge}
          mood={mood}
          tab={tab}
          active={prefs.enabled}
          draggable={prefs.draggable}
          dragActive={dragOver}
          onTabChange={setTab}
          syncState={syncState}
          recentNotice={recentNotice}
          voice={voice}
          wakeStatus={wakeStatus}
          lastWakeWord={lastWakeWord}
          stagedFiles={stagedFiles}
          submitting={submitting}
          answering={answering}
          feedback={feedback}
          error={error}
          drawerRef={drawerRef}
          onDraftPresenceChange={setHasDraft}
          onPickFiles={() => void handlePickFiles()}
          onPasteFiles={(files) => void handleDropFiles(files)}
          onRemoveFile={removeFile}
          onSubmitPrompt={handleSubmitPrompt}
          onAnswerQuestion={handleAnswerQuestion}
          onOpenNoticeSession={(sessionId) => {
            setRecentNotice(null);
            setExpanded(false);
            void ipc.islandOpenMain({ action: 'open_session', sessionId });
          }}
          onOpenNoticeSettings={(section) => {
            setRecentNotice(null);
            setExpanded(false);
            void ipc.islandOpenMain({ action: 'open_settings', settingsSection: section });
          }}
          onDismissNotice={() => setRecentNotice(null)}
          onInterruptTurn={handleInterruptTurn}
          interrupting={interrupting}
          onBeginDrag={() => void ipc.islandBeginDrag()}
          onResetPosition={() => void ipc.desktopResetIslandPosition()}
          onOpenMain={() => {
            setExpanded(false);
            void ipc.islandOpenMain({
              action: activeSessionId.length > 0 ? 'open_session' : 'show',
              sessionId: activeSessionId.length > 0 ? activeSessionId : null,
            });
          }}
          onCollapse={() => setExpanded(false)}
        />
      ) : activeAlert !== null ? (
        <IslandAlertCard
          visuals={persona.visuals}
          name={displayName}
          edge={prefs.edge}
          active={prefs.enabled}
          notice={activeAlert}
          exiting={alertExiting}
          cardRef={alertRef}
          onOpen={handleOpenAlert}
          onDismiss={dismissAlert}
        />
      ) : (
        <IslandPill
          visuals={persona.visuals}
          name={displayName}
          edge={prefs.edge}
          offsetPermille={prefs.offsetPermille}
          mood={mood}
          statusLine={pillStatusLine}
          shortLabel={verticalShortLabel}
          audioReactive={voice.phase === 'listening' || voice.phase === 'speaking'}
          active={prefs.enabled && !tucked}
          draggable={prefs.draggable}
          tucked={tucked}
          dragOver={dragOver}
          hasAttention={syncState.pendingQuestion !== null || recentNotice !== null}
          working={syncState.working}
          wakeListening={wakeStatus.state === 'listening'}
          onExpandChat={() => {
            setTucked(false);
            setTab(voice.phase !== 'idle' ? 'call' : 'chat');
            setExpanded(true);
          }}
          onStartCall={() => {
            setTucked(false);
            setTab('call');
            setExpanded(true);
            if (voice.phase === 'idle') voice.toggle();
          }}
          onBeginDrag={() => void ipc.islandBeginDrag()}
          onResetPosition={() => void ipc.desktopResetIslandPosition()}
        />
      )}
    </div>
  );
};
