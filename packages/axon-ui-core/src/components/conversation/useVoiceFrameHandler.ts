import React from 'react';
import type { VoiceCapture } from '../../speech/capture';
import type { VoiceStreamPlayer } from '../../speech/streamPlayer';
import { shouldAcceptAudioFrame, shouldAcceptStopAudioFrame } from '../../speech/voiceComposerHelpers';
import {
  describeVoiceError,
  phaseFromServerState,
  resolveVoiceTurnSessionId,
  type VoicePhase,
  type VoiceServerFrame,
} from '../../speech/voiceProtocol';
import type { VoiceMode } from './useVoicePermission';

/** 消费服务端帧所需的稳定引用与回调，由 `useComposerVoice` 组装。 */
export interface VoiceFrameContext {
  activeRef: React.MutableRefObject<boolean>;
  generationRef: React.MutableRefObject<number>;
  deadRef: React.MutableRefObject<boolean>;
  discardRef: React.MutableRefObject<boolean>;
  awaitingFinalRef: React.MutableRefObject<boolean>;
  lastFinalSeq: React.MutableRefObject<number | null>;
  pendingFinal: React.MutableRefObject<string>;
  epochRef: React.MutableRefObject<number>;
  interruptedEpochRef: React.MutableRefObject<number>;
  drainEpoch: React.MutableRefObject<number>;
  playerRef: React.MutableRefObject<VoiceStreamPlayer | null>;
  captureRef: React.MutableRefObject<VoiceCapture | null>;
  phaseRef: React.MutableRefObject<VoicePhase>;
  mutedRef: React.MutableRefObject<boolean>;
  boundSessionIdRef: React.MutableRefObject<string | null>;
  onTurnRef: React.MutableRefObject<
    ((interactionId: string, utterance: string, sessionId?: string) => void) | undefined
  >;
  mode: VoiceMode;
  settle: (nextPhase: VoicePhase) => void;
  startElapsed: () => void;
  stopElapsed: () => void;
  clearFinalizeTimer: () => void;
  writeDraft: (utterance: string) => void;
  closeSession: () => void;
  fail: (message: string) => void;
  acknowledgeDrain: () => void;
  setPhase: React.Dispatch<React.SetStateAction<VoicePhase>>;
  setPartial: React.Dispatch<React.SetStateAction<string>>;
}

/**
 * 语音服务端帧的消费器。
 *
 * 帧处理是这条链路里最大的一块纯状态迁移：ready/state/partial/final/turn/audio/
 * stopAudio/error/closed 各自推进相位、草稿与播放器。把它从 hook 里拆出来，采集、
 * 授权与窗口守卫仍留在 `useComposerVoice`，两边各自只守一段职责。
 */
export function useVoiceFrameHandler(ctx: VoiceFrameContext): (frame: VoiceServerFrame) => void {
  const {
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
  } = ctx;

  return React.useCallback(
    (frame: VoiceServerFrame) => {
      /*
       * `axon://voice` 是进程级广播：输入坞同时挂着连续对话与听写两路控制器，
       * 只有当前真正持有会话的那一路才该消费帧。否则别人的 `ready` 会把本路
       * 界面打成准备态，别人的 `final` 会顶掉本路草稿。
       */
      if (!activeRef.current) {
        if (frame.type === 'closed') {
          generationRef.current += 1;
          settle('idle');
        }
        return;
      }
      if (deadRef.current && frame.type !== 'closed' && frame.type !== 'final') return;
      switch (frame.type) {
        case 'ready':
          setPhase((current) => (current === 'idle' ? 'arming' : current));
          break;
        case 'state': {
          const next = phaseFromServerState(frame.phase);
          if (next === 'idle') {
            setPartial('');
            return;
          }
          if (next === 'listening') {
            if (!activeRef.current) {
              setPartial('');
              return;
            }
            if (mode === 'conversation') {
              if (!mutedRef.current) {
                captureRef.current?.setForwarding(true, { flushPreroll: true });
              }
              startElapsed();
            }
          } else if (next === 'thinking' || next === 'speaking') {
            if (mode === 'conversation') {
              captureRef.current?.setForwarding(false);
              stopElapsed();
            }
          } else if (next === 'interrupted' && mode === 'conversation' && activeRef.current) {
            if (!mutedRef.current) {
              captureRef.current?.setForwarding(true);
            }
            startElapsed();
          }
          setPhase(next);
          break;
        }
        case 'partial':
          if (
            phaseRef.current === 'arming' ||
            phaseRef.current === 'listening' ||
            phaseRef.current === 'interrupted'
          ) {
            setPartial(frame.text ?? '');
            setPhase('listening');
          }
          break;
        case 'final': {
          if (discardRef.current) {
            discardRef.current = false;
            deadRef.current = true;
            clearFinalizeTimer();
            settle('idle');
            break;
          }
          if (
            mode === 'dictation' &&
            !awaitingFinalRef.current &&
            phaseRef.current !== 'listening'
          ) {
            // 上一路会话的迟到定稿：这一路还没进入收音，不能当成本次的转写。
            break;
          }
          const finalText = (frame.text ?? '').trim();
          const seq = typeof frame.utteranceSeq === 'number' ? frame.utteranceSeq : null;
          if (seq !== null && lastFinalSeq.current === seq) break;
          lastFinalSeq.current = seq;
          pendingFinal.current = finalText;
          if (mode === 'dictation') {
            writeDraft(finalText);
            settle('idle');
            closeSession();
            break;
          }
          // 连续对话模式：暂停麦克风上行等待网关提交与回复，保持会话不断开。
          clearFinalizeTimer();
          captureRef.current?.setForwarding(false);
          stopElapsed();
          setPartial('');
          setPhase('thinking');
          break;
        }
        case 'turn': {
          if (mode !== 'conversation') break;
          const interactionId = frame.interactionId ?? '';
          const targetSessionId = resolveVoiceTurnSessionId(frame.sessionId, boundSessionIdRef.current);
          if (targetSessionId === null) break;
          if (frame.background === true) {
            if (interactionId.length > 0) {
              onTurnRef.current?.(interactionId, frame.text ?? '', targetSessionId);
            }
            break;
          }
          clearFinalizeTimer();
          playerRef.current?.reset();
          const nextEpoch = typeof frame.epoch === 'number' ? frame.epoch : 0;
          epochRef.current = nextEpoch;
          if (interruptedEpochRef.current === nextEpoch) interruptedEpochRef.current = 0;
          const utterance =
            pendingFinal.current.trim().length > 0 ? pendingFinal.current : (frame.text ?? '');
          pendingFinal.current = '';
          if (interactionId.length > 0) {
            setPhase('thinking');
            onTurnRef.current?.(interactionId, utterance, targetSessionId);
          }
          break;
        }
        case 'audio': {
          if (mode !== 'conversation' || frame.pcmBase64 === undefined) break;
          if (!shouldAcceptAudioFrame(frame.epoch, epochRef.current, interruptedEpochRef.current)) {
            break;
          }
          if (phaseRef.current !== 'speaking') {
            captureRef.current?.setForwarding(false);
            setPhase('speaking');
          }
          playerRef.current?.push(frame.pcmBase64);
          break;
        }
        case 'stopAudio': {
          if (mode !== 'conversation') break;
          if (
            !shouldAcceptStopAudioFrame(
              frame.epoch,
              frame.reason,
              epochRef.current,
              interruptedEpochRef.current,
            )
          ) {
            break;
          }
          const epoch = typeof frame.epoch === 'number' ? frame.epoch : epochRef.current;
          if (interruptedEpochRef.current === epoch) interruptedEpochRef.current = 0;
          if (epoch > 0) drainEpoch.current = epoch;
          const player = playerRef.current;
          if (player === null) acknowledgeDrain();
          else if (frame.reason === 'turn_end') player.endOfStream();
          else player.stop({ drain: true });
          break;
        }
        case 'error': {
          if (frame.code === 'backpressure') break;
          if (frame.code === 'submit_rejected') {
            if (mode === 'dictation') settle('idle');
            else {
              if (!mutedRef.current) {
                captureRef.current?.setForwarding(true);
              }
              setPhase('listening');
              startElapsed();
            }
            break;
          }
          if (mode === 'dictation') writeDraft(pendingFinal.current);
          fail(describeVoiceError(frame.code, frame.message ?? '语音输入失败，请重试'));
          break;
        }
        case 'closed':
          generationRef.current += 1;
          settle('idle');
          break;
        default:
          break;
      }
    },
    [
      acknowledgeDrain,
      clearFinalizeTimer,
      closeSession,
      fail,
      mode,
      settle,
      startElapsed,
      stopElapsed,
      writeDraft,
    ],
  );
}
