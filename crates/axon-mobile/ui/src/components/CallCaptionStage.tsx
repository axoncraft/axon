import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { VoiceWave } from '@axon/ui-core/components/conversation/VoiceWave';
import type { VoicePhase } from '@axon/ui-core/speech/voiceProtocol';
import { useCallStream, type CallLine } from './callStream';
import { initialOf } from './useCallPortraits';

const PHASE_LABEL: Record<Exclude<VoicePhase, 'idle'>, string> = {
  arming: '准备连接',
  listening: '聆听中',
  thinking: '思考中',
  speaking: '回复中',
  interrupted: '请继续说',
};

const EMPTY_STAGE_HINT: Record<VoicePhase, string> = {
  idle: '语音通道准备中…',
  arming: '正在建立语音连接…',
  listening: '正在聆听，请直接说话…',
  thinking: '正在理解您的问题…',
  speaking: '正在语音回复…',
  interrupted: '已打断，请继续说话…',
};

/** 38px 圆角方形头像：有图裁切铺满，缺图展示带角色底色的首字徽标。 */
export const CallAvatar: React.FC<{
  role: 'user' | 'assistant';
  name: string;
  portraitUrl: string | null;
  userAvatarUrl: string | null;
  size?: 'sm' | 'lg';
}> = ({ role, name, portraitUrl, userAvatarUrl, size = 'sm' }) => {
  const source = role === 'user' ? userAvatarUrl : portraitUrl;
  const fallback = role === 'user' ? '我' : 'A';
  const label = initialOf(name, fallback);
  const boxClass =
    size === 'lg'
      ? 'h-16 w-16 rounded-[18px] text-[22px] leading-none font-semibold'
      : 'h-[38px] w-[38px] rounded-[10px] text-[14px] leading-none font-semibold';
  const toneClass =
    role === 'user'
      ? 'bg-surface-sunken text-text-secondary'
      : 'bg-focus-soft text-text-link';

  return (
    <div
      className={`shrink-0 overflow-hidden border border-border-hairline shadow-card ${boxClass} ${toneClass}`}
    >
      {source !== null ? (
        <img src={source} alt="" aria-hidden="true" className="h-full w-full object-cover" />
      ) : (
        <div className="flex h-full w-full items-center justify-center">{label}</div>
      )}
    </div>
  );
};

/** 气泡左向小尖角：利用 currentColor 无缝衔接气泡底色与发丝描边。 */
const BubbleTail: React.FC<{ role: 'user' | 'assistant' }> = ({ role }) => {
  const colorClass = role === 'user' ? 'text-bubble' : 'text-surface';
  const strokeToken = role === 'user' ? 'var(--color-border-hairline)' : 'var(--color-border)';
  return (
    <svg
      aria-hidden="true"
      width="8"
      height="12"
      viewBox="0 0 8 12"
      className={`pointer-events-none absolute -left-[7px] top-[10px] ${colorClass}`}
    >
      <path
        d="M6.5 0.5 L1.2 5.2 Q0.4 6 1.2 6.8 L6.5 11.5 L8 11.5 L8 0.5 Z"
        fill="currentColor"
      />
      <path
        d="M6.5 0.8 L1.2 5.2 Q0.4 6 1.2 6.8 L6.5 11.2"
        fill="none"
        stroke={strokeToken}
        strokeWidth="1"
        strokeLinejoin="round"
      />
    </svg>
  );
};

/** 单条字幕行：左头像 + 右侧「说话人名字 + 左向尖角气泡」。 */
const CallBubbleRow = React.memo<{
  line: CallLine;
  streaming: boolean;
  speakerName: string;
  portraitUrl: string | null;
  userAvatarUrl: string | null;
}>(({ line, streaming, speakerName, portraitUrl, userAvatarUrl }) => {
  const isUser = line.role === 'user';
  return (
    <div className="call-caption-in flex w-full items-start gap-2.5">
      <CallAvatar
        role={line.role}
        name={speakerName}
        portraitUrl={portraitUrl}
        userAvatarUrl={userAvatarUrl}
      />
      <div className="flex min-w-0 flex-1 flex-col items-start">
        <div className="mb-1 flex items-center gap-1.5 pl-1.5">
          <span className="truncate text-[12px] leading-[16px] font-medium text-text-tertiary">
            {speakerName}
          </span>
          {streaming && (
            <span
              aria-hidden="true"
              className="call-stream-dot h-1.5 w-1.5 rounded-full bg-focus"
            />
          )}
        </div>
        <div
          className={`relative ml-1.5 max-w-[min(84%,30rem)] rounded-[14px] border px-3.5 py-2.5 text-[15px] leading-[23px] text-text-primary whitespace-pre-wrap break-words ${
            isUser
              ? 'border-border-hairline bg-bubble'
              : 'border-border bg-surface shadow-card'
          }`}
        >
          <BubbleTail role={line.role} />
          <span>{line.text}</span>
          {streaming && (
            <span
              aria-hidden="true"
              className="call-stream-cursor ml-1 inline-block h-[13px] w-[2px] rounded-full bg-text-tertiary align-[-2px]"
            />
          )}
        </div>
      </div>
    </div>
  );
});

/** 已有字幕时的 AI 思考占位行：保持对话节奏连贯。 */
const CallThinkingRow: React.FC<{
  personaName: string;
  portraitUrl: string | null;
}> = ({ personaName, portraitUrl }) => (
  <div className="call-caption-in flex w-full items-start gap-2.5">
    <CallAvatar
      role="assistant"
      name={personaName}
      portraitUrl={portraitUrl}
      userAvatarUrl={null}
    />
    <div className="flex min-w-0 flex-1 flex-col items-start">
      <div className="mb-1 pl-1.5">
        <span className="truncate text-[12px] leading-[16px] font-medium text-text-tertiary">
          {personaName}
        </span>
      </div>
      <div className="relative ml-1.5 inline-flex items-center gap-1.5 rounded-[14px] border border-border bg-surface px-3.5 py-2.5 text-[13px] leading-[20px] text-text-secondary shadow-card">
        <BubbleTail role="assistant" />
        <span>正在思考</span>
        <span aria-hidden="true" className="inline-flex items-center gap-1">
          <span className="call-thinking-dot call-thinking-dot-1 h-1 w-1 rounded-full bg-text-tertiary" />
          <span className="call-thinking-dot call-thinking-dot-2 h-1 w-1 rounded-full bg-text-tertiary" />
          <span className="call-thinking-dot call-thinking-dot-3 h-1 w-1 rounded-full bg-text-tertiary" />
        </span>
      </div>
    </div>
  </div>
);

/** 挂断键上方的紧凑声学状态胶囊：仅在已有字幕且语音活跃时呈现。 */
export const CallPhasePill: React.FC = () => {
  const stream = useCallStream();
  const hasContent = stream.lines.length > 0 || stream.draft !== null;
  if (!hasContent || stream.phase === 'idle') return null;

  const waveActive = stream.phase === 'listening' || stream.phase === 'speaking';
  const waveTone =
    stream.phase === 'speaking'
      ? 'text-ok-ink'
      : stream.phase === 'listening'
        ? 'text-text-link'
        : 'text-text-tertiary';

  return (
    <div
      role="status"
      aria-live="polite"
      className="inline-flex items-center gap-2 rounded-full border border-border-hairline bg-surface/85 px-3 py-1.5 text-[12px] leading-[16px] font-medium text-text-secondary shadow-card backdrop-blur-sm"
    >
      <VoiceWave active={waveActive} size="xs" className={waveTone} />
      <span>{PHASE_LABEL[stream.phase]}</span>
    </div>
  );
};

export interface CallCaptionStageProps {
  personaName: string;
  userName: string;
  portraitUrl: string | null;
  userAvatarUrl: string | null;
}

/**
 * 通话流式字幕舞台：
 * - 无字幕时居中展示人格头像、实时声波与中文指引；
 * - 有字幕时自上而下流式排列气泡；
 * - 内容超出可视高度时自动开启顶部渐隐遮罩并平滑滚动贴底，使旧消息向上淡出、新消息往上顶。
 */
export const CallCaptionStage = React.memo<CallCaptionStageProps>(({
  personaName,
  userName,
  portraitUrl,
  userAvatarUrl,
}) => {
  const stream = useCallStream();
  const viewportRef = useRef<HTMLDivElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const [overflowing, setOverflowing] = useState(false);

  const items: Array<{ line: CallLine; streaming: boolean }> = stream.lines.map((line) => ({
    line,
    streaming: false,
  }));
  if (stream.draft !== null && stream.draft.text.trim().length > 0) {
    items.push({ line: stream.draft, streaming: true });
  }
  const showThinking =
    items.length > 0 && stream.phase === 'thinking' && stream.draft === null;
  const totalRows = items.length + (showThinking ? 1 : 0);
  const hasRows = totalRows > 0;
  const draftLen = stream.draft?.text.length ?? 0;

  const prevRowCountRef = useRef(0);
  const prevHeightRef = useRef(0);

  const syncScroll = useCallback((rowAdded: boolean, forceInstant: boolean): void => {
    const viewport = viewportRef.current;
    const list = listRef.current;
    if (viewport === null || list === null) {
      setOverflowing(false);
      prevRowCountRef.current = 0;
      prevHeightRef.current = 0;
      return;
    }
    const nextHeight = list.scrollHeight;
    const clientHeight = viewport.clientHeight;
    const isOverflow = nextHeight > clientHeight + 2;
    setOverflowing((prev) => (prev === isOverflow ? prev : isOverflow));

    if (isOverflow) {
      const maxTop = Math.max(0, nextHeight - clientHeight);
      const distanceFromBottom = prevHeightRef.current - clientHeight - viewport.scrollTop;
      const nearBottom = prevHeightRef.current === 0 || distanceFromBottom <= 72;
      const heightChanged = nextHeight !== prevHeightRef.current;

      if (!forceInstant && rowAdded) {
        const reduced =
          typeof window !== 'undefined' &&
          window.matchMedia?.('(prefers-reduced-motion: reduce)').matches === true;
        viewport.scrollTo({
          top: maxTop,
          behavior: reduced ? 'auto' : 'smooth',
        });
      } else if (nearBottom && (forceInstant || heightChanged)) {
        viewport.scrollTop = maxTop;
      }
    }

    prevHeightRef.current = nextHeight;
  }, []);

  useEffect(() => {
    if (!hasRows) {
      setOverflowing(false);
      prevRowCountRef.current = 0;
      prevHeightRef.current = 0;
      return undefined;
    }
    const viewport = viewportRef.current;
    const list = listRef.current;
    if (viewport === null || list === null || typeof ResizeObserver === 'undefined') {
      return undefined;
    }
    const observer = new ResizeObserver(() => syncScroll(false, true));
    observer.observe(viewport);
    observer.observe(list);
    return () => observer.disconnect();
  }, [hasRows, syncScroll]);

  useLayoutEffect(() => {
    if (!hasRows) return;
    const rowAdded = totalRows > prevRowCountRef.current;
    syncScroll(rowAdded, false);
    prevRowCountRef.current = totalRows;
  }, [hasRows, totalRows, draftLen, showThinking, syncScroll]);

  if (totalRows === 0) {
    const waveActive = stream.phase === 'listening' || stream.phase === 'speaking';
    return (
      <div className="flex flex-1 min-h-0 w-full flex-col items-center justify-center gap-4 px-4 text-center">
        <div className="relative flex items-center justify-center">
          <span
            aria-hidden="true"
            className={`pointer-events-none absolute -inset-2 rounded-[24px] border border-focus/25 ${
              waveActive ? 'call-avatar-pulse' : 'opacity-40'
            }`}
          />
          <CallAvatar
            role="assistant"
            name={personaName}
            portraitUrl={portraitUrl}
            userAvatarUrl={null}
            size="lg"
          />
        </div>
        <div className="flex flex-col items-center gap-2">
          <VoiceWave active={waveActive} size="md" className="text-text-link" />
          <span className="text-[13px] leading-[20px] text-text-secondary">
            {EMPTY_STAGE_HINT[stream.phase]}
          </span>
        </div>
      </div>
    );
  }

  return (
    <div
      ref={viewportRef}
      data-call-caption-viewport="true"
      data-call-overflowing={overflowing ? 'true' : 'false'}
      className={`flex-1 min-h-0 w-full overflow-y-auto overscroll-y-contain ${
        overflowing ? 'call-caption-mask' : ''
      }`}
    >
      <div ref={listRef} className="flex w-full flex-col items-start gap-4 px-1 pt-2 pb-4">
        {items.map((item) => (
          <CallBubbleRow
            key={item.line.id}
            line={item.line}
            streaming={item.streaming}
            speakerName={item.line.role === 'user' ? userName : personaName}
            portraitUrl={portraitUrl}
            userAvatarUrl={userAvatarUrl}
          />
        ))}
        {showThinking && (
          <CallThinkingRow personaName={personaName} portraitUrl={portraitUrl} />
        )}
      </div>
    </div>
  );
});
