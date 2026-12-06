import React, { useEffect, useState } from 'react';
import { Text } from '@axon/ui-core/components/ui/surfaces';
import { triggerHaptic } from '../layout/nativeBridge';
import { useCallStream } from './callStream';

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

/**
 * 通话字幕区。
 *
 * 只在这里订阅 callStream：识别中间结果每秒变几次，重渲染被限定在字幕块内，
 * 通话页的计时、头像与背景都不跟着重建。可见行固定最多三条，超出的整行丢弃，
 * 顶部由遮罩做渐隐：历史条目是「向上淡出」，而不是无限堆 DOM。
 */
const CallCaptions: React.FC = () => {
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
        <div key={row.key} className="call-caption-in flex w-full justify-start">
          <div
            className={`max-w-[78%] rounded-[18px] px-4 py-2.5 text-[14px] leading-[21px] whitespace-pre-wrap break-words ${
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
 * 字幕占中下部主视觉，全部靠左、自上而下排列；最早一条在顶部遮罩里淡出，
 * 新一条从下方顶上来。点首屏电话键就进这一页，挂断即退出。
 */
export const MobileIncomingCall: React.FC<MobileIncomingCallProps> = ({ open, onHangup }) => {
  const [seconds, setSeconds] = useState(0);

  useEffect(() => {
    if (!open) {
      setSeconds(0);
      return undefined;
    }
    const timer = window.setInterval(() => setSeconds((value) => value + 1), 1000);
    return () => window.clearInterval(timer);
  }, [open]);

  if (!open) return null;
  return (
    <div
      className="fixed inset-0 z-50 flex flex-col overflow-hidden bg-canvas"
      style={{
        paddingTop: 'var(--safe-top)',
        paddingBottom: 'var(--safe-bottom)',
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
      <div className="relative z-10 flex flex-1 flex-col px-5 pb-8 pt-6">
        <div className="flex flex-col items-center gap-1 text-text-secondary">
          <Text size="micro" className="tracking-[0.18em]">
            AXON 通话
          </Text>
          <Text size="micro" className="text-text-tertiary tabular-nums">
            {callClock(seconds)}
          </Text>
        </div>

        <div className="flex flex-1 flex-col items-center justify-center gap-1">
          <Text size="sm" strong className="text-text-primary">
            知微
          </Text>
          <Text size="micro" className="text-text-tertiary">
            正在通话
          </Text>
        </div>

        <div className="flex min-h-[104px] w-full flex-col justify-end">
          <CallCaptions />
        </div>

        <div className="mt-6 flex w-full items-center justify-center">
          <button
            type="button"
            aria-label="挂断"
            className="mobile-pressable flex h-16 w-16 items-center justify-center rounded-full bg-[#e5484d] text-white shadow-lg"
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
    </div>
  );
};
