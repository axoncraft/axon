import { useEffect, useRef, useState } from 'react';

import type { TurnState } from '@axon/ui-core/conversation/transcript';
import { hasSpeechLine, speechTextFromReply } from '@axon/ui-core/conversation/speechTag';
import { commitCallLine, setCallDraft } from './callStream';

/** 后端语音前脑轮的 assistant part_id 前缀（`gateway_bridge_voice` 固定格式）。 */
const VOICE_ASSISTANT_PART_PREFIX = 'assistant:voice:';

/*
 * 通话页与主对话之间的桥：字幕同步，以及把「开始／挂断」暴露给宿主。
 *
 * 这三段都只改通话页的轻量 store 或令牌，与对话正文的渲染无关；单独成篇让会话视图
 * 只保留布局与提交链路，也让「哪一句该进字幕」只有一份判据。
 */

/**
 * 当前会话里最后一条「该进字幕」的 assistant 单元。
 *
 * 连续对话里一轮回复可能有两份正文：给眼睛看的完整答复，和给耳朵听的
 * `[text]` 行。优先取后者；没有 `[text]` 行时（前脑的口语回复本来就不带
 * 这枚标记）回退到整条答复本身，否则通话页只会一直停在「回复中」。
 * 两条来源都先剥掉 `[tone:…]` 之类的协议标记，字幕里绝不出现控制头。
 */
export function latestSpeechCell(
  turns: readonly TurnState[],
): { id: string; text: string; streaming: boolean } | null {
  /*
   * 只看最近两轮：字幕永远属于「正在发生的这一轮」，往前多看一轮只为覆盖
   * 「新一轮刚起了 user 单元、assistant 还没建出来」的空档。
   *
   * 流式期间每来一个 token 都会重跑这个函数，禁止倒扫全量历史：那会把
   * 每条旧助手回复都重新按行拆分 + 跑正则，长会话在移动端主线程就是白烧 CPU 与 GC。
   */
  const RECENT_TURN_LIMIT = 2;
  const newest = turns.length - 1;
  const oldest = Math.max(0, newest - (RECENT_TURN_LIMIT - 1));
  for (let turnIndex = newest; turnIndex >= oldest; turnIndex -= 1) {
    const cells = turns[turnIndex].cells;
    let fallback: { id: string; text: string; streaming: boolean } | null = null;
    for (let cellIndex = cells.length - 1; cellIndex >= 0; cellIndex -= 1) {
      const cell = cells[cellIndex];
      if (cell.role !== 'assistant') continue;
      /*
       * 只认语音前脑轮的正文（后端 `gateway_bridge_voice` 固定用
       * `assistant:voice:<interaction_id>` 做 part_id）。通话期间主会话同一
       * session 里还跑着后脑的普通 assistant 轮，那是给眼睛看的完整答复（含
       * 工具过程与内部措辞），绝不能串进通话字幕。
       */
      if (!cell.id.startsWith(VOICE_ASSISTANT_PART_PREFIX)) continue;
      if (cell.text.trim().length === 0) continue;
      if (hasSpeechLine(cell.text)) {
        const text = speechTextFromReply(cell.text);
        if (text.length > 0) return { id: cell.id, text, streaming: cell.streaming };
        continue;
      }
      if (fallback === null) {
        const text = speechTextFromReply(cell.text);
        if (text.length > 0) fallback = { id: cell.id, text, streaming: cell.streaming };
      }
    }
    /*
     * 只在「最后一个有正文的轮次」里找播报行。
     *
     * 跨轮继续往前扫会把上一轮遗留的 `[text]` 当成本轮字幕：那条旧单元的 id 被
     * 记进 callAssistantRef 之后，本轮的口语回复永远换不上字，通话页就卡在
     * 「回复中」。因此本轮扫完仍没有 `[text]` 时，直接用本轮的口语回复收口。
     */
    if (fallback !== null) return fallback;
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
