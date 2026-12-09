import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { AlertCircleIcon, ArrowUpIcon, CheckIcon, RefreshIcon } from '@axon/ui-core/icons';
import * as ipc from '@axon/ui-core/ipc';
import type { SessionSubagentSummary } from '@axon/ui-core/subagentTypes';
import type { SubagentRow } from '@axon/ui-core/conversation/transcript';
import { isActiveSubagent } from '@axon/ui-core/conversation/runtimeFacts';
import { canonicalAgentId } from '@axon/ui-core/conversation/subagentRoster';
import { formatDecimalCount, formatDurationPadded } from '@axon/ui-core/conversation/format';
import type { SubagentRosterReloadOptions } from '@axon/ui-core/components/conversation/useSubagentRoster';
import { Button, IconButton, Input } from '@axon/ui-core/components/ui/controls';
import { Banner, Chip, EmptyState, LoadingState, Panel, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import type { InspectorPlacement } from '../layout/inspectorPlacement';
import { MobileInspectorHost } from './MobileInspectorHost';

export interface MobileSubagentsSheetProps {
  open: boolean;
  placement?: InspectorPlacement;
  sessionId: string | null;
  /** 由 useSubagentRoster 合并排序后的子代理行，与顶栏角标同源。 */
  subagents: SubagentRow[];
  /** 与顶栏角标同源的对账状态函数。 */
  statusOf: (row: SubagentRow) => SubagentRow['status'];
  /** 后端名册原始条目：用于补全 unavailableReason 与判断首次加载态。 */
  roster: SessionSubagentSummary[] | null;
  /** 主会话轮次是否正在运行：打开面板时用于判断是否静默保鲜。 */
  working: boolean;
  /** 主动拉取最新子代理名册。 */
  onReload: (options?: SubagentRosterReloadOptions) => Promise<void>;
  onClose: () => void;
  onOpenSubagent: (row: SubagentRow) => void;
}

const errorText = (caught: unknown, fallback: string): string =>
  caught instanceof Error ? caught.message : fallback;

const SUBAGENT_STATUS_TEXT: Record<SubagentRow['status'], string> = {
  starting: '启动中',
  running: '运行中',
  waiting: '等待中',
  completed: '已完成',
  interrupted: '已中断',
  failed: '执行失败',
};

/**
 * 一行指标：累计用量、耗时与模型；缺项不占位，全缺时返回空数组。
 */
function subagentMetrics(row: SubagentRow): string[] {
  const model = (row.model ?? '').trim();
  return [
    row.usage === null ? null : `累计 ${formatDecimalCount(row.usage)} token`,
    row.elapsedMs > 0 ? formatDurationPadded(row.elapsedMs) : null,
    model.length > 0 ? model : null,
  ].filter((value): value is string => value !== null);
}

function subagentDotState(
  status: SubagentRow['status'],
): 'ongoing' | 'done' | 'warning' | 'error' {
  if (status === 'failed') return 'error';
  if (status === 'interrupted') return 'warning';
  return isActiveSubagent(status) ? 'ongoing' : 'done';
}

/** 移动端当前会话子代理清单与追问面板（直接消费共享名册状态）。 */
export const MobileSubagentsSheet: React.FC<MobileSubagentsSheetProps> = ({
  open,
  placement = 'sheet',
  sessionId,
  subagents,
  statusOf,
  roster,
  working,
  onReload,
  onClose,
  onOpenSubagent,
}) => {
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [draftByAgent, setDraftByAgent] = useState<Record<string, string>>({});
  const [sendingId, setSendingId] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const summaryByAgent = useMemo(() => {
    const byAgent = new Map<string, SessionSubagentSummary>();
    const bySession = new Map<string, SessionSubagentSummary>();
    for (const entry of roster ?? []) {
      const agentId = canonicalAgentId(entry.agentId);
      if (agentId.length > 0) byAgent.set(agentId, entry);
      if (entry.sessionId !== null && entry.sessionId.length > 0) {
        bySession.set(entry.sessionId, entry);
      }
    }
    return { byAgent, bySession };
  }, [roster]);

  const hasRowsRef = useRef(subagents.length > 0 || roster !== null);
  hasRowsRef.current = subagents.length > 0 || roster !== null;
  const shouldRefreshOnOpenRef = useRef(false);
  shouldRefreshOnOpenRef.current =
    roster === null || working || subagents.some((row) => isActiveSubagent(statusOf(row)));

  const refresh = useCallback(
    async (explicit: boolean): Promise<void> => {
      if (sessionId === null || sessionId.trim().length === 0) return;
      if (explicit || !hasRowsRef.current) setLoading(true);
      setError(null);
      try {
        await onReload({ rethrow: true });
      } catch (caught: unknown) {
        setError(errorText(caught, '读取子代理列表失败'));
      } finally {
        setLoading(false);
      }
    },
    [sessionId, onReload],
  );

  useEffect(() => {
    if (!open) return;
    setNotice(null);
    setError(null);
    if (shouldRefreshOnOpenRef.current) {
      void refresh(false);
    }
  }, [open, sessionId, refresh]);

  const sendMessage = async (agentId: string): Promise<void> => {
    if (sessionId === null) return;
    const text = (draftByAgent[agentId] ?? '').trim();
    if (text.length === 0) return;
    setSendingId(agentId);
    setError(null);
    setNotice(null);
    try {
      await ipc.conversationSendSubagentMessage(sessionId, agentId, text);
      setDraftByAgent((prev) => ({ ...prev, [agentId]: '' }));
      setNotice(`已向子代理 ${agentId} 投递消息`);
      await onReload();
    } catch (caught: unknown) {
      setError(errorText(caught, '向子代理投递消息失败'));
    } finally {
      setSendingId(null);
    }
  };

  return (
    <MobileInspectorHost
      open={open}
      placement={placement}
      onClose={onClose}
      title={`子代理会话 ${subagents.length}`}
      actions={
        <IconButton
          label="刷新子代理"
          className="min-w-[44px] min-h-[44px]"
          onClick={() => void refresh(true)}
        >
          <RefreshIcon size={15} />
        </IconButton>
      }
    >
      <div className="space-y-3">
        <Text tone="secondary" size="xs" className="block">
          查看本会话派生的子代理运行态，或直接投递追问指令。
        </Text>

        {error !== null && (
          <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={error} />
        )}
        {notice !== null && <Banner tone="success" icon={<CheckIcon size={14} />} title={notice} />}

        {loading && subagents.length === 0 ? (
          <LoadingState label="正在读取子代理清单" />
        ) : subagents.length === 0 ? (
          <EmptyState
            title="暂无子代理记录"
            description="当前会话尚未派生子代理，或子代理运行记录尚未同步。"
          />
        ) : (
          <Panel className="divide-y divide-border-hairline overflow-hidden">
            {subagents.map((row, idx) => {
              const effectiveStatus = statusOf(row);
              const running = isActiveSubagent(effectiveStatus);
              const canonical = canonicalAgentId(row.agentId);
              const rowSessionId = row.sessionId ?? null;
              const summary =
                (canonical.length > 0 ? summaryByAgent.byAgent.get(canonical) : undefined) ??
                (rowSessionId !== null ? summaryByAgent.bySession.get(rowSessionId) : undefined);
              const label = row.label.trim() || summary?.title?.trim() || row.agentId || '未命名子代理';
              const statusText = SUBAGENT_STATUS_TEXT[effectiveStatus];
              const metrics = subagentMetrics(row);
              const agentId = summary?.agentId ?? row.agentId;
              const unavailableReason = summary?.unavailableReason ?? null;
              const key = rowSessionId ?? (row.agentId || `sub-${idx}`);
              return (
                <div key={key} className="p-3 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-2 min-w-0">
                      <StateDot state={subagentDotState(effectiveStatus)} />
                      <Text size="sm" strong className="truncate">
                        {label}
                      </Text>
                    </div>
                    <Chip tone={running ? 'accent' : 'neutral'}>
                      {statusText}
                    </Chip>
                  </div>

                  {metrics.length > 0 && (
                    <Text tone="secondary" size="xs" className="block truncate tabular-nums">
                      {metrics.join(' · ')}
                    </Text>
                  )}

                  {unavailableReason !== null && unavailableReason.length > 0 && (
                    <Text tone="secondary" size="micro" className="block">
                      {unavailableReason}
                    </Text>
                  )}

                  {rowSessionId !== null && rowSessionId.length > 0 && (
                    <div className="flex items-center justify-end gap-2">
                      <Button
                        variant="outline"
                        size="sm"
                        className="min-h-[44px]"
                        onClick={() => {
                          onClose();
                          onOpenSubagent(row);
                        }}
                      >
                        查看轨迹
                      </Button>
                    </div>
                  )}

                  {agentId.length > 0 && running && (
                    <div className="flex items-center gap-2 pt-1">
                      <Input
                        value={draftByAgent[agentId] ?? ''}
                        onChange={(e) =>
                          setDraftByAgent((prev) => ({ ...prev, [agentId]: e.target.value }))
                        }
                        placeholder="向此子代理发送消息"
                        className="flex-1 min-h-[44px]"
                      />
                      <IconButton
                        label="发送给子代理"
                        disabled={sendingId === agentId || (draftByAgent[agentId] ?? '').trim().length === 0}
                        className="min-w-[44px] min-h-[44px]"
                        onClick={() => void sendMessage(agentId)}
                      >
                        <ArrowUpIcon size={15} />
                      </IconButton>
                    </div>
                  )}
                </div>
              );
            })}
          </Panel>
        )}
      </div>
    </MobileInspectorHost>
  );
};
