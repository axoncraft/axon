import { useEffect, useRef } from 'react';
import type { VoicePhase } from '../../speech/voiceProtocol';

/*
 * 输入坞与外部语音入口之间的桥：字幕外送、阶段/静音同步、控制回传与「挂断」收线。
 *
 * 这几件事都只改对端的轻量 store 或触发同一条 closeToIdle，与输入坞自身的渲染无关；
 * 单独成篇让输入坞只保留布局与提交链路。字幕不 setState：每个识别帧都重建输入坞
 * 会把整张卡片连带草稿一起重排。
 */

/** 暴露给外部通话舞台与随身微岛的实时控制句柄。 */
export interface VoiceDockControls {
  interrupt: () => void;
  toggleMute: () => void;
  commitUtterance: () => void;
}

export interface VoiceDockBridgeOptions {
  /** 中间识别结果：只在变化时外送一次。 */
  partial: string;
  /** 语音会话当前阶段：变化时通知对端（例如通话页渲染聆听/思考/播报声波）。 */
  phase?: VoicePhase;
  /** 麦克风静音状态：变化时同步对端。 */
  muted?: boolean;
  /** 起呼准备态（授权确认、运行时探测或建会话在途）：变化时同步对端。 */
  starting?: boolean;
  /** 收线：与 Esc、窗口失焦走同一条 closeToIdle。 */
  cancel: () => void;
  /** 从首屏或不支持灵动岛的平台回落启动输入坞语音对话（仅待机时触发）。 */
  start?: () => void;
  /** 播报中显式打断。 */
  interrupt?: () => void;
  /** 切换麦克风静音。 */
  toggleMute?: () => void;
  /** 立即提交当前语音转写。 */
  commitUtterance?: () => void;
  /** 对端的字幕 store；没有对端时省略。 */
  captionSink?: (text: string) => void;
  /** 对端的阶段 store；没有对端时省略。 */
  phaseSink?: (phase: VoicePhase) => void;
  /** 对端的静音状态出口；没有对端时省略。 */
  mutedSink?: (muted: boolean) => void;
  /** 对端的起呼准备态出口；没有对端时省略。 */
  startingSink?: (starting: boolean) => void;
  /** 向外部注册通话控制句柄（打断/静音/提交）。 */
  controlsSink?: (controls: VoiceDockControls | null) => void;
  /** 外部入口发来的收线令牌：值变化即收线。 */
  stopToken?: number;
}

export function useVoiceDockBridge({
  partial,
  phase,
  muted = false,
  starting = false,
  cancel,
  start,
  interrupt,
  toggleMute,
  commitUtterance,
  captionSink,
  phaseSink,
  mutedSink,
  startingSink,
  controlsSink,
  stopToken = 0,
}: VoiceDockBridgeOptions): void {
  const captionSinkRef = useRef(captionSink);
  captionSinkRef.current = captionSink;
  const phaseSinkRef = useRef(phaseSink);
  phaseSinkRef.current = phaseSink;
  const mutedSinkRef = useRef(mutedSink);
  mutedSinkRef.current = mutedSink;
  const startingSinkRef = useRef(startingSink);
  startingSinkRef.current = startingSink;
  const controlsSinkRef = useRef(controlsSink);
  controlsSinkRef.current = controlsSink;
  const interruptRef = useRef(interrupt);
  interruptRef.current = interrupt;
  const toggleMuteRef = useRef(toggleMute);
  toggleMuteRef.current = toggleMute;
  const commitUtteranceRef = useRef(commitUtterance);
  commitUtteranceRef.current = commitUtterance;

  useEffect(() => {
    captionSinkRef.current?.(partial);
  }, [partial]);

  useEffect(() => {
    if (phase !== undefined) phaseSinkRef.current?.(phase);
  }, [phase]);

  useEffect(() => {
    mutedSinkRef.current?.(muted);
  }, [muted]);

  useEffect(() => {
    startingSinkRef.current?.(starting);
  }, [starting]);

  useEffect(() => {
    controlsSinkRef.current?.({
      interrupt: () => interruptRef.current?.(),
      toggleMute: () => toggleMuteRef.current?.(),
      commitUtterance: () => commitUtteranceRef.current?.(),
    });
    return () => {
      controlsSinkRef.current?.(null);
      captionSinkRef.current?.('');
      phaseSinkRef.current?.('idle');
      mutedSinkRef.current?.(false);
      startingSinkRef.current?.(false);
    };
  }, []);

  const stopTokenRef = useRef(stopToken);
  const cancelRef = useRef(cancel);
  cancelRef.current = cancel;
  const startRef = useRef(start);
  startRef.current = start;
  const phaseRef = useRef(phase);
  phaseRef.current = phase;
  useEffect(() => {
    if (stopToken === stopTokenRef.current) return;
    stopTokenRef.current = stopToken;
    cancelRef.current();
  }, [stopToken]);

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const onStartVoice = (): void => {
      if (phaseRef.current === 'idle') startRef.current?.();
    };
    window.addEventListener('axon:start-composer-voice', onStartVoice);
    return () => window.removeEventListener('axon:start-composer-voice', onStartVoice);
  }, []);
}
