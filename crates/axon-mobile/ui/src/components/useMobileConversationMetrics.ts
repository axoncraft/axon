import { useEffect, useMemo, useRef, useState } from 'react';
import type { HeaderMetricsInput } from '@axon/ui-core/conversation/metrics';
import { sessionGenerationMetrics } from '@axon/ui-core/conversation/sessionGeneration';
import type { TurnState } from '@axon/ui-core/conversation/transcript';
import { useSessionGoals } from '@axon/ui-core/components/conversation/useSessionGoals';
import {
  resolveInspectorPlacement,
  type InspectorPlacement,
} from '../layout/inspectorPlacement';
import type { MobileConversationMeta } from './mobileConversationViewTypes';

export interface UseMobileConversationMetricsInput {
  selectionSessionId: string | null;
  inSessionDetail: boolean;
  working: boolean;
  turns: TurnState[];
  modelLabel: string;
  firstModel: string;
  reasoningEffort: string | null;
  contextSnapshot: HeaderMetricsInput['contextSnapshot'];
  sessionCumulative: HeaderMetricsInput['sessionCumulative'];
  lspActiveCount: number;
  plan: HeaderMetricsInput['plan'];
  subagentCount: number;
  jobCount: number;
  onMetaChange?: (meta: MobileConversationMeta) => void;
}

/** 测量对话宿主宽度决定 Split Inspector 停靠方式，并汇总运行指标条与顶栏角标计数。 */
export function useMobileConversationMetrics({
  selectionSessionId,
  inSessionDetail,
  working,
  turns,
  modelLabel,
  firstModel,
  reasoningEffort,
  contextSnapshot,
  sessionCumulative,
  lspActiveCount,
  plan,
  subagentCount,
  jobCount,
  onMetaChange,
}: UseMobileConversationMetricsInput) {
  const stageHostRef = useRef<HTMLDivElement | null>(null);
  const [inspectorPlacement, setInspectorPlacement] = useState<InspectorPlacement>('sheet');

  useEffect(() => {
    const node = stageHostRef.current;
    if (node === null || typeof ResizeObserver === 'undefined') return undefined;
    const sync = (): void => {
      setInspectorPlacement(resolveInspectorPlacement(node.getBoundingClientRect().width));
    };
    sync();
    const observer = new ResizeObserver(sync);
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  const sessionGoals = useSessionGoals(inSessionDetail ? selectionSessionId : null);
  const sessionGeneration = useMemo(() => sessionGenerationMetrics(turns), [turns]);

  const headerMetrics = useMemo(
    () => ({
      working,
      animationTick: turns.length,
      model: modelLabel,
      reasoningEffort,
      inSession: inSessionDetail,
      contextSnapshot,
      sessionCumulative,
      firstTokenAvgMs: sessionGeneration.firstTokenAvgMs,
      generationTpsX10: sessionGeneration.generationTpsX10,
      plan,
      lspActiveCount,
    }),
    [
      working,
      turns.length,
      sessionCumulative,
      plan,
      lspActiveCount,
      modelLabel,
      reasoningEffort,
      inSessionDetail,
      contextSnapshot,
      sessionGeneration,
    ],
  );

  useEffect(() => {
    onMetaChange?.({
      modelLabel: modelLabel || firstModel,
      working,
      inSessionDetail,
      goalCount: sessionGoals.length,
      subagentCount,
      jobCount,
    });
  }, [
    onMetaChange,
    modelLabel,
    firstModel,
    working,
    inSessionDetail,
    sessionGoals.length,
    subagentCount,
    jobCount,
  ]);

  return {
    stageHostRef,
    inspectorPlacement,
    sessionGoals,
    headerMetrics,
  };
}

/** 轻点对话流空白处收起软键盘，跳过交互控件与非折叠文本选区。 */
export function dismissKeyboardOnBlankTap(event: { target: EventTarget | null }): void {
  const targetNode = event.target as HTMLElement | null;
  if (targetNode?.closest('button, a, input, textarea, select, pre, code') !== null) return;
  const sel = window.getSelection();
  if (sel !== null && !sel.isCollapsed) return;
  const active = document.activeElement;
  if (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) {
    active.blur();
  }
}
