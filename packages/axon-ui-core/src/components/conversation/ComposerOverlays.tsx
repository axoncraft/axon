import React from 'react';
import type { VoicePhase } from '../../speech/voiceProtocol';
import { ContextMenu, type ContextMenuState } from '../ui/ContextMenu';
import { Dialog } from '../ui/overlays';
import { ImageLightbox } from './ImageLightbox';
import { VoiceHoldToTalkLayer } from './VoiceHoldToTalkLayer';

export interface ComposerOverlaysProps {
  mobile: boolean;
  compact: boolean;
  menu: ContextMenuState | null;
  onCloseMenu: () => void;
  previewing: string | null;
  onClosePreview: () => void;
  questionError: string | null;
  onDismissQuestionError?: () => void;
  holdPressing: boolean;
  holdArmed: boolean;
  dictationActive: boolean;
  dictationPhase: VoicePhase;
  dictationPartial: string;
  dictationElapsedMs: number;
  dictationLimitMs: number;
}

/** 输入坞辅助浮层簇：右键菜单、图片灯箱、作答拒绝提示与按住说话蒙层。 */
export const ComposerOverlays: React.FC<ComposerOverlaysProps> = ({
  mobile,
  compact,
  menu,
  onCloseMenu,
  previewing,
  onClosePreview,
  questionError,
  onDismissQuestionError,
  holdPressing,
  holdArmed,
  dictationActive,
  dictationPhase,
  dictationPartial,
  dictationElapsedMs,
  dictationLimitMs,
}) => (
  <>
    {!mobile && menu !== null && (
      <ContextMenu items={menu.items} position={menu.position} onClose={onCloseMenu} />
    )}
    {previewing !== null && <ImageLightbox path={previewing} onClose={onClosePreview} />}
    {/*
      作答被服务端拒绝用弹窗：它是「这次操作没成」的结论，不是输入坞的常态提示，
      留在输入框上方会与正文里的问答状态打架。
    */}
    <Dialog
      open={questionError !== null}
      onClose={() => onDismissQuestionError?.()}
      title="作答未提交"
      size="sm"
      hint="界面会按服务端状态刷新这条提问。"
      primary={{ label: '知道了', onClick: () => onDismissQuestionError?.() }}
    >
      <p className="whitespace-pre-wrap break-words text-row text-text-secondary">
        {questionError}
      </p>
    </Dialog>
    {/* 微信式按住说话浮层：录音、取消与转写三段状态都落在这张卡片上。 */}
    {mobile && !compact && (
      <VoiceHoldToTalkLayer
        open={holdPressing || dictationActive || dictationPhase !== 'idle'}
        phase={dictationPhase}
        partial={dictationPartial}
        elapsedMs={dictationElapsedMs}
        cancelArmed={holdArmed}
        transcribing={!holdPressing && dictationPhase === 'idle' && dictationActive}
        limitMs={dictationLimitMs}
      />
    )}
  </>
);
