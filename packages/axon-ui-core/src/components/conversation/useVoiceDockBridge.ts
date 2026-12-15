import { useEffect, useRef } from 'react';
import type { VoicePhase } from '../../speech/voiceProtocol';

/*
 * 输入坞与外部语音入口之间的三条桥：字幕外送、阶段同步与「挂断」收线。
 *
 * 这几件事都只改对端的轻量 store 或触发同一条 closeToIdle，与输入坞自身的渲染无关；
 * 单独成篇让输入坞只保留布局与提交链路。字幕不 setState：每个识别帧都重建输入坞
 * 会把整张卡片连带草稿一起重排。
 */

export interface VoiceDockBridgeOptions {
  /** 中间识别结果：只在变化时外送一次。 */
  partial: string;
  /** 语音会话当前阶段：变化时通知对端（例如通话页渲染聆听/思考/播报声波）。 */
  phase?: VoicePhase;
  /** 收线：与 Esc、窗口失焦走同一条 closeToIdle。 */
  cancel: () => void;
  /** 从首屏或不支持灵动岛的平台回落启动输入坞语音对话（仅待机时触发）。 */
  start?: () => void;
  /** 对端的字幕 store；没有对端时省略。 */
  captionSink?: (text: string) => void;
  /** 对端的阶段 store；没有对端时省略。 */
  phaseSink?: (phase: VoicePhase) => void;
  /** 外部入口发来的收线令牌：值变化即收线。 */
  stopToken?: number;
}

export function useVoiceDockBridge({
  partial,
  phase,
  cancel,
  start,
  captionSink,
  phaseSink,
  stopToken = 0,
}: VoiceDockBridgeOptions): void {
  const captionSinkRef = useRef(captionSink);
  captionSinkRef.current = captionSink;
  const phaseSinkRef = useRef(phaseSink);
  phaseSinkRef.current = phaseSink;

  useEffect(() => {
    captionSinkRef.current?.(partial);
  }, [partial]);

  useEffect(() => {
    if (phase !== undefined) phaseSinkRef.current?.(phase);
  }, [phase]);

  useEffect(() => {
    return () => {
      captionSinkRef.current?.('');
      phaseSinkRef.current?.('idle');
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
