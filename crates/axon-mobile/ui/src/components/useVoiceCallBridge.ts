import { useEffect, useRef, useState } from 'react';

import type { TurnState } from '@axon/ui-core/conversation/transcript';
import { isSpeechText, stripSpeechTag } from '@axon/ui-core/conversation/speechTag';
import { commitCallLine, setCallDraft } from './callStream';

/*
 * 通话页与主对话之间的桥：字幕同步，以及把「开始／挂断」暴露给宿主。
 *
 * 这三段都只改通话页的轻量 store 或令牌，与对话正文的渲染无关；单独成篇让会话视图
 * 只保留布局与提交链路，也让「哪一句该进字幕」只有一份判据。
 */

/**
 * 当前会话里最后一条「播报」单元。
 *
 * 连续对话里一轮回复有两份正文：给眼睛看的完整答复，和给耳朵听的 `[text]` 行。
 * 通话页只该念后者：把整段 Markdown 答复搬进字幕，既不是这页该干的事，也会把
 * 布局撑爆。
 */
function latestSpeechCell(
  turns: readonly TurnState[],
): { id: string; text: string; streaming: boolean } | null {
  for (let turnIndex = turns.length - 1; turnIndex >= 0; turnIndex -= 1) {
    const cells = turns[turnIndex].cells;
    for (let cellIndex = cells.length - 1; cellIndex >= 0; cellIndex -= 1) {
      const cell = cells[cellIndex];
      if (cell.role !== 'assistant') continue;
      const raw = cell.text.trim();
      if (!isSpeechText(raw)) continue;
      return { id: cell.id, text: stripSpeechTag(raw).trim(), streaming: cell.streaming };
    }
  }
  return null;
}

export interface VoiceCallBridgeOptions {
  /** 当前会话的轮次投影：字幕取最后一条 assistant 单元。 */
  turns: readonly TurnState[];
  /** 宿主（首屏顶栏）注入的「开始语音」回调。 */
  voiceStartHook?: (start: () => void) => void;
  /** 宿主注入的「挂断」回调。 */
  voiceStopHook?: (stop: () => void) => void;
}

export interface VoiceCallBridge {
  /** 输入坞据此重新开始一路语音：令牌 +1。 */
  voiceStartToken: number;
  /** 输入坞据此收线（与 Esc 同一条 closeToIdle）：令牌 +1。 */
  voiceStopToken: number;
  /** 视图自己的「打电话」入口：切到通话页并起一路语音。 */
  startVoice: () => void;
}

export function useVoiceCallBridge({
  turns,
  voiceStartHook,
  voiceStopHook,
}: VoiceCallBridgeOptions): VoiceCallBridge {
  const [voiceStartToken, setVoiceStartToken] = useState(0);
  const [voiceStopToken, setVoiceStopToken] = useState(0);
  /** 已经定稿进字幕的那条 assistant 单元：同一个单元只提交一次。 */
  const callAssistantRef = useRef<string | null>(null);
  /** 这一通是否已经开播；没开播时，会话里的历史 assistant 一律不进字幕。 */
  const callStartedRef = useRef(false);
  const turnsRef = useRef(turns);
  turnsRef.current = turns;

  /*
   * 开播基线：把「开播前会话里已有的最后一条 assistant」记成历史。
   *
   * 从历史会话里重新拨号时，那条旧回复不能当成这一通的第一句字幕；
   * 只有开播之后新到的 assistant 单元才会被提交。
   */
  useEffect(() => {
    if (voiceStartToken === 0) return;
    callStartedRef.current = true;
    const latest = latestSpeechCell(turnsRef.current);
    callAssistantRef.current = latest === null ? null : latest.id;
  }, [voiceStartToken]);

  // 挂断后停止向字幕流写入，避免后续普通文本回复被误收进已结束的通话字幕。
  useEffect(() => {
    if (voiceStopToken === 0) return;
    callStartedRef.current = false;
  }, [voiceStopToken]);

  useEffect(() => {
    if (!callStartedRef.current) return;
    const latest = latestSpeechCell(turns);
    if (latest === null) return;
    if (latest.streaming) {
      if (latest.text.length > 0) {
        setCallDraft('assistant', latest.text);
      }
      return;
    }
    if (latest.text.length === 0) {
      setCallDraft('assistant', '');
      return;
    }
    if (latest.id !== callAssistantRef.current) {
      callAssistantRef.current = latest.id;
      commitCallLine('assistant', latest.text);
    }
  }, [turns]);

  // 宿主（首屏顶栏）要能直接发起通话：把内部这条「令牌 +1」暴露出去。
  useEffect(() => {
    if (voiceStartHook === undefined) return undefined;
    voiceStartHook(() => setVoiceStartToken((value) => value + 1));
    return () => voiceStartHook(() => {});
  }, [voiceStartHook]);

  // 挂断要走同一条收口：令牌 +1 让输入坞自己 closeToIdle，而不是只掐后端会话。
  useEffect(() => {
    if (voiceStopHook === undefined) return undefined;
    voiceStopHook(() => setVoiceStopToken((value) => value + 1));
    return () => voiceStopHook(() => {});
  }, [voiceStopHook]);

  return {
    voiceStartToken,
    voiceStopToken,
    startVoice: () => setVoiceStartToken((value) => value + 1),
  };
}
