import React from 'react';
import { AlertCircleIcon, MicrophoneIcon, StopIcon } from '@axon/ui-core/icons';
import { LivingPortrait, type LivingPortraitMood } from '@axon/ui-core/components/persona/LivingPortrait';
import type { PersonaVisualBundle } from '@axon/ui-core/personaAssets';
import type { ComposerVoice } from '@axon/ui-core/components/conversation/useComposerVoice';
import { VoiceWave } from '@axon/ui-core/components/conversation/VoiceWave';
import { Banner, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import { Button } from '@axon/ui-core/components/ui/controls';
import { VOICE_PHASE_TEXT, type VoicePhase } from '@axon/ui-core/speech/voiceProtocol';
import type { WakeListenerStatus } from '@axon/ui-core/speech/wakeWord';

/*
 * 独立灵动岛的实时语音通话舞台。
 *
 * 与主窗口共用 `useComposerVoice`（全双工 `mode: 'conversation'` + 流式播报）与 `levelBus`：
 * - L2 活态头像随下行朗读与上行收音电平实时驱动口型和脉冲环；
 * - 麦克风授权引导改为内嵌卡片而非全屏模态框，由 ResizeObserver 自动撑开浮窗高度，
 *   彻底避免 356px 透明浮窗下遮罩外露与按钮裁切。
 */

export interface IslandCallStageProps {
  visuals: PersonaVisualBundle;
  name: string;
  voice: ComposerVoice;
  wakeStatus: WakeListenerStatus;
  lastWakeWord: string | null;
  active: boolean;
}

function callMood(phase: VoicePhase): LivingPortraitMood {
  if (phase === 'speaking') return 'speaking';
  if (phase === 'listening') return 'listening';
  if (phase === 'interrupted') return 'attention';
  if (phase === 'arming' || phase === 'thinking') return 'thinking';
  return 'idle';
}

function formatCallClock(ms: number): string {
  const totalSeconds = Math.max(0, Math.floor(ms / 1_000));
  const minutes = String(Math.floor(totalSeconds / 60)).padStart(2, '0');
  const seconds = String(totalSeconds % 60).padStart(2, '0');
  return `${minutes}:${seconds}`;
}

export const IslandCallStage: React.FC<IslandCallStageProps> = ({
  visuals,
  name,
  voice,
  wakeStatus,
  lastWakeWord,
  active: surfaceActive,
}) => {
  const inCall = voice.phase !== 'idle';
  const waveActive = voice.phase === 'listening' || voice.phase === 'speaking';
  const partial = voice.partial.trim();
  const phaseLabel =
    voice.phase === 'idle'
      ? wakeStatus.state === 'listening'
        ? wakeStatus.detail
        : '点击开始实时语音通话'
      : VOICE_PHASE_TEXT[voice.phase];

  return (
    <div className="flex flex-col items-center gap-3.5 px-4 py-4">
      <div className="relative flex flex-col items-center gap-2">
        <LivingPortrait
          visuals={visuals}
          name={name}
          size="xl"
          mood={callMood(voice.phase)}
          showStatusDot
          audioReactive={waveActive}
          active={surfaceActive}
        />
        <div className="flex items-center gap-1.5 text-meta text-text-secondary">
          {(voice.phase === 'arming' || voice.phase === 'thinking') && (
            <StateDot state="ongoing" tone="accent" />
          )}
          <span>{phaseLabel}</span>
          {inCall && voice.elapsedMs > 0 && (
            <span className="text-micro tabular-nums text-text-tertiary">
              {formatCallClock(voice.elapsedMs)}
            </span>
          )}
          {lastWakeWord !== null && inCall && (
            <span className="text-micro text-text-tertiary">（{lastWakeWord}）</span>
          )}
        </div>
      </div>

      {/* 麦克风首次授权 / 系统隐私修复：内嵌在浮窗内自动量高，杜绝全屏遮罩裁切。 */}
      {voice.permission !== null && (
        <div className="w-full rounded-md bg-surface hairline border-border p-3 space-y-2.5 text-left">
          <div className="flex items-center gap-1.5">
            <MicrophoneIcon size={13} className="shrink-0 text-text-link" />
            <Text size="row" strong>
              {voice.permission.title}
            </Text>
          </div>
          <Text size="xs" tone="secondary" className="block leading-5 select-text">
            {voice.permission.description}
          </Text>
          <div className="flex flex-wrap items-center justify-end gap-1.5 pt-0.5">
            <Button variant="outline" size="sm" onClick={voice.dismissPermission}>
              取消
            </Button>
            {voice.permission.kind === 'first-use' ? (
              <Button variant="primary" size="sm" onClick={voice.confirmPermission}>
                允许使用麦克风
              </Button>
            ) : (
              <>
                {voice.permission.canOpenSettings && (
                  <Button variant="outline" size="sm" onClick={voice.openSettings}>
                    {voice.permission.settingsLabel}
                  </Button>
                )}
                <Button variant="primary" size="sm" onClick={voice.retryPermission}>
                  重新检测
                </Button>
              </>
            )}
          </div>
        </div>
      )}

      <div
        data-allow-native-menu
        className="w-full min-h-[46px] rounded-sm bg-surface-sunken hairline border-border-hairline px-3 py-2 flex items-center justify-between gap-2.5"
      >
        <span className="min-w-0 flex-1 line-clamp-2 text-row text-text-primary leading-snug select-text">
          {partial.length > 0
            ? partial
            : voice.phase === 'listening'
              ? '请直接说话…'
              : voice.phase === 'speaking'
                ? '正在语音回复…'
                : voice.phase === 'thinking'
                  ? '正在思考…'
                  : '准备就绪'}
        </span>
        <VoiceWave
          active={waveActive}
          size="md"
          className={`shrink-0 ${waveActive ? 'text-text-link' : 'text-text-tertiary'}`}
        />
      </div>

      {voice.error !== null && (
        <div className="w-full">
          <Banner tone="danger" icon={<AlertCircleIcon size={13} />} title={voice.error} />
        </div>
      )}

      <div className="w-full flex items-center justify-center gap-2 pt-0.5">
        {!inCall ? (
          <Button variant="primary" size="md" onClick={voice.toggle} className="w-full">
            <MicrophoneIcon size={14} />
            开始语音通话
          </Button>
        ) : (
          <>
            {voice.phase === 'listening' && partial.length > 0 && (
              <Button variant="outline" size="sm" onClick={voice.commitUtterance}>
                立即发送
              </Button>
            )}
            {voice.phase === 'speaking' && (
              <Button variant="outline" size="sm" onClick={voice.interrupt}>
                打断
              </Button>
            )}
            <Button variant="danger" size="sm" onClick={voice.finish} className="flex-1">
              <StopIcon size={13} />
              结束通话
            </Button>
          </>
        )}
      </div>
    </div>
  );
};
