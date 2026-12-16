import React from 'react';
import { isNativeHost } from '../../backend';
import * as ipc from '../../ipc';
import { createVoiceCapture, type VoiceCapture } from '../../speech/capture';
import { selectedDeviceId } from '../../speech/devices';
import { resetLevel } from '../../speech/levelBus';
import { createVoiceStreamPlayer, type VoiceStreamPlayer } from '../../speech/streamPlayer';
import { describeVoiceFailure } from '../../speech/voiceComposerHelpers';
import {
  joinDraft,
  shouldCloseVoiceOnAvailabilityChange,
  shouldCloseVoiceOnSessionChange,
  type VoicePhase,
} from '../../speech/voiceProtocol';
import { listenVoiceSession, startVoiceSession, stopVoiceSession } from '../../speech/voiceSession';
import {
  isBlockedBySystem,
  prewarmVoiceRuntime,
  readMicrophoneAccess,
  readVoiceRuntimeCached,
  VOICE_RUNTIME_MISSING_TEXT,
} from '../../speech/voicePermission';
import { useVoicePermission } from './useVoicePermission';
import { useVoiceFrameHandler } from './useVoiceFrameHandler';
import type { ComposerVoice, ComposerVoiceOptions, VoiceEntry } from './useComposerVoice.types';
export type {
  ComposerPermissionPrompt,
  ComposerVoice,
  ComposerVoiceOptions,
  VoiceEntry,
  VoiceMode,
} from './useComposerVoice.types';
import { useExpiringNotice } from './composerNotice';
import { useSpaceHold } from './useSpaceHold';
import { useVoiceWindowGuards } from './useVoiceWindowGuards';

/*
 * 语音控制器：连续对话与听写共用一套采集、授权、播放与状态机。
 *
 * 目标态（输入坞默认 `conversation` + `readAloud: true`）：
 * - 长按 Space 3 秒或点击麦克风唤醒连续语音对话；
 * - 用户说完一轮后暂停麦克风上行并进入思考/播报，播报结束或点击「打断」后自动恢复聆听，
 *   支持免提多轮连续对话；
 * - 任意活跃态按 Esc、窗口 blur 或页面隐藏（visibilitychange）立即关闭麦克风、停止播报并落回 idle。
 */

/*
 * 松手后的收口兜底。
 *
 * 正常路径是等服务端回 `final` / `closed`；这条定时器只兜「帧丢了」的极端情况。
 * 预算：云端 ASR 收尾最长 5s（DashScope FINISH_TIMEOUT），语音回合收口里的
 * 纠错请求另有自己的硬超时。这里的值必须大于两者之和，否则会在文本还没回来时
 * 就把整句听写关掉。8s 是当前预算下的安全上界。
 */
const FINALIZE_TIMEOUT_MS = 8_000;

/** 状态行的计时刷新间隔。 */
const ELAPSED_TICK_MS = 200;

/** 单轮聆听上限（120 秒），与网关会话预算一致。 */
const MAX_RECORDING_MS = 120_000;

export function useComposerVoice({
  enabled,
  capabilityPending = false,
  workspaceId,
  replyDestination,
  sessionId,
  text,
  hasAttachments = false,
  commit,
  mode = 'conversation',
  readAloud = true,
  ensureSession,
  onTurn,
  model,
  reasoningEffort,
  maxRecordingMs = MAX_RECORDING_MS,
  autoStartOnConfirm = true,
  keepAliveOnBlur = false,
  disableSpaceHold = false,
}: ComposerVoiceOptions): ComposerVoice {
  const [phase, setPhase] = React.useState<VoicePhase>('idle');
  const [partial, setPartial] = React.useState('');
  const [error, setError] = React.useState<string | null>(null);
  const [active, setActive] = React.useState(false);
  const [starting, setStarting] = React.useState(false);
  const [muted, setMuted] = React.useState(false);
  const [elapsedMs, setElapsedMs] = React.useState(0);

  const captureRef = React.useRef<VoiceCapture | null>(null);
  const playerRef = React.useRef<VoiceStreamPlayer | null>(null);
  const generationRef = React.useRef(0);
  const finalizeTimer = React.useRef<number | null>(null);
  const elapsedTimer = React.useRef<number | null>(null);
  const startedAt = React.useRef(0);
  const pendingFinal = React.useRef('');
  const lastFinalSeq = React.useRef<number | null>(null);
  const epochRef = React.useRef(0);
  const interruptedEpochRef = React.useRef(0);
  const drainEpoch = React.useRef(0);
  const deadRef = React.useRef(false);
  const discardRef = React.useRef(false);
  const closeAfterFinalRef = React.useRef(false);
  const startingRef = React.useRef(false);
  /** 已松手、正在等这一路的定稿；用于拒绝上一路会话的迟到帧。 */
  const awaitingFinalRef = React.useRef(false);

  const textRef = React.useRef(text);
  textRef.current = text;
  const commitRef = React.useRef(commit);
  commitRef.current = commit;
  const onTurnRef = React.useRef(onTurn);
  onTurnRef.current = onTurn;
  const readAloudRef = React.useRef(readAloud);
  readAloudRef.current = readAloud;
  const modelRef = React.useRef(model);
  modelRef.current = model;
  const reasoningEffortRef = React.useRef(reasoningEffort);
  reasoningEffortRef.current = reasoningEffort;
  const activeRef = React.useRef(active);
  activeRef.current = active;
  const mutedRef = React.useRef(muted);
  mutedRef.current = muted;
  const phaseRef = React.useRef(phase);
  phaseRef.current = phase;
  const partialRef = React.useRef(partial);
  partialRef.current = partial;
  const boundSessionIdRef = React.useRef<string | null>(null);
  const boundWorkspaceIdRef = React.useRef<string | null>(null);
  const boundConfirmedRef = React.useRef(false);
  const sessionIdRef = React.useRef(sessionId);
  sessionIdRef.current = sessionId;
  const startRef = React.useRef<() => void>(() => undefined);

  const access = useVoicePermission({
    mode,
    // 听写由「按住」这个手势驱动：授权确认后用再按一次，不由弹窗代开麦克风。
    onConfirmed: () => {
      if (autoStartOnConfirm) startRef.current();
    },
    onError: setError,
  });

  useExpiringNotice(error, () => setError(null));

  const clearFinalizeTimer = React.useCallback(() => {
    if (finalizeTimer.current === null) return;
    window.clearTimeout(finalizeTimer.current);
    finalizeTimer.current = null;
  }, []);

  const stopElapsed = React.useCallback(() => {
    if (elapsedTimer.current !== null) {
      window.clearInterval(elapsedTimer.current);
      elapsedTimer.current = null;
    }
    startedAt.current = 0;
    setElapsedMs(0);
  }, []);

  const autoFinishRef = React.useRef<() => void>(() => undefined);

  const startElapsed = React.useCallback(() => {
    stopElapsed();
    startedAt.current = Date.now();
    setElapsedMs(0);
    elapsedTimer.current = window.setInterval(() => {
      const elapsed = Date.now() - startedAt.current;
      setElapsedMs(elapsed);
      if (elapsed >= maxRecordingMs) autoFinishRef.current();
    }, ELAPSED_TICK_MS);
  }, [maxRecordingMs, stopElapsed]);

  const stopCapture = React.useCallback(() => {
    activeRef.current = false;
    captureRef.current?.stop();
    captureRef.current = null;
    resetLevel();
    setActive(false);
  }, []);

  const releasePlayer = React.useCallback(() => {
    playerRef.current?.stop();
    playerRef.current?.destroy();
    playerRef.current = null;
    epochRef.current = 0;
    interruptedEpochRef.current = 0;
    drainEpoch.current = 0;
  }, []);

  const writeDraft = React.useCallback((utterance: string) => {
    const next = utterance.trim();
    if (next.length === 0) return;
    commitRef.current(joinDraft(textRef.current, next));
  }, []);

  const closeSession = React.useCallback(() => {
    if (!closeAfterFinalRef.current) return;
    closeAfterFinalRef.current = false;
    void ipc.voiceCancel('client_close').catch(() => undefined);
  }, []);

  /** 安静收口：停采集、停播、停计时、回待机。 */
  const settle = React.useCallback(
    (nextPhase: VoicePhase) => {
      deadRef.current = true;
      awaitingFinalRef.current = false;
      boundSessionIdRef.current = null;
      boundWorkspaceIdRef.current = null;
      boundConfirmedRef.current = false;
      mutedRef.current = false;
      setMuted(false);
      clearFinalizeTimer();
      stopCapture();
      stopElapsed();
      releasePlayer();
      setPartial('');
      setPhase(nextPhase);
    },
    [clearFinalizeTimer, releasePlayer, stopCapture, stopElapsed],
  );

  const fail = React.useCallback(
    (message: string) => {
      generationRef.current += 1;
      if (!deadRef.current) {
        deadRef.current = true;
        void ipc.voiceCancel('client_close').catch(() => undefined);
      }
      settle('idle');
      setError(message);
    },
    [settle],
  );

  /** 停播回执：只有收到过 `stopAudio` 才发，避免与服务端轮次判定错位。 */
  const acknowledgeDrain = React.useCallback(() => {
    const epoch = drainEpoch.current;
    if (epoch === 0) return;
    drainEpoch.current = 0;
    void ipc.voicePlaybackDrained(epoch).catch(() => undefined);
  }, []);

  /** 任意态立即关麦收线并落回 idle（Esc / blur / visibilitychange / 连续对话结束共用）。 */
  const closeToIdle = React.useCallback(() => {
    generationRef.current += 1;
    discardRef.current = true;
    closeAfterFinalRef.current = false;
    pendingFinal.current = '';
    settle('idle');
    void ipc.voiceCancel('client_close').catch(() => undefined);
  }, [settle]);

  /** 播报中显式打断：立即静音当前播放队列，保持连续对话并恢复麦克风上行。 */
  const interrupt = React.useCallback(() => {
    if (mode !== 'conversation' || !activeRef.current || phaseRef.current !== 'speaking') return;
    if (epochRef.current > 0) interruptedEpochRef.current = epochRef.current;
    playerRef.current?.stop({ drain: false });
    void ipc.voiceCancel('user_cancel').catch(() => undefined);
    setPartial('');
    setPhase('interrupted');
    if (!mutedRef.current) {
      captureRef.current?.setForwarding(true);
    }
    startElapsed();
  }, [mode, startElapsed]);

  /** 连续对话中静音/恢复麦克风上行，不挂断当前通话会话。 */
  const toggleMute = React.useCallback(() => {
    if (mode !== 'conversation' || !activeRef.current) return;
    const next = !mutedRef.current;
    mutedRef.current = next;
    setMuted(next);
    if (next) {
      captureRef.current?.setForwarding(false);
      resetLevel();
    } else if (phaseRef.current === 'listening' || phaseRef.current === 'interrupted') {
      captureRef.current?.setForwarding(true);
    }
  }, [mode]);

  /** 连续对话聆听期已有转写时，主动结束当前句并提交，不再等云端静音判停。 */
  const commitUtterance = React.useCallback(() => {
    if (
      mode !== 'conversation' ||
      !activeRef.current ||
      phaseRef.current !== 'listening' ||
      partialRef.current.trim().length === 0
    ) {
      return;
    }
    const generation = generationRef.current;
    clearFinalizeTimer();
    captureRef.current?.setForwarding(false);
    stopElapsed();
    setPhase('thinking');
    void stopVoiceSession().catch(() => undefined);
    finalizeTimer.current = window.setTimeout(() => {
      finalizeTimer.current = null;
      if (
        generationRef.current !== generation ||
        !activeRef.current ||
        phaseRef.current !== 'thinking'
      ) {
        return;
      }
      if (!mutedRef.current) {
        captureRef.current?.setForwarding(true);
      }
      setPhase('listening');
      startElapsed();
    }, FINALIZE_TIMEOUT_MS);
  }, [clearFinalizeTimer, mode, startElapsed, stopElapsed]);

  const handleFrame = useVoiceFrameHandler({
    activeRef,
    generationRef,
    deadRef,
    discardRef,
    awaitingFinalRef,
    lastFinalSeq,
    pendingFinal,
    epochRef,
    interruptedEpochRef,
    drainEpoch,
    playerRef,
    captureRef,
    phaseRef,
    mutedRef,
    boundSessionIdRef,
    onTurnRef,
    mode,
    settle,
    startElapsed,
    stopElapsed,
    clearFinalizeTimer,
    writeDraft,
    closeSession,
    fail,
    acknowledgeDrain,
    setPhase,
    setPartial,
  });

  React.useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listenVoiceSession((frame) => {
      if (!disposed) handleFrame(frame);
    }).then((stop) => {
      if (disposed) stop();
      else unlisten = stop;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [handleFrame]);

  /** 主动关闭语音：连续对话直接收线落回 idle；听写等定稿落草稿后再收线。 */
  const shutdown = React.useCallback(() => {
    if (mode === 'conversation') {
      closeToIdle();
      return;
    }
    generationRef.current += 1;
    clearFinalizeTimer();
    /*
     * 松手只关麦克风，不交出会话归属：定稿 `final` 还要落进草稿，
     * `active` 保持到 settle 才结束，浮层也据此显示「正在转写」。
     */
    captureRef.current?.stop();
    captureRef.current = null;
    resetLevel();
    awaitingFinalRef.current = true;
    stopElapsed();
    setPartial('');
    setPhase('idle');
    void stopVoiceSession().catch(() => undefined);
    closeAfterFinalRef.current = true;
    deadRef.current = true;
    finalizeTimer.current = window.setTimeout(() => {
      finalizeTimer.current = null;
      pendingFinal.current = '';
      closeSession();
      /*
       * 兜底必须自己收口：服务端可能既不发 `final` 也不发 `closed`
       * （会话已被回收、`voice_stop` 落空）。少了这一步 `active` 永远为真，
       * 录音浮层就停在「正在转写…」再也不退。
       */
      settle('idle');
    }, FINALIZE_TIMEOUT_MS);
  }, [clearFinalizeTimer, closeSession, closeToIdle, mode, settle, stopCapture, stopElapsed]);

  /** 真正开始采集；此时授权已经确认。 */
  const beginCapture = React.useCallback(
    async (workspace: string, destination: string, session: string) => {
      const generation = generationRef.current + 1;
      generationRef.current = generation;
      setError(null);
      setPartial('');
      pendingFinal.current = '';
      epochRef.current = 0;
      drainEpoch.current = 0;
      lastFinalSeq.current = null;
      interruptedEpochRef.current = 0;
      deadRef.current = false;
      discardRef.current = false;
      awaitingFinalRef.current = false;
      mutedRef.current = false;
      setMuted(false);
      boundSessionIdRef.current = session;
      boundWorkspaceIdRef.current = workspace;
      boundConfirmedRef.current = sessionIdRef.current.trim() === session;
      setPhase('arming');
      activeRef.current = true;
      setActive(true);
      startElapsed();
      let sessionStarted = false;
      try {
        if (mode === 'conversation') {
          playerRef.current = createVoiceStreamPlayer({
            onDrained: () => acknowledgeDrain(),
            onError: (message) => {
              if (generationRef.current === generation) setError(message);
            },
          });
          playerRef.current.unlock();
        }
        /*
         * 按下即采：麦克风本机采集与网关建连并行。建连完成前音频只落本地
         * 预缓冲，`flushPreroll` 时一次性补发，建连空窗不再吞掉首句。
         */
        const capture = createVoiceCapture(
          {
            onError: (message) => {
              if (generationRef.current === generation) fail(message);
            },
          },
          { deviceId: selectedDeviceId() },
        );
        captureRef.current = capture;
        /*
         * 建连与开麦并行：麦克风启动通常几十毫秒，网关建连与提供方预热要几百毫秒，
         * 串行会把两段耗时相加。建连失败由下方 `await sessionStart` 统一收口。
         */
        const sessionStart = startVoiceSession(workspace, destination, session, {
          tts: readAloudRef.current,
          submit: mode === 'conversation',
          model: modelRef.current,
          reasoningEffort: reasoningEffortRef.current,
        });
        void sessionStart.catch(() => undefined);
        await capture.start({ preroll: true });
        if (generationRef.current !== generation) {
          capture.stop();
          void sessionStart
            .then(() => ipc.voiceCancel('client_close'))
            .catch(() => undefined);
          return;
        }
        await sessionStart;
        sessionStarted = true;
        if (generationRef.current !== generation) {
          void ipc.voiceCancel('client_close').catch(() => undefined);
          return;
        }
        if (!mutedRef.current) {
          capture.setForwarding(true, { flushPreroll: true });
        }
        setPhase('listening');
      } catch (failure) {
        if (generationRef.current !== generation) return;
        if (sessionStarted && !deadRef.current) {
          deadRef.current = true;
          void ipc.voiceCancel('client_close').catch(() => undefined);
        }
        captureRef.current?.stop();
        captureRef.current = null;
        releasePlayer();
        boundSessionIdRef.current = null;
        boundWorkspaceIdRef.current = null;
        boundConfirmedRef.current = false;
        setActive(false);
        setPhase('idle');
        stopElapsed();
        const message = describeVoiceFailure(failure);
        if (/权限|NotAllowedError|禁止|拒绝/.test(message)) {
          const blocked = await readMicrophoneAccess().catch(() => null);
          if (blocked !== null && isBlockedBySystem(blocked)) {
            void access.ensureAccess();
            return;
          }
        }
        setError(message);
      }
    },
    [access, acknowledgeDrain, fail, mode, releasePlayer, startElapsed, stopElapsed],
  );

  /** 解析目标会话：首屏没有会话时先建一条。 */
  const resolveTarget = React.useCallback(async (): Promise<VoiceEntry | null> => {
    const destination = replyDestination.trim();
    const session = sessionId.trim();
    if (workspaceId !== null && destination.length > 0 && session.length > 0) {
      return { workspaceId, replyDestination: destination, sessionId: session };
    }
    if (ensureSession === undefined) return null;
    return ensureSession();
  }, [ensureSession, replyDestination, sessionId, workspaceId]);

  /** 入口可用：原生宿主（桌面或移动），并且有工作区或能在首屏建一条。 */
  const available = React.useMemo(
    () => enabled && isNativeHost() && (workspaceId !== null || ensureSession !== undefined),
    [enabled, ensureSession, workspaceId],
  );

  /* 进入可用的空闲态就把就绪探针预热掉，按下麦克风时不再多一个 HTTP 往返。 */
  React.useEffect(() => {
    if (available) prewarmVoiceRuntime();
  }, [available]);

  const startListening = React.useCallback(async () => {
    if (!available || startingRef.current || phaseRef.current !== 'idle') return;
    startingRef.current = true;
    setStarting(true);
    const initialSession = sessionIdRef.current.trim();
    try {
      if (!(await access.ensureAccess())) return;
      const runtime = await readVoiceRuntimeCached();
      if (runtime !== null && !runtime.available) {
        setError(VOICE_RUNTIME_MISSING_TEXT);
        return;
      }
      const target = await resolveTarget();
      if (target === null) {
        setError('当前会话尚未就绪，无法开启语音对话');
        return;
      }
      const currentSession = sessionIdRef.current.trim();
      if (
        initialSession.length > 0 &&
        currentSession.length > 0 &&
        currentSession !== initialSession
      ) {
        return;
      }
      await beginCapture(target.workspaceId, target.replyDestination, target.sessionId);
    } finally {
      startingRef.current = false;
      setStarting(false);
    }
  }, [access, available, beginCapture, resolveTarget]);

  startRef.current = () => void startListening();

  const finish = shutdown;
  const cancel = closeToIdle;

  const toggle = React.useCallback(() => {
    if (access.prompt !== null) {
      access.dismiss();
      return;
    }
    if (active || phase !== 'idle') {
      finish();
      return;
    }
    void startListening();
  }, [access, active, finish, phase, startListening]);

  /*
   * Space 长按 3 秒唤醒或关闭连续对话：待机与活跃态均可触发（输入坞空且焦点不在输入控件时）。
   */
  const spaceHold = useSpaceHold({
    armed: !disableSpaceHold && available && access.prompt === null,
    hasDraft: text.trim().length > 0 || hasAttachments,
    onTrigger: toggle,
  });

  /*
   * 任意活跃态下 Esc / window.blur / visibilitychange (hidden) 立即关闭麦克风并落回 idle；
   * 独立灵动岛免提通话传入 keepAliveOnBlur 后，切到其他桌面窗口仍保持通话，仅 Esc/结束键收线。
   */
  useVoiceWindowGuards(active || phase !== 'idle', closeToIdle, keepAliveOnBlur);

  autoFinishRef.current = () => {
    if (!activeRef.current || phaseRef.current !== 'listening') return;
    shutdown();
    setError(`单轮收音已达 ${Math.round(maxRecordingMs / 1_000)} 秒上限，已自动结束`);
  };

  React.useEffect(() => {
    if (
      !shouldCloseVoiceOnAvailabilityChange({
        active,
        available,
        capabilityPending,
        boundSessionId: boundSessionIdRef.current,
        currentSessionId: sessionId,
      })
    ) {
      return;
    }
    closeToIdle();
  }, [active, available, capabilityPending, closeToIdle, sessionId]);

  React.useEffect(() => {
    const bound = boundSessionIdRef.current;
    if ((!active && phase === 'idle') || bound === null) return;
    const current = sessionId.trim();
    if (current === bound) {
      boundConfirmedRef.current = true;
      return;
    }
    if (
      shouldCloseVoiceOnSessionChange({
        boundSessionId: bound,
        boundWorkspaceId: boundWorkspaceIdRef.current,
        boundConfirmed: boundConfirmedRef.current,
        currentSessionId: current,
        currentWorkspaceId: workspaceId,
      })
    ) {
      closeToIdle();
    }
  }, [active, closeToIdle, phase, sessionId, workspaceId]);

  React.useEffect(
    () => () => {
      generationRef.current += 1;
      if (finalizeTimer.current !== null) window.clearTimeout(finalizeTimer.current);
      if (elapsedTimer.current !== null) window.clearInterval(elapsedTimer.current);
      captureRef.current?.stop();
      captureRef.current = null;
      playerRef.current?.destroy();
      playerRef.current = null;
      void ipc.voiceCancel('client_close').catch(() => undefined);
      resetLevel();
    },
    [],
  );

  return {
    available,
    phase,
    partial,
    error,
    active,
    starting,
    muted,
    elapsedMs,
    holdProgress: spaceHold.progress,
    permission: access.prompt,
    toggle,
    toggleMute,
    finish,
    commitUtterance,
    interrupt,
    cancel,
    confirmPermission: access.confirm,
    dismissPermission: access.dismiss,
    openSettings: access.openSettings,
    retryPermission: access.retry,
  };
}
