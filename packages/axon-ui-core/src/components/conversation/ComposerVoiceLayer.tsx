import React from 'react';
import { AlertCircleIcon, MicrophoneIcon } from '../../icons';
import type { ComposerPermissionPrompt, ComposerVoice } from './useComposerVoice';
import type { VoicePhase } from '../../speech/voiceProtocol';
import { usePersonaProfile } from '../../personaAssets';
import { LivingPortrait, type LivingPortraitMood } from '../persona/LivingPortrait';
import { VoiceWave } from './VoiceWave';
import { VoiceHoldPrompt } from './VoiceHoldProgress';
import { Banner, Chip, StateDot, type ChipTone } from '../ui/surfaces';
import { Kbd } from '../ui/controls';
import { Dialog } from '../ui/overlays';

/*
 * 语音呈现由两层组成：
 * 1. 融入输入坞内部顶端的声学舞台（`ComposerVoiceBar`）与蓄力提示带（`VoiceHoldPrompt`），
 *    与输入坞双层同心边框形成一个整体；
 * 2. 坞外的错误提示条与原生授权引导弹窗（`ComposerVoiceLayer`）。
 *
 * 设计约束：
 * - 单一焦点：同一时刻只强调当前相位或实时转写，不堆叠计时器与多层标签；
 * - 四态一眼可辨：准备/思考用 `.state-spinner`，聆听（皇家蓝）与播报（清透绿）均由实测电平驱动声波，
 *   打断取琥珀提示继续说话；
 * - 全部颜色取 `tokens.css`，动效只作用于 `transform` 与 `opacity`。
 */

/** 准备期超过这个时长就说明正在冷启动建连：给出诚实的等待预期。 */
const COLD_START_HINT_MS = 3_000;

interface PhasePresentation {
  /** 语义胶囊短词。 */
  chip: string;
  chipTone: ChipTone;
  /** 没有实时转写时的单一焦点行动句。 */
  headline: string;
  /** 圆形声学徽章配色。 */
  orbClass: string;
  /** 外扩呼吸环边框色；非发声/收音态不画呼吸环。 */
  ringClass: string | null;
  /** 主文案墨色。 */
  textClass: string;
  glyph: 'wave' | 'spin-accent' | 'spin-neutral' | 'dot';
  /** 是否挂文字光泽掠影（仅思考态）。 */
  shimmer?: boolean;
}

const PHASE_VIEW: Record<Exclude<VoicePhase, 'idle'>, PhasePresentation> = {
  arming: {
    chip: '准备',
    chipTone: 'accent',
    headline: '正在准备语音会话',
    orbClass: 'bg-focus-soft text-text-link',
    ringClass: null,
    textClass: 'text-text-link',
    glyph: 'spin-accent',
  },
  listening: {
    chip: '聆听',
    chipTone: 'accent',
    headline: '正在聆听，请直接说',
    orbClass: 'bg-focus-soft text-text-link',
    ringClass: 'border-focus/45',
    textClass: 'text-text-link',
    glyph: 'wave',
  },
  thinking: {
    chip: '思考',
    chipTone: 'neutral',
    headline: '正在思考回复',
    orbClass: 'bg-surface text-text-secondary hairline border-border',
    ringClass: null,
    textClass: 'text-text-secondary',
    glyph: 'spin-neutral',
    shimmer: true,
  },
  speaking: {
    chip: '播报',
    chipTone: 'ok',
    headline: '正在语音回复',
    orbClass: 'bg-ok-soft text-ok-ink',
    ringClass: 'border-ok/45',
    textClass: 'text-ok-ink',
    glyph: 'wave',
  },
  interrupted: {
    chip: '已打断',
    chipTone: 'warning',
    headline: '请继续说',
    orbClass: 'bg-gold-soft text-gold-ink',
    ringClass: null,
    textClass: 'text-text-primary',
    glyph: 'dot',
  },
};

function portraitMoodForVoice(phase: Exclude<VoicePhase, 'idle'>): LivingPortraitMood {
  if (phase === 'speaking') return 'speaking';
  if (phase === 'listening') return 'listening';
  if (phase === 'interrupted') return 'attention';
  return 'thinking';
}

/**
 * 输入坞内部的语音声学舞台；待机且未在蓄力时不渲染，不占任何高度。
 */
export const ComposerVoiceBar: React.FC<{ voice: ComposerVoice }> = ({ voice }) => {
  const persona = usePersonaProfile(voice.phase !== 'idle');

  if (voice.phase === 'idle') {
    return <VoiceHoldPrompt progress={voice.holdProgress} />;
  }

  const view = PHASE_VIEW[voice.phase];
  const partial = (voice.partial ?? '').trim();
  const hasPartial = voice.phase === 'listening' && partial.length > 0;
  const waveActive = voice.phase === 'listening' || voice.phase === 'speaking';
  const hasPortrait = persona.visuals.baseUrl !== null;
  const headline =
    hasPartial
      ? partial
      : voice.phase === 'arming' && voice.elapsedMs >= COLD_START_HINT_MS
        ? '正在连接语音提供方'
        : view.headline;

  return (
    <div
      role="status"
      aria-live="polite"
      data-voice-status={voice.phase}
      className="popover-up-in bg-surface-sunken/45 hairline-b border-border-hairline"
    >
      <div className="flex min-w-0 items-center gap-3 px-3.5 py-2.5">
        {/* 左段：有形象资产时展示 32x32 活态头像（电平驱动口型与脉冲环），无资产时回落至声学徽章。 */}
        {hasPortrait ? (
          <LivingPortrait
            visuals={persona.visuals}
            name={persona.name || 'Axon'}
            size="sm"
            mood={portraitMoodForVoice(voice.phase)}
            audioReactive={waveActive}
          />
        ) : (
          <span
            aria-hidden="true"
            className={`relative flex h-8 w-8 shrink-0 items-center justify-center rounded-full ${view.orbClass}`}
          >
            {view.ringClass !== null && (
              <span
                className={`voice-orb-ring pointer-events-none absolute inset-0 rounded-full border ${view.ringClass}`}
              />
            )}
            {view.glyph === 'wave' ? (
              <VoiceWave active={waveActive} size="sm" />
            ) : view.glyph === 'spin-accent' ? (
              <StateDot state="ongoing" tone="accent" />
            ) : view.glyph === 'spin-neutral' ? (
              <StateDot state="ongoing" tone="default" />
            ) : (
              <span className="h-2 w-2 rounded-full bg-current" />
            )}
          </span>
        )}

        {/* 中段：单一状态焦点（语义胶囊 + 实时转写或简洁行动句）。 */}
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <Chip tone={view.chipTone}>{view.chip}</Chip>
          <span
            className={`min-w-0 flex-1 truncate text-row font-medium ${
              hasPartial ? 'text-text-primary' : view.textClass
            } ${view.shimmer ? 'shimmer-text-active' : ''}`}
          >
            {headline}
          </span>
        </div>

        {/* 右段：聆听有转写时提供一键发送，播报态提供一键打断，所有活跃态提供结束入口与 Esc 键帽提示。 */}
        <div className="flex shrink-0 items-center gap-1.5">
          {hasPartial && (
            <button
              type="button"
              onClick={voice.commitUtterance}
              aria-label="立即发送当前语音"
              className="btn-tactile inline-flex h-6 items-center justify-center rounded-full bg-surface px-2.5 text-meta font-medium text-text-primary hairline border-border-input hover:bg-hover focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus"
            >
              发送
            </button>
          )}
          {voice.phase === 'speaking' && (
            <button
              type="button"
              onClick={voice.interrupt}
              className="btn-tactile inline-flex h-6 items-center justify-center rounded-full bg-surface px-2.5 text-meta font-medium text-text-primary hairline border-border-input hover:bg-hover focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus"
            >
              打断
            </button>
          )}
          <button
            type="button"
            onClick={voice.finish}
            aria-label="结束语音对话（Esc）"
            className="btn-tactile inline-flex h-6 items-center gap-1.5 rounded-full px-2 text-meta text-text-secondary hover:bg-hover hover:text-text-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus"
          >
            <span>结束</span>
            <Kbd keys={['Esc']} />
          </button>
        </div>
      </div>
      {voice.holdProgress > 0 && <VoiceHoldPrompt progress={voice.holdProgress} closing />}
    </div>
  );
};

/** 失败结论用 Banner 表达，入口随后由控制器复位。 */
export const ComposerVoiceError: React.FC<{ message: string }> = ({ message }) => (
  <div role="alert" className="mb-2">
    <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={message} />
  </div>
);

/** 原生麦克风授权引导：一次性说明与系统拦截共用一套几何，动作不同。 */
export const ComposerVoicePermissionDialog: React.FC<{
  prompt: ComposerPermissionPrompt;
  onConfirm: () => void;
  onDismiss: () => void;
  onOpenSettings: () => void;
  onRetry: () => void;
}> = ({ prompt, onConfirm, onDismiss, onOpenSettings, onRetry }) => {
  const blocked = prompt.kind === 'system';
  return (
    <Dialog
      open
      onClose={onDismiss}
      title={prompt.title}
      size="sm"
      hint={blocked ? '系统设置里的开关改动后，回到这里重新检测即可生效。' : undefined}
      primary={{
        label: blocked ? '重新检测' : '允许使用麦克风',
        onClick: blocked ? onRetry : onConfirm,
      }}
      secondary={
        blocked && prompt.canOpenSettings
          ? { label: prompt.settingsLabel, onClick: onOpenSettings }
          : { label: '暂不使用', onClick: onDismiss }
      }
    >
      <div className="space-y-3">
        <p className="whitespace-pre-wrap break-words text-row text-text-prose">
          {prompt.description}
        </p>
        {!blocked && (
          <div className="flex items-center gap-2.5 rounded-sm bg-surface-sunken px-3 py-2">
            <MicrophoneIcon size={14} className="shrink-0 text-text-link" />
            <span className="min-w-0 flex-1 text-meta text-text-secondary">
              长按空格 3 秒随时开启连续对话，按 Esc 或切走窗口立即关麦
            </span>
            <VoiceWave active={false} size="xs" className="text-text-tertiary" />
          </div>
        )}
      </div>
    </Dialog>
  );
};

/** 坞外的语音覆盖层：失败回执与授权引导。 */
export const ComposerVoiceLayer: React.FC<{ voice: ComposerVoice }> = ({ voice }) => {
  return (
    <>
      {voice.error !== null && <ComposerVoiceError message={voice.error} />}
      {voice.permission !== null && (
        <ComposerVoicePermissionDialog
          prompt={voice.permission}
          onConfirm={voice.confirmPermission}
          onDismiss={voice.dismissPermission}
          onOpenSettings={voice.openSettings}
          onRetry={voice.retryPermission}
        />
      )}
    </>
  );
};
