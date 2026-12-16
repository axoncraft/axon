import React, { useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react';
import {
  currentTurnProgress,
  subscribeTurnProgress,
  type TurnProgressSnapshot,
} from '@axon/ui-core/conversation/turnProgress';
import {
  LivingPortrait,
  type LivingPortraitMood,
} from '@axon/ui-core/components/persona/LivingPortrait';
import { VoiceWave } from '@axon/ui-core/components/conversation/VoiceWave';
import { Button } from '@axon/ui-core/components/ui/controls';
import { StateDot } from '@axon/ui-core/components/ui/surfaces';
import { ChevronRightIcon, CloseIcon, MicrophoneIcon } from '@axon/ui-core/icons';
import type { PersonaVisualBundle } from '@axon/ui-core/personaAssets';
import type { VoicePhase } from '@axon/ui-core/speech/voiceProtocol';
import type { SessionItem, WorkspaceItem } from '@axon/ui-core/types';
import { triggerHaptic } from '../layout/nativeBridge';
import type { LocalNoticePayload } from './MobileNavigationShell';
import type { MobileNavSection } from './MobileNavDrawer';
import {
  triggerCallToggleMute,
  useCallControlSnapshot,
} from './callControlStore';
import { formatCallClock, useCallPhase } from './callStream';
import { MicrophoneOffIcon } from './mobileIcons';
import {
  parsePlanProgressRatio,
  resolveMobileIslandState,
} from './mobileIslandModel';
import { PhoneHandsetIcon } from './MobileIncomingCall';

export interface MobileCompanionIslandProps {
  /** 用户设置中的「App 内随身微岛」开关。 */
  enabled: boolean;
  /** 网关当前是否已连接。 */
  isConnected: boolean;
  /** 当前主视图栏目。 */
  section: MobileNavSection;
  /** 当前激活会话 ID（无会话或草稿为 null）。 */
  activeSessionId: string | null;
  /** 是否正停留在具体会话详情页。 */
  inSessionDetail: boolean;
  /** 语音通话是否正在进行中。 */
  callActive: boolean;
  /** 语音通话是否已最小化为顶部微岛条。 */
  callMinimized: boolean;
  /** 全量工作区与会话快照。 */
  workspaces: readonly WorkspaceItem[];
  /** 应用内即时通知载荷。 */
  localNotice: LocalNoticePayload | null;
  /** 人格名称。 */
  personaName: string;
  /** L2 活态头像视觉图层包。 */
  visuals: PersonaVisualBundle;
  /** 点击通话微岛条还原全屏通话。 */
  onRestoreCall: () => void;
  /** 在微岛条上直接挂断通话。 */
  onHangupCall: () => void;
  /** 点击通知横幅直达目标会话。 */
  onOpenNoticeSession: (sessionId: string) => void;
  /** 点击待确认/后台运行进度微岛直达对应会话。 */
  onSelectWorkspaceSession: (workspace: WorkspaceItem, session: SessionItem) => void;
  /** 关闭应用内通知横幅。 */
  onDismissNotice: () => void;
}

const CALL_PHASE_SHORT: Record<VoicePhase, string> = {
  idle: '待机',
  arming: '连接中',
  listening: '聆听中',
  thinking: '思考中',
  speaking: '回复中',
  interrupted: '请继续说',
};

/** 应用内活态消息横幅默认自动收口时长（毫秒）。 */
const ALERT_AUTO_DISMISS_MS = 6500;

const EMPTY_TURN_PROGRESS: TurnProgressSnapshot = {
  sessionId: null,
  working: false,
  stage: null,
  detail: null,
  planProgress: null,
  startedAtMs: null,
  canInterrupt: false,
  lastReplyPreview: null,
};

function moodOfCall(phase: VoicePhase, muted: boolean): LivingPortraitMood {
  if (phase === 'speaking') return 'speaking';
  if (phase === 'thinking') return 'thinking';
  if (phase === 'listening' || phase === 'interrupted') {
    return muted ? 'idle' : 'listening';
  }
  return 'idle';
}

/**
 * 仅在流式进展属于「非当前正在阅读的会话」时返回实时快照，否则稳定返回 EMPTY_TURN_PROGRESS，
 * 避免本会话高速吐字期间触发顶栏微岛空转重渲染。
 */
function useCrossSessionTurnProgress(viewingSessionId: string | null): TurnProgressSnapshot {
  const readFiltered = useCallback((): TurnProgressSnapshot => {
    const snap = currentTurnProgress();
    if (!snap.working || snap.sessionId === null || snap.sessionId === viewingSessionId) {
      return EMPTY_TURN_PROGRESS;
    }
    return snap;
  }, [viewingSessionId]);

  return useSyncExternalStore(
    subscribeTurnProgress,
    readFiltered,
    () => EMPTY_TURN_PROGRESS,
  );
}

const CallPillClock: React.FC<{ startedAtMs: number | null }> = ({ startedAtMs }) => {
  const [nowMs, setNowMs] = useState(() => Date.now());
  useEffect(() => {
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, []);
  const elapsed =
    startedAtMs === null ? 0 : Math.max(0, Math.floor((nowMs - startedAtMs) / 1000));
  return <span className="tabular-nums">{formatCallClock(elapsed)}</span>;
};

/** 仅在语音通话被收成微岛时挂载，隔离高频字幕/电平订阅与 1Hz 计时器。 */
const MobileCallIslandPill: React.FC<{
  personaName: string;
  visuals: PersonaVisualBundle;
  onRestoreCall: () => void;
  onHangupCall: () => void;
}> = ({ personaName, visuals, onRestoreCall, onHangupCall }) => {
  const phase = useCallPhase();
  const { muted, startedAtMs } = useCallControlSnapshot();
  const waveActive = !muted && (phase === 'listening' || phase === 'speaking');
  const mood = moodOfCall(phase, muted);
  const phaseText = muted ? '已静音' : CALL_PHASE_SHORT[phase];

  return (
    <div className="relative z-20 shrink-0 bg-canvas px-3 pt-1.5 pb-1">
      <div
        role="region"
        aria-label="语音通话随身微岛"
        className="mobile-island-in flex items-center gap-2.5 rounded-2xl bg-island-surface hairline border-island-border shadow-island px-2.5 py-1.5"
      >
        <button
          type="button"
          className="flex min-w-0 flex-1 items-center gap-2.5 min-h-[44px] text-left mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onRestoreCall();
          }}
        >
          <LivingPortrait
            visuals={visuals}
            name={personaName}
            size="sm"
            mood={mood}
            audioReactive={waveActive}
            showStatusDot
          />
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-1.5 text-[13px] leading-[18px] font-medium text-text-primary">
              <span className="truncate">{`与 ${personaName} 通话中`}</span>
              <VoiceWave
                active={waveActive}
                size="xs"
                className={
                  phase === 'speaking' ? 'text-ok-ink shrink-0' : 'text-text-link shrink-0'
                }
              />
            </div>
            <div className="flex items-center gap-1.5 text-[11px] leading-[15px] text-text-secondary">
              <span>{phaseText}</span>
              <span aria-hidden="true">·</span>
              <CallPillClock startedAtMs={startedAtMs} />
              <span aria-hidden="true">·</span>
              <span>轻点展开</span>
            </div>
          </div>
        </button>

        <button
          type="button"
          aria-label={muted ? '取消静音' : '麦克风静音'}
          aria-pressed={muted}
          className={`mobile-pressable inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-full hairline axon-touch-target ${
            muted
              ? 'bg-danger-soft border-danger/30 text-danger'
              : 'bg-surface-sunken border-border-hairline text-text-primary'
          }`}
          onClick={() => {
            triggerHaptic('selection');
            triggerCallToggleMute();
          }}
        >
          {muted ? <MicrophoneOffIcon size={15} /> : <MicrophoneIcon size={15} />}
        </button>

        <button
          type="button"
          aria-label="挂断语音通话"
          className="mobile-pressable inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-call-hangup text-white axon-touch-target"
          onClick={() => {
            triggerHaptic('selection');
            onHangupCall();
          }}
        >
          <span className="rotate-[135deg]">
            <PhoneHandsetIcon size={15} />
          </span>
        </button>
      </div>
    </div>
  );
};

/** 仅在无最小化通话/待确认/新提醒时订阅跨页后台运行进度。 */
const MobileProgressIslandCard: React.FC<{
  section: MobileNavSection;
  activeSessionId: string | null;
  inSessionDetail: boolean;
  workspaces: readonly WorkspaceItem[];
  personaName: string;
  visuals: PersonaVisualBundle;
  onOpenNoticeSession: (sessionId: string) => void;
  onSelectWorkspaceSession: (workspace: WorkspaceItem, session: SessionItem) => void;
}> = ({
  section,
  activeSessionId,
  inSessionDetail,
  workspaces,
  personaName,
  visuals,
  onOpenNoticeSession,
  onSelectWorkspaceSession,
}) => {
  const viewingSessionId = section === 'chat' && inSessionDetail ? activeSessionId : null;
  const turnProgress = useCrossSessionTurnProgress(viewingSessionId);

  const state = resolveMobileIslandState({
    enabled: true,
    isConnected: true,
    section,
    activeSessionId,
    inSessionDetail,
    callActive: false,
    callMinimized: false,
    callPhase: 'idle',
    callMuted: false,
    callStartedAtMs: null,
    workspaces,
    turnProgress,
    localNotice: null,
  });

  if (state === null || state.kind !== 'progress') return null;

  const ratio = parsePlanProgressRatio(state.planProgress);
  const subtitle = state.detail ?? state.title;
  return (
    <div className="relative z-20 shrink-0 bg-canvas px-3 pt-1.5 pb-1">
      <div
        role="status"
        aria-live="polite"
        className="mobile-island-in rounded-2xl bg-island-surface hairline border-island-border shadow-island px-2.5 py-2"
      >
        <button
          type="button"
          className="flex w-full items-center gap-2.5 text-left mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            if (state.workspace !== null && state.session !== null) {
              onSelectWorkspaceSession(state.workspace, state.session);
            } else {
              onOpenNoticeSession(state.sessionId);
            }
          }}
        >
          <LivingPortrait
            visuals={visuals}
            name={personaName}
            size="sm"
            mood="thinking"
            showStatusDot
          />
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-1.5 text-[13px] leading-[18px] font-medium text-text-primary">
              <StateDot state="ongoing" tone="accent" />
              <span className="truncate">{state.stage}</span>
              {state.planProgress !== null && (
                <span className="shrink-0 rounded-full bg-surface-sunken px-1.5 py-0.5 text-[10px] leading-none font-medium text-text-secondary tabular-nums">
                  {state.planProgress}
                </span>
              )}
            </div>
            <div className="truncate text-[11px] leading-[15px] text-text-secondary">
              {subtitle}
            </div>
            {ratio !== null && (
              <div
                aria-hidden="true"
                className="mt-1.5 h-[2.5px] w-full overflow-hidden rounded-full bg-surface-sunken"
              >
                <div
                  className="h-full w-full origin-left rounded-full bg-focus"
                  style={{
                    transform: `scaleX(${ratio.toFixed(3)})`,
                    transition: 'transform 220ms var(--ease-spring-smooth)',
                  }}
                />
              </div>
            )}
          </div>
          <span className="inline-flex shrink-0 items-center gap-0.5 text-[12px] font-medium text-text-secondary">
            <span>查看</span>
            <ChevronRightIcon size={13} />
          </span>
        </button>
      </div>
    </div>
  );
};

/**
 * 应用内活态消息横幅：6.5 秒自动收口（带底部 scaleX 进度轨）、按住暂停倒计时，
 * 并支持纯 DOM 合成层驱动的原生上滑关闭手势（拖动期间零 React 重渲染）。
 */
const MobileAlertIslandCard: React.FC<{
  notice: LocalNoticePayload;
  personaName: string;
  visuals: PersonaVisualBundle;
  onOpenNoticeSession: (sessionId: string) => void;
  onDismissNotice: () => void;
}> = ({ notice, personaName, visuals, onOpenNoticeSession, onDismissNotice }) => {
  const isQuestion = notice.status?.startsWith('question_') === true;
  const noticeKey = `${notice.sessionId}|${notice.status ?? ''}|${notice.title}|${notice.body}`;
  const cardRef = useRef<HTMLDivElement | null>(null);
  const onDismissRef = useRef(onDismissNotice);
  onDismissRef.current = onDismissNotice;
  const remainingRef = useRef(ALERT_AUTO_DISMISS_MS);
  const timerStartRef = useRef(Date.now());
  const [paused, setPaused] = useState(false);
  const dragRef = useRef<{
    active: boolean;
    startX: number;
    startY: number;
    lastY: number;
    startedAt: number;
    axis: 'unknown' | 'y' | 'x';
  }>({ active: false, startX: 0, startY: 0, lastY: 0, startedAt: 0, axis: 'unknown' });

  useEffect(() => {
    remainingRef.current = ALERT_AUTO_DISMISS_MS;
    setPaused(false);
    if (cardRef.current !== null) {
      cardRef.current.style.transition = '';
      cardRef.current.style.transform = '';
      cardRef.current.style.opacity = '';
    }
  }, [noticeKey]);

  useEffect(() => {
    if (paused) return undefined;
    timerStartRef.current = Date.now();
    const waitMs = Math.max(200, remainingRef.current);
    const timer = window.setTimeout(() => {
      onDismissRef.current();
    }, waitMs);
    return () => {
      window.clearTimeout(timer);
      remainingRef.current = Math.max(
        0,
        remainingRef.current - (Date.now() - timerStartRef.current),
      );
    };
  }, [noticeKey, paused]);

  const handleTouchStart = (event: React.TouchEvent<HTMLDivElement>): void => {
    if (event.touches.length !== 1) return;
    const touch = event.touches[0];
    dragRef.current = {
      active: true,
      startX: touch.clientX,
      startY: touch.clientY,
      lastY: touch.clientY,
      startedAt: performance.now(),
      axis: 'unknown',
    };
    setPaused(true);
  };

  const handleTouchMove = (event: React.TouchEvent<HTMLDivElement>): void => {
    const drag = dragRef.current;
    if (!drag.active || event.touches.length !== 1) return;
    const touch = event.touches[0];
    const dx = touch.clientX - drag.startX;
    const dy = touch.clientY - drag.startY;
    if (drag.axis === 'unknown') {
      if (Math.abs(dx) < 6 && Math.abs(dy) < 6) return;
      drag.axis = Math.abs(dy) > Math.abs(dx) ? 'y' : 'x';
    }
    if (drag.axis !== 'y') return;
    drag.lastY = touch.clientY;
    const clamped = Math.min(8, Math.max(-88, dy));
    const el = cardRef.current;
    if (el !== null) {
      el.style.transition = 'none';
      el.style.transform = `translate3d(0, ${clamped.toFixed(1)}px, 0)`;
      el.style.opacity = clamped < 0 ? String(Math.max(0.25, 1 + clamped / 96)) : '1';
    }
  };

  const handleTouchEnd = (): void => {
    const drag = dragRef.current;
    if (!drag.active) return;
    drag.active = false;
    const dy = drag.lastY - drag.startY;
    const dt = Math.max(16, performance.now() - drag.startedAt);
    const velocity = Math.abs(dy) / dt;
    const shouldDismiss = drag.axis === 'y' && (dy <= -28 || (dy <= -16 && velocity > 0.35));
    if (shouldDismiss) {
      triggerHaptic('selection');
      onDismissNotice();
      return;
    }
    const el = cardRef.current;
    if (el !== null) {
      el.style.transition = 'transform 180ms var(--ease-spring-smooth), opacity 180ms ease';
      el.style.transform = '';
      el.style.opacity = '';
    }
    setPaused(false);
  };

  return (
    <div className="relative z-20 shrink-0 bg-canvas px-3 pt-1.5 pb-1">
      <div
        ref={cardRef}
        role="status"
        aria-live="polite"
        onTouchStart={handleTouchStart}
        onTouchMove={handleTouchMove}
        onTouchEnd={handleTouchEnd}
        onTouchCancel={handleTouchEnd}
        className="mobile-island-in relative overflow-hidden flex items-center gap-2.5 rounded-2xl bg-island-surface hairline border-island-border shadow-island px-2.5 py-2"
      >
        <LivingPortrait
          visuals={visuals}
          name={personaName}
          size="sm"
          mood={isQuestion ? 'attention' : 'idle'}
          showStatusDot
        />
        <button
          type="button"
          className="min-w-0 flex-1 text-left mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            const sessionId = notice.sessionId;
            onDismissNotice();
            onOpenNoticeSession(sessionId);
          }}
        >
          <div className="flex items-center gap-1.5 text-[13px] leading-[18px] font-medium text-text-primary">
            <StateDot state={isQuestion ? 'warning' : 'done'} />
            <span className="truncate">{notice.title}</span>
          </div>
          <div className="truncate text-[11px] leading-[15px] text-text-secondary">
            {notice.body}
          </div>
        </button>
        <button
          type="button"
          aria-label="关闭提醒"
          className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-full text-text-tertiary hover:bg-hover axon-touch-target"
          onClick={() => {
            triggerHaptic('selection');
            onDismissNotice();
          }}
        >
          <CloseIcon size={14} />
        </button>
        <div
          aria-hidden="true"
          className="pointer-events-none absolute inset-x-0 bottom-0 h-[2.5px] bg-surface-sunken/70"
        >
          <div
            key={noticeKey}
            className={`mobile-island-timer h-full w-full ${isQuestion ? 'bg-gold' : 'bg-focus'}`}
            style={{ animationPlayState: paused ? 'paused' : 'running' }}
          />
        </div>
      </div>
    </div>
  );
};

/**
 * 移动端「App 内随身微岛」。
 *
 * 静息态彻底隐身（0px 占位、零外部高频订阅与定时器）；仅在以下跨页活跃事实时
 * 贴合顶栏下方滑出统一微岛卡：
 * 1. 通话最小化控制条（可一键静音、挂断或点按还原全屏）；
 * 2. 跨会话待确认提问提醒（亮琥珀点，一键直达确认）；
 * 3. 应用内新消息横幅（6.5 秒自动收口、上滑关闭、一键直达）；
 * 4. 跨页后台运行进度条（带阶段、计划进度刻度与直达）。
 */
export const MobileCompanionIsland: React.FC<MobileCompanionIslandProps> = React.memo(({
  enabled,
  isConnected,
  section,
  activeSessionId,
  inSessionDetail,
  callActive,
  callMinimized,
  workspaces,
  localNotice,
  personaName,
  visuals,
  onRestoreCall,
  onHangupCall,
  onOpenNoticeSession,
  onSelectWorkspaceSession,
  onDismissNotice,
}) => {
  if (!enabled) return null;

  if (callActive && callMinimized) {
    return (
      <MobileCallIslandPill
        personaName={personaName}
        visuals={visuals}
        onRestoreCall={onRestoreCall}
        onHangupCall={onHangupCall}
      />
    );
  }

  if (!isConnected) return null;

  const immediateState = resolveMobileIslandState({
    enabled: true,
    isConnected: true,
    section,
    activeSessionId,
    inSessionDetail,
    callActive: false,
    callMinimized: false,
    callPhase: 'idle',
    callMuted: false,
    callStartedAtMs: null,
    workspaces,
    turnProgress: EMPTY_TURN_PROGRESS,
    localNotice,
  });

  if (immediateState?.kind === 'question') {
    const title = immediateState.session.title || immediateState.workspace.name || '待确认会话';
    return (
      <div className="relative z-20 shrink-0 bg-canvas px-3 pt-1.5 pb-1">
        <div
          role="status"
          aria-live="polite"
          className="mobile-island-in flex items-center gap-2.5 rounded-2xl bg-island-surface hairline border-island-border shadow-island px-2.5 py-2"
        >
          <LivingPortrait
            visuals={visuals}
            name={personaName}
            size="sm"
            mood="attention"
            showStatusDot
          />
          <button
            type="button"
            className="min-w-0 flex-1 text-left mobile-pressable"
            onClick={() => {
              triggerHaptic('selection');
              onSelectWorkspaceSession(immediateState.workspace, immediateState.session);
            }}
          >
            <div className="flex items-center gap-1.5 text-[13px] leading-[18px] font-medium text-text-primary">
              <StateDot state="warning" />
              <span className="truncate">
                {immediateState.totalCount > 1
                  ? `${immediateState.totalCount} 项待确认`
                  : `${personaName} 等待你的确认`}
              </span>
            </div>
            <div className="truncate text-[11px] leading-[15px] text-text-secondary">
              {title}
            </div>
          </button>
          <Button
            variant="primary"
            size="sm"
            className="shrink-0 min-h-[34px] axon-touch-target mobile-pressable"
            onClick={() => {
              triggerHaptic('selection');
              onSelectWorkspaceSession(immediateState.workspace, immediateState.session);
            }}
          >
            去确认
          </Button>
        </div>
      </div>
    );
  }

  if (immediateState?.kind === 'alert') {
    return (
      <MobileAlertIslandCard
        notice={immediateState.notice}
        personaName={personaName}
        visuals={visuals}
        onOpenNoticeSession={onOpenNoticeSession}
        onDismissNotice={onDismissNotice}
      />
    );
  }

  return (
    <MobileProgressIslandCard
      section={section}
      activeSessionId={activeSessionId}
      inSessionDetail={inSessionDetail}
      workspaces={workspaces}
      personaName={personaName}
      visuals={visuals}
      onOpenNoticeSession={onOpenNoticeSession}
      onSelectWorkspaceSession={onSelectWorkspaceSession}
    />
  );
});
