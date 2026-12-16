import * as React from 'react';
import type { VoicePhase } from '@axon/ui-core/speech/voiceProtocol';

/*
 * 通话页字幕流的进程级小仓库。
 *
 * 为什么不用 React state 逐层传：语音识别中间结果每秒会变好几次，若把它放进
 * MobileWorkspaceHome 这类整页组件的 state，一帧要重建整棵工作台树。这里把
 * 「谁在说、说了什么、当前声学阶段」收成订阅式的外部快照，只有真正画字幕与状态的那一小块订阅。
 *
 * 规模有界：历史行最多 CALL_STREAM_MAX_LINES 条，多余的整条丢弃，DOM 不随通话时长无限增长。
 */

/** 一条字幕（已定稿行或流式草稿共用同一结构，`id` 用于保持 DOM key 稳定）。 */
export interface CallLine {
  id: number;
  role: 'user' | 'assistant';
  text: string;
}

export interface CallStreamState {
  /** 已定稿的历史行，最多 CALL_STREAM_MAX_LINES 条。 */
  lines: CallLine[];
  /** 正在生成的那一条（ASR 中间结果或流式回复）；没有则为 null。 */
  draft: CallLine | null;
  /** 当前连续语音阶段：驱动空态引导与底部声波胶囊。 */
  phase: VoicePhase;
}

export const CALL_STREAM_MAX_LINES = 32;

let nextId = 1;
let state: CallStreamState = { lines: [], draft: null, phase: 'idle' };
let version = 0;
const listeners = new Set<() => void>();

function emit(next: CallStreamState): void {
  state = next;
  version += 1;
  for (const listener of listeners) listener();
}

export function subscribeCallStream(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function readVersion(): number {
  return version;
}

export function getCallStream(): CallStreamState {
  return state;
}

/** 格式化通话时长：一小时内显示 MM:SS，满一小时切换 H:MM:SS。 */
export function formatCallClock(seconds: number): string {
  const safe = Number.isFinite(seconds) ? Math.max(0, Math.floor(seconds)) : 0;
  const hours = Math.floor(safe / 3600);
  const minutes = Math.floor((safe % 3600) / 60);
  const rest = safe % 60;
  const mm = String(minutes).padStart(2, '0');
  const ss = String(rest).padStart(2, '0');
  return hours > 0 ? `${hours}:${mm}:${ss}` : `${mm}:${ss}`;
}

/**
 * 更新当前流式草稿；同角色草稿复用同一个 id，定稿时无闪烁晋升。
 * 一种角色的空串只清理同角色自己的草稿，绝不误清另一角色正在流式生成的内容。
 */
export function setCallDraft(role: 'user' | 'assistant', text: string): void {
  if (text.trim().length === 0) {
    if (state.draft === null || state.draft.role !== role) return;
    emit({ lines: state.lines, draft: null, phase: state.phase });
    return;
  }
  if (state.draft !== null && state.draft.role === role) {
    if (state.draft.text === text) return;
    emit({
      lines: state.lines,
      draft: { id: state.draft.id, role, text },
      phase: state.phase,
    });
    return;
  }
  const id = nextId;
  nextId += 1;
  emit({
    lines: state.lines,
    draft: { id, role, text },
    phase: state.phase,
  });
}

/** 定稿一条并追加到末尾；若与当前草稿同角色则复用其 id 实现平滑落位。 */
export function commitCallLine(role: 'user' | 'assistant', text: string): void {
  const body = text.trim();
  if (body.length === 0) return;
  const sameRoleDraft = state.draft !== null && state.draft.role === role;
  const id = sameRoleDraft && state.draft !== null ? state.draft.id : nextId++;
  const nextDraft = sameRoleDraft ? null : state.draft;
  const lines = [...state.lines, { id, role, text: body }].slice(-CALL_STREAM_MAX_LINES);
  emit({ lines, draft: nextDraft, phase: state.phase });
}

/** 同步当前语音会话阶段；状态未变化时不触发通知。 */
export function setCallPhase(phase: VoicePhase): void {
  if (state.phase === phase) return;
  emit({ lines: state.lines, draft: state.draft, phase });
}

/** 挂断时清场，下一次通话从空字幕与待机态开始。 */
export function resetCallStream(): void {
  if (state.lines.length === 0 && state.draft === null && state.phase === 'idle') return;
  emit({ lines: [], draft: null, phase: 'idle' });
}

function readPhase(): VoicePhase {
  return state.phase;
}

function readHasContent(): boolean {
  return state.lines.length > 0 || state.draft !== null;
}

function readHasUserDraft(): boolean {
  return state.draft !== null && state.draft.role === 'user' && state.draft.text.trim().length > 0;
}

/**
 * 订阅字幕快照。
 *
 * `useSyncExternalStore` 的 getSnapshot 必须是稳定标量，这里用自增版本号，
 * 快照本体通过 `getCallStream()` 读，`useMemo` 让同版本下引用不变。
 */
export function useCallStream(): CallStreamState {
  const liveVersion = React.useSyncExternalStore(
    subscribeCallStream,
    readVersion,
    readVersion,
  );
  return React.useMemo(() => getCallStream(), [liveVersion]);
}

/** 细粒度订阅语音阶段：字幕逐字流式刷新期间不触发阶段消费组件重渲染。 */
export function useCallPhase(): VoicePhase {
  return React.useSyncExternalStore(subscribeCallStream, readPhase, readPhase);
}

/** 细粒度订阅是否已有字幕内容：只在空/非空切换瞬间重渲染。 */
export function useCallHasContent(): boolean {
  return React.useSyncExternalStore(subscribeCallStream, readHasContent, readHasContent);
}

/** 细粒度订阅用户当前是否有未提交的实时语音草稿。 */
export function useCallHasUserDraft(): boolean {
  return React.useSyncExternalStore(subscribeCallStream, readHasUserDraft, readHasUserDraft);
}
