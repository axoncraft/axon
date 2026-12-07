import React, { useEffect, useRef, useState } from 'react';
import { Text } from '@axon/ui-core/components/ui/surfaces';
import { useFocusTrap } from '@axon/ui-core/components/ui/useFocusTrap';
import {
  registerBackHandler,
  registerBackgroundHandler,
  triggerHaptic,
} from '../layout/nativeBridge';
import { resetCallStream, useCallStream } from './callStream';

/** 电话听筒：挂断靠 rotate-[135deg] 摆成真实系统里的挂断姿态。 */
export const PhoneHandsetIcon: React.FC<{ size?: number }> = ({ size = 22 }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
    <path
      d="M6.6 10.8c1.4 2.6 3.6 4.8 6.2 6.2l1.9-1.9c.3-.3.7-.4 1.1-.2 1.1.4 2.3.6 3.5.6.6 0 1 .4 1 1V19c0 .6-.4 1-1 1C10.9 20 4 13.1 4 4.5c0-.6.4-1 1-1h2.5c.6 0 1 .4 1 1 0 1.2.2 2.4.6 3.5.1.4 0 .8-.2 1.1l-1.9 1.9z"
      fill="currentColor"
    />
  </svg>
);

export interface MobileIncomingCallProps {
  open: boolean;
  /** 矮屏横屏态：左右分栏避免字幕被压缩。 */
  shortViewport?: boolean;
  /** 知微的形象照 data URL；为空时退回文字占位。 */
  portraitUrl: string | null;
  /** 先生自己的头像 data URL（identity 目录）；为空时画默认头像。 */
  userAvatarUrl: string | null;
  /** 挂断：关掉这一层并结束当前语音会话。 */
  onHangup: () => void;
}

/** 秒数转 mm:ss：通话计时只做视觉，不参与任何会话状态。 */
function callClock(seconds: number): string {
  const minutes = Math.floor(seconds / 60);
  const rest = seconds % 60;
  return `${String(minutes).padStart(2, '0')}:${String(rest).padStart(2, '0')}`;
}

/** 28px 圆头像；没有图就用姓氏首字兜底，不留空洞。 */
const CallAvatar: React.FC<{
  role: 'user' | 'assistant';
  portraitUrl: string | null;
  userAvatarUrl: string | null;
}> = ({ role, portraitUrl, userAvatarUrl }) => {
  const source = role === 'user' ? userAvatarUrl : portraitUrl;
  const label = role === 'user' ? '先' : '知';
  return (
    <div className="h-7 w-7 shrink-0 overflow-hidden rounded-full ring-1 ring-border-hairline bg-surface-sunken">
      {source !== null ? (
        <img src={source} alt="" aria-hidden="true" className="h-full w-full object-cover" />
      ) : (
        <div className="flex h-full w-full items-center justify-center text-[12px] leading-none text-text-secondary">
          {label}
        </div>
      )}
    </div>
  );
};

/**
 * 通话字幕区。
 *
 * 只在这里订阅 callStream：识别中间结果每秒变几次，重渲染被限定在字幕块内，
 * 通话页的计时、头像与背景都不跟着重建。可见行固定最多三条，超出的整行丢弃，
 * 顶部由遮罩做渐隐：历史条目是「向上淡出」，而不是无限堆 DOM。
 */
const CallCaptions: React.FC<{
  portraitUrl: string | null;
  userAvatarUrl: string | null;
}> = ({ portraitUrl, userAvatarUrl }) => {
  const stream = useCallStream();
  const rows: Array<{ key: string; role: 'user' | 'assistant'; text: string }> = [];
  for (const line of stream.lines) {
    rows.push({ key: `line:${line.id}`, role: line.role, text: line.text });
  }
  if (stream.draft !== null && stream.draft.text.length > 0) {
    rows.push({ key: 'draft', role: stream.draft.role, text: stream.draft.text });
  }
  const visible = rows.slice(-3);
  if (visible.length === 0) return null;

  return (
    <div className="call-caption-mask flex w-full flex-col items-start gap-3 px-1">
      {visible.map((row) => (
        <div key={row.key} className="call-caption-in flex w-full items-start justify-start gap-2">
          <CallAvatar role={row.role} portraitUrl={portraitUrl} userAvatarUrl={userAvatarUrl} />
          <div
            className={`min-w-0 max-w-[70%] overflow-hidden rounded-[18px] px-4 py-2.5 text-[14px] leading-[21px] whitespace-pre-wrap break-words line-clamp-4 ${
              row.role === 'user'
                ? 'bg-bubble text-text-primary'
                : 'bg-surface text-text-primary ring-1 ring-border-hairline'
            }`}
          >
            {row.text}
          </div>
        </div>
      ))}
    </div>
  );
};

/**
 * 移动端模拟通话页：把正在进行的语音会话画成系统电话的观感。
 *
 * 背景跟随主题：画布色托底 + 两层缓慢漂移的主题色光晕，不放头像。
 * 顶部只留一行「正在与 知微 通话中」和计时；字幕全部靠左、自上而下排列，
 * 最早一条在顶部遮罩里淡出，新一条从下方顶上来。点首屏电话键就进这一页，挂断即退出。
 *
 * 每次打开都先清空字幕仓库：从历史会话里重新拨号时，上一通（或历史回放）的
 * 语音条目不能串进这一通。
 */
export const MobileIncomingCall: React.FC<MobileIncomingCallProps> = ({
  open,
  shortViewport = false,
  portraitUrl,
  userAvatarUrl,
  onHangup,
}) => {
  const [seconds, setSeconds] = useState(0);
  const dialogRef = useRef<HTMLDivElement | null>(null);
  const onHangupRef = useRef(onHangup);
  onHangupRef.current = onHangup;

  useFocusTrap(dialogRef, open);

  useEffect(() => {
    if (!open) return undefined;
    resetCallStream();
    setSeconds(0);
    const timer = window.setInterval(() => setSeconds((value) => value + 1), 1000);
    const offBack = registerBackHandler(() => {
      onHangupRef.current();
      return true;
    });
    const offBg = registerBackgroundHandler(() => {
      onHangupRef.current();
    });
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key !== 'Escape') return;
      event.preventDefault();
      onHangupRef.current();
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      window.clearInterval(timer);
      offBack();
      offBg();
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [open]);

  if (!open) return null;
  return (
    <div
      ref={dialogRef}
      role="dialog"
      aria-modal="true"
      aria-label="语音通话"
      tabIndex={-1}
      className="fixed inset-x-0 top-0 z-50 flex flex-col overflow-hidden bg-canvas focus:outline-none"
      style={{
        height: 'var(--app-viewport-height, 100dvh)',
        paddingTop: 'var(--safe-top)',
        paddingBottom: 'var(--effective-safe-bottom, var(--safe-bottom))',
        paddingLeft: 'var(--safe-left)',
        paddingRight: 'var(--safe-right)',
      }}
    >
      {/* 通话底：一层静态渐变托底，两层光晕走 CSS 动画，不进 React 渲染循环。 */}
      <div
        aria-hidden="true"
        className="absolute inset-0"
        style={{
          background:
            'radial-gradient(135% 95% at 50% 0%, var(--color-surface) 0%, var(--color-canvas) 54%, var(--color-canvas) 100%)',
        }}
      />
      <div aria-hidden="true" className="call-glow call-glow-a" />
      <div aria-hidden="true" className="call-glow call-glow-b" />
      {shortViewport ? (
        <div className="relative z-10 flex flex-1 min-h-0 flex-row items-stretch gap-6 px-5 py-4">
          <div className="shrink-0 w-44 flex flex-col items-center justify-center gap-4">
            <div className="flex flex-col items-center gap-1 text-text-secondary">
              <Text size="micro" className="text-text-secondary">
                正在与 知微 通话中
              </Text>
              <Text size="micro" className="text-text-tertiary tabular-nums">
                {callClock(seconds)}
              </Text>
            </div>
            <button
              type="button"
              aria-label="挂断"
              className="mobile-pressable flex h-14 w-14 items-center justify-center rounded-full bg-call-hangup text-white shadow-lg"
              onClick={() => {
                triggerHaptic('selection');
                onHangup();
              }}
            >
              <span className="rotate-[135deg]">
                <PhoneHandsetIcon size={24} />
              </span>
            </button>
          </div>
          <div className="flex min-h-0 flex-1 flex-col justify-end overflow-hidden">
            <CallCaptions portraitUrl={portraitUrl} userAvatarUrl={userAvatarUrl} />
          </div>
        </div>
      ) : (
        <div className="relative z-10 flex flex-1 flex-col px-5 pb-8 pt-6">
          <div className="flex flex-col items-center gap-1 text-text-secondary">
            <Text size="micro" className="text-text-secondary">
              正在与 知微 通话中
            </Text>
            <Text size="micro" className="text-text-tertiary tabular-nums">
              {callClock(seconds)}
            </Text>
          </div>

          {/* 字幕区吃掉顶部信息与挂断键之间的全部高度：内容再多也只在本区内滚动裁切，
          挂断键永远留在屏内。 */}
          <div className="flex min-h-0 w-full flex-1 flex-col justify-end overflow-hidden">
            <CallCaptions portraitUrl={portraitUrl} userAvatarUrl={userAvatarUrl} />
          </div>

          <div className="mt-6 flex w-full items-center justify-center">
            <button
              type="button"
              aria-label="挂断"
              className="mobile-pressable flex h-16 w-16 items-center justify-center rounded-full bg-call-hangup text-white shadow-lg"
              onClick={() => {
                triggerHaptic('selection');
                onHangup();
              }}
            >
              <span className="rotate-[135deg]">
                <PhoneHandsetIcon size={26} />
              </span>
            </button>
          </div>
        </div>
      )}
    </div>
  );
};
