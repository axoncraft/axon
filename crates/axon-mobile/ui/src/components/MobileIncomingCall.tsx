import React, { useEffect, useRef, useState } from 'react';
import { useFocusTrap } from '@axon/ui-core/components/ui/useFocusTrap';
import {
  registerBackHandler,
  registerBackgroundHandler,
  triggerHaptic,
} from '../layout/nativeBridge';
import { formatCallClock, useCallStream } from './callStream';
import { CallCaptionStage, CallPhasePill } from './CallCaptionStage';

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
  /** 人格名称：来自 SOUL.md 的 identity.name。 */
  personaName?: string;
  /** 用户称呼：来自 SOUL.md 的 identity.address。 */
  userName?: string;
  /** 人格头像 data URL；为空时退回首字头像。 */
  portraitUrl: string | null;
  /** 用户头像 data URL；为空时退回首字头像。 */
  userAvatarUrl: string | null;
  /** 挂断：关掉这一层并结束当前语音会话。 */
  onHangup: () => void;
}

/** 独立通话计时器：1Hz 更新只刷新这一枚文本，不触发整棵通话舞台重渲染。 */
const CallClock: React.FC = () => {
  const [seconds, setSeconds] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(() => setSeconds((value) => value + 1), 1000);
    return () => window.clearInterval(timer);
  }, []);
  return (
    <span className="mt-1 text-[13px] leading-[20px] font-medium tracking-[0.06em] text-text-secondary tabular-nums">
      {formatCallClock(seconds)}
    </span>
  );
};

/** 监控语音会话意外回落：权限拒绝、建连失败、超时或断开时自动收起遮罩，露回底层错误提示。 */
const CallPhaseGuard: React.FC<{ onClosed: () => void }> = ({ onClosed }) => {
  const { phase } = useCallStream();
  const seenActiveRef = useRef(false);
  const onClosedRef = useRef(onClosed);
  onClosedRef.current = onClosed;

  useEffect(() => {
    if (phase !== 'idle') {
      seenActiveRef.current = true;
      return undefined;
    }
    if (seenActiveRef.current) {
      onClosedRef.current();
      return undefined;
    }
    // 发起通话后 500ms 内仍未进入 arming（例如语音运行时缺失或同步被拒），自动收起遮罩。
    const fallbackTimer = window.setTimeout(() => {
      if (!seenActiveRef.current) {
        onClosedRef.current();
      }
    }, 500);
    return () => window.clearTimeout(fallbackTimer);
  }, [phase]);

  return null;
};

/** 顶部通话状态头：实时状态呼吸点 + 「与 <人格名> 通话中」 + 独立计时。 */
const CallHeaderStatus: React.FC<{ personaName: string }> = ({ personaName }) => (
  <div className="flex max-w-full flex-col items-center text-center">
    <div className="flex max-w-full items-center justify-center gap-2">
      <span className="relative flex h-2.5 w-2.5 shrink-0 items-center justify-center">
        <span
          aria-hidden="true"
          className="call-live-ring absolute inset-0 rounded-full bg-ok/50"
        />
        <span aria-hidden="true" className="relative h-2 w-2 rounded-full bg-ok" />
      </span>
      <span className="truncate text-[18px] leading-[26px] font-semibold tracking-tight text-text-primary">
        {`与 ${personaName} 通话中`}
      </span>
    </div>
    <CallClock />
  </div>
);

/**
 * 移动端语音通话页：
 *
 * - 背景复用主题画布、托盘与微晶噪点层，辅以两层合成层主题光晕；
 * - 顶部显示人格名「与 xx 通话中」及正下方的等宽通话计时；
 * - 中部字幕舞台自上而下流式渲染说话人头像、名字与气泡，满屏后上方自然渐隐消失、下方往上顶；
 * - 底部保留实时阶段声波胶囊与红色挂断键。
 */
export const MobileIncomingCall: React.FC<MobileIncomingCallProps> = ({
  open,
  shortViewport = false,
  personaName = 'Axon',
  userName = '我',
  portraitUrl,
  userAvatarUrl,
  onHangup,
}) => {
  const dialogRef = useRef<HTMLDivElement | null>(null);
  const onHangupRef = useRef(onHangup);
  onHangupRef.current = onHangup;

  useFocusTrap(dialogRef, open);

  useEffect(() => {
    if (!open) return undefined;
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
      offBack();
      offBg();
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [open]);

  if (!open) return null;

  const handleHangupClick = (): void => {
    triggerHaptic('selection');
    onHangup();
  };

  return (
    <div
      ref={dialogRef}
      role="dialog"
      aria-modal="true"
      aria-label={`与 ${personaName} 语音通话`}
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
      <CallPhaseGuard onClosed={onHangup} />
      {/* 通话背景层：主题托底渐变 + 静态微晶噪点 + 合成层慢速光晕。 */}
      <div aria-hidden="true" className="call-backdrop pointer-events-none absolute inset-0" />
      <div aria-hidden="true" className="noise-underlay pointer-events-none absolute inset-0" />
      <div aria-hidden="true" className="call-glow call-glow-a" />
      <div aria-hidden="true" className="call-glow call-glow-b" />

      {shortViewport ? (
        <div className="relative z-10 flex min-h-0 flex-1 flex-row items-stretch gap-5 px-5 py-4">
          <div className="flex w-48 shrink-0 flex-col items-center justify-center gap-4">
            <CallHeaderStatus personaName={personaName} />
            <CallPhasePill />
            <div className="flex flex-col items-center gap-1.5">
              <button
                type="button"
                aria-label="挂断"
                className="mobile-pressable flex h-14 w-14 items-center justify-center rounded-full bg-call-hangup text-white shadow-panel"
                onClick={handleHangupClick}
              >
                <span className="rotate-[135deg]">
                  <PhoneHandsetIcon size={24} />
                </span>
              </button>
              <span className="text-[12px] leading-[16px] text-text-tertiary">挂断</span>
            </div>
          </div>
          <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
            <CallCaptionStage
              personaName={personaName}
              userName={userName}
              portraitUrl={portraitUrl}
              userAvatarUrl={userAvatarUrl}
            />
          </div>
        </div>
      ) : (
        <div className="relative z-10 mx-auto flex min-h-0 w-full max-w-[600px] flex-1 flex-col">
          <div className="shrink-0 px-5 pb-4 pt-6">
            <CallHeaderStatus personaName={personaName} />
          </div>

          <div className="flex min-h-0 w-full flex-1 flex-col px-4">
            <CallCaptionStage
              personaName={personaName}
              userName={userName}
              portraitUrl={portraitUrl}
              userAvatarUrl={userAvatarUrl}
            />
          </div>

          <div className="shrink-0 flex flex-col items-center gap-3 px-5 pb-6 pt-3">
            <CallPhasePill />
            <div className="flex flex-col items-center gap-1.5">
              <button
                type="button"
                aria-label="挂断"
                className="mobile-pressable flex h-16 w-16 items-center justify-center rounded-full bg-call-hangup text-white shadow-panel"
                onClick={handleHangupClick}
              >
                <span className="rotate-[135deg]">
                  <PhoneHandsetIcon size={26} />
                </span>
              </button>
              <span className="text-[12px] leading-[16px] text-text-tertiary">挂断</span>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
