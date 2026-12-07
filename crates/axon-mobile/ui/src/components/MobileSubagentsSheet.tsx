import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { AlertCircleIcon, ArrowUpIcon, CheckIcon, RefreshIcon } from '@axon/ui-core/icons';
import * as ipc from '@axon/ui-core/ipc';
import type { SessionSubagentSummary } from '@axon/ui-core/subagentTypes';
import type { SubagentRow } from '@axon/ui-core/conversation/transcript';
import { canonicalAgentId } from '@axon/ui-core/conversation/subagentRoster';
import { formatDecimalCount, formatDurationPadded } from '@axon/ui-core/conversation/format';
import { Button, IconButton, Input } from '@axon/ui-core/components/ui/controls';
import { Banner, Chip, EmptyState, LoadingState, Panel, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import type { InspectorPlacement } from '../layout/inspectorPlacement';
import { MobileInspectorHost } from './MobileInspectorHost';

export interface MobileSubagentsSheetProps {
  open: boolean;
  placement?: InspectorPlacement;
  sessionId: string | null;
  /** 当前会话投影里的子代理行；与名册按规范代理标识对账后再展示指标。 */
  subagents: SubagentRow[];
  onClose: () => void;
  onOpenSubagent: (item: SessionSubagentSummary) => void;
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

const runningSubagentStatus = (status: SubagentRow['status']): boolean =>
  status === 'running' || status === 'starting' || status === 'waiting';

/** 转录行按规范代理标识入索引；名册侧同样过 canonicalAgentId 后再查。 */
function indexSubagentRows(rows: readonly SubagentRow[]): Map<string, SubagentRow> {
  const byAgent = new Map<string, SubagentRow>();
  for (const row of rows) {
    const agentId = canonicalAgentId(row.agentId);
    if (agentId.length > 0) byAgent.set(agentId, row);
  }
  return byAgent;
}

/**
 * 一行指标：累计用量、耗时与模型；缺项不占位，全缺时返回空数组。
 *
 * 只有名册补齐的历史子代理没有转录行，用量与耗时读不到，但名册带模型，仍显示这一项。
 */
function subagentMetrics(
  row: SubagentRow | undefined,
  rosterModel: string | undefined,
): string[] {
  const model = (row?.model ?? rosterModel ?? '').trim();
  return [
    row === undefined || row.usage === null
      ? null
      : `累计 ${formatDecimalCount(row.usage)} token`,
    row !== undefined && row.elapsedMs > 0 ? formatDurationPadded(row.elapsedMs) : null,
    model.length > 0 ? model : null,
  ].filter((value): value is string => value !== null);
}

function subagentDotState(
  row: SubagentRow | undefined,
  running: boolean,
): 'ongoing' | 'done' | 'warning' | 'error' {
  if (row?.status === 'failed') return 'error';
  if (row?.status === 'interrupted') return 'warning';
  return running ? 'ongoing' : 'done';
}

/** 移动端当前会话子代理清单与追问面板（WBS 6.2.2）。 */
export const MobileSubagentsSheet: React.FC<MobileSubagentsSheetProps> = ({
  open,
  placement = 'sheet',
  sessionId,
  subagents,
  onClose,
  onOpenSubagent,
}) => {
  const [items, setItems] = useState<SessionSubagentSummary[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [draftByAgent, setDraftByAgent] = useState<Record<string, string>>({});
  const [sendingId, setSendingId] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const rowsByAgent = useMemo(() => indexSubagentRows(subagents), [subagents]);

  const load = useCallback(async (): Promise<void> => {
    if (sessionId === null || sessionId.trim().length === 0) {
      setItems([]);
      return;
    }
    setLoading(true);
    setError(null);
    try {
      const res = await ipc.conversationSessionSubagents(sessionId);
      setItems(res.subagents);
    } catch (caught: unknown) {
      setError(errorText(caught, '读取子代理列表失败'));
    } finally {
      setLoading(false);
    }
  }, [sessionId]);

  useEffect(() => {
    if (open) {
      setNotice(null);
      void load();
    }
  }, [open, load]);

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
      await load();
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
      title="子代理会话"
      actions={
        <IconButton
          label="刷新子代理"
          className="min-w-[44px] min-h-[44px]"
          onClick={() => void load()}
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

        {loading && items.length === 0 ? (
          <LoadingState label="正在读取子代理清单" />
        ) : items.length === 0 ? (
          <EmptyState
            title="暂无子代理记录"
            description="当前会话尚未派生子代理，或子代理运行记录尚未同步。"
          />
        ) : (
          <Panel className="divide-y divide-border-hairline overflow-hidden">
            {items.map((item, idx) => {
              const agentId = item.agentId ?? '';
              const row = rowsByAgent.get(canonicalAgentId(item.agentId));
              const running = row === undefined
                ? item.status === 'active'
                : runningSubagentStatus(row.status);
              const label = row?.label.trim() || item.title?.trim() || agentId || '未命名子代理';
              const statusText = row === undefined
                ? item.lastTurnStatus ?? item.status ?? '已结束'
                : SUBAGENT_STATUS_TEXT[row.status];
              const metrics = subagentMetrics(row, item.model);
              const key = item.sessionId ?? (agentId || `sub-${idx}`);
              return (
                <div key={key} className="p-3 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-2 min-w-0">
                      <StateDot state={subagentDotState(row, running)} />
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

                  {item.unavailableReason && (
                    <Text tone="secondary" size="micro" className="block">
                      {item.unavailableReason}
                    </Text>
                  )}

                  <div className="flex items-center justify-end gap-2">
                    {item.sessionId !== null && (
                      <Button
                        variant="outline"
                        size="sm"
                        className="min-h-[44px]"
                        onClick={() => {
                          onClose();
                          onOpenSubagent(item);
                        }}
                      >
                        查看轨迹
                      </Button>
                    )}
                  </div>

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
