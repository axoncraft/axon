import React from 'react';
import { MicrophoneIcon } from '../../icons';
import { usePersonaProfile } from '../../personaAssets';
import type { VoicePhase } from '../../speech/voiceProtocol';
import { LivingPortrait } from '../persona/LivingPortrait';
import { VoiceWave } from './VoiceWave';

/*
 * 微信式「按住说话」录音浮层。
 *
 * 只讲三件事：波形与时长证明麦克风真的在收，一句行动文案说清松手会发生什么，
 * 底部常驻上滑取消提示。取消态整卡转琥珀色，让人在松手前就知道这次不会留下文字。
 *
 * 它不持有手势也不碰语音控制器：按住与松手由按钮上的 useHoldToTalk 判定，
 * 这里只按 `phase` / `cancelArmed` / `transcribing` 三个事实渲染。
 */

/** 把毫秒折成 `0:03`。 */
function formatDuration(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1_000));
  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  return `${minutes}:${String(seconds).padStart(2, '0')}`;
}

export interface VoiceHoldToTalkLayerProps {
  /** 是否显示浮层。 */
  open: boolean;
  /** 语音控制器相位：arming 建连中，listening 正在收音。 */
  phase: VoicePhase;
  /** 实时中间转写文本；有内容时在浮层内即时回显。 */
  partial?: string;
  /** 已录时长。 */
  elapsedMs: number;
  /** 手指已滑入取消区。 */
  cancelArmed: boolean;
  /** 已松手、正在等待定稿落草稿。 */
  transcribing: boolean;
  /** 单轮上限，用于临近结束的软化提示。 */
  limitMs: number;
}

export const VoiceHoldToTalkLayer: React.FC<VoiceHoldToTalkLayerProps> = ({
  open,
  phase,
  partial = '',
  elapsedMs,
  cancelArmed,
  transcribing,
  limitMs,
}) => {
  const persona = usePersonaProfile(open);
  if (!open) return null;

  const arming = phase === 'arming';
  const nearLimit = !transcribing && elapsedMs >= limitMs - 10_000;
  const trimmedPartial = partial.trim();
  const hasPortrait = persona.visuals.baseUrl !== null;
  const headline = cancelArmed
    ? '松开取消'
    : transcribing
      ? '正在转写…'
      : arming
        ? '正在连接语音识别'
        : '松手转文字';
  const tone = cancelArmed
    ? 'text-gold-ink'
    : transcribing || arming
      ? 'text-text-secondary'
      : 'text-text-link';

  return (
    <div
      role="status"
      aria-live="polite"
      data-voice-hold={cancelArmed ? 'cancel' : transcribing ? 'transcribing' : 'recording'}
      className="pointer-events-none fixed inset-x-0 bottom-32 z-50 flex justify-center px-8"
    >
      <div
        className={`popover-up-in w-full max-w-[330px] rounded-[20px] bg-surface px-5 py-4 shadow-dock hairline transition-colors duration-150 ${
          cancelArmed ? 'border-gold/45' : 'border-border'
        }`}
      >
        <div className="flex items-center gap-3">
          {hasPortrait ? (
            <span aria-hidden="true" className="shrink-0">
              <LivingPortrait
                visuals={persona.visuals}
                name={persona.name || 'Axon'}
                size="sm"
                mood={cancelArmed ? 'attention' : transcribing || arming ? 'thinking' : 'listening'}
                audioReactive={!cancelArmed && !transcribing && !arming}
                active={open}
              />
            </span>
          ) : (
            <span
              aria-hidden="true"
              className={`flex h-9 w-9 shrink-0 items-center justify-center rounded-full ${
                cancelArmed ? 'bg-gold-soft text-gold-ink' : 'bg-focus-soft text-text-link'
              }`}
            >
              <MicrophoneIcon size={16} />
            </span>
          )}
          <span className={`flex min-w-0 flex-1 items-center justify-center ${tone}`}>
            <VoiceWave active={!transcribing && !arming} size="md" />
          </span>
          <span
            className={`w-10 shrink-0 text-right font-mono text-row font-medium tabular-nums ${
              nearLimit ? 'text-gold-ink' : 'text-text-secondary'
            }`}
          >
            {transcribing ? '' : formatDuration(elapsedMs)}
          </span>
        </div>
        {!cancelArmed && trimmedPartial.length > 0 && (
          <p className="mt-2.5 line-clamp-2 break-words text-body leading-5 text-text-primary">
            {trimmedPartial}
          </p>
        )}
        <div className="mt-3 flex items-center justify-between gap-2">
          <span className={`truncate text-row font-medium ${tone}`}>{headline}</span>
          <span className="shrink-0 text-meta text-text-tertiary">
            {cancelArmed ? '已在取消区' : '上滑取消'}
          </span>
        </div>
      </div>
    </div>
  );
};
