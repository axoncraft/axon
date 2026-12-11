import React from 'react';

import { FolderIcon } from '../../icons';
import type { GoalCardView, GoalDetailView } from '../../goalTypes';
import {
  executionStatusLabel,
  executionUnavailableText,
  goalStatusMeta,
} from '../../goals/model';
import { formatDateTime } from '../pageFormat';
import { Chip, StateDot, Text } from '../ui/surfaces';
import { GoalContractSections } from './GoalContractSections';

export interface GoalDetailContentProps {
  goal: GoalCardView;
  detail: GoalDetailView | null;
  loading: boolean;
  error: string | null;
  /** 紧凑排版：移动端底部抽屉中将摘要卡压成两行，让目标正文和步骤优先露在首屏。 */
  compact?: boolean;
}

/** 目标详情正文（桌面弹窗与移动端底部抽屉共用同一套事实渲染）。 */
export const GoalDetailContent: React.FC<GoalDetailContentProps> = ({
  goal,
  detail,
  loading,
  error,
  compact = false,
}) => {
  const located = detail?.goal ?? goal;
  const meta = goalStatusMeta(located.status);
  const objective =
    detail !== null && detail.objective.length > 0 ? detail.objective : located.objectivePreview;
  const latestExecution = located.latestExecution;
  const latestResult = detail?.latestResult ?? located.latestResult;
  const executionText =
    latestExecution !== null
      ? `${executionStatusLabel(latestExecution.status)} · ${formatDateTime(latestExecution.createdAtMs)}`
      : formatDateTime(located.lastActivityAtMs);

  return (
    <div className="space-y-3">
      {compact ? (
        <div className="grid grid-cols-2 gap-2">
          <div className="rounded-sm bg-surface-sunken/55 hairline border-border-hairline px-3 py-2 flex flex-col gap-1 min-w-0">
            <Text tone="secondary" size="micro">
              当前状态
            </Text>
            <div className="flex items-center gap-1.5 min-w-0">
              <StateDot
                state={meta.dot}
                tone={meta.dot === 'ongoing' ? 'accent' : 'default'}
              />
              <Chip tone={meta.chipTone}>{meta.label}</Chip>
            </div>
          </div>

          <div
            className="rounded-sm bg-surface-sunken/55 hairline border-border-hairline px-3 py-2 flex flex-col gap-1 min-w-0"
            title={located.workspacePath ?? undefined}
          >
            <Text tone="secondary" size="micro">
              所属工作区
            </Text>
            <div className="flex items-center gap-1.5 min-w-0">
              <FolderIcon size={12} className="shrink-0 text-text-tertiary" />
              <Text size="row" strong truncate className="min-w-0">
                {located.workspaceName ?? '全局'}
              </Text>
            </div>
          </div>

          <div className="col-span-2 rounded-sm bg-surface-sunken/55 hairline border-border-hairline px-3 py-2 flex items-center justify-between gap-2 min-w-0">
            <Text tone="secondary" size="micro" className="shrink-0">
              {latestExecution !== null ? `最近执行（第 ${latestExecution.attempt} 次）` : '最近活动'}
            </Text>
            <Text size="xs" strong className="tabular-nums truncate min-w-0">
              {executionText}
            </Text>
          </div>
        </div>
      ) : (
        <div className="grid grid-cols-1 sm:grid-cols-3 gap-3 items-stretch">
          <div className="h-full rounded-sm bg-surface-sunken/55 hairline border-border-hairline p-3 flex flex-col justify-between gap-1.5 min-w-0">
            <Text tone="secondary" size="xs">
              当前状态
            </Text>
            <div className="flex items-center gap-1.5">
              <StateDot
                state={meta.dot}
                tone={meta.dot === 'ongoing' ? 'accent' : 'default'}
              />
              <Chip tone={meta.chipTone}>{meta.label}</Chip>
            </div>
          </div>

          <div className="h-full rounded-sm bg-surface-sunken/55 hairline border-border-hairline p-3 flex flex-col justify-between gap-1.5 min-w-0">
            <Text tone="secondary" size="xs">
              所属工作区
            </Text>
            <div
              className="flex items-center gap-1.5 min-w-0"
              title={located.workspacePath ?? undefined}
            >
              <FolderIcon size={13} className="shrink-0 text-text-tertiary" />
              <Text size="row" strong truncate className="min-w-0">
                {located.workspaceName ?? '全局'}
              </Text>
            </div>
          </div>

          <div className="h-full rounded-sm bg-surface-sunken/55 hairline border-border-hairline p-3 flex flex-col justify-between gap-1.5 min-w-0">
            <Text tone="secondary" size="xs">
              {latestExecution !== null ? `最近执行（第 ${latestExecution.attempt} 次）` : '最近活动'}
            </Text>
            <Text size="row" strong className="block tabular-nums truncate">
              {executionText}
            </Text>
          </div>
        </div>
      )}

      {latestExecution === null && (
        <Text tone="tertiary" size="xs" className="block">
          这个目标还没有执行记录，暂时没有可进入的目标会话。
        </Text>
      )}

      {latestExecution !== null && latestExecution.unavailableReason != null && (
        <Text tone="tertiary" size="xs" className="block">
          {executionUnavailableText(latestExecution.unavailableReason)}
        </Text>
      )}
      {(located.status === 'active' || located.status === 'waiting') && (
        <Text tone="tertiary" size="xs" className="block">
          运行中的目标只能由主会话调用目标工具取消
        </Text>
      )}

      <GoalContractSections
        variant="dialog"
        compact={compact}
        completed={located.status === 'completed'}
        objective={objective}
        steps={detail?.steps ?? []}
        acceptance={detail?.acceptance ?? []}
        objectiveTruncated={detail?.objectiveTruncated === true}
        listsTruncated={detail?.listsTruncated === true}
        cancellationReason={detail?.cancellationReason ?? null}
        latestResultSummary={latestResult?.summaryPreview ?? null}
        latestResultSucceeded={latestResult?.succeeded ?? null}
        loading={loading}
        error={error}
      />
    </div>
  );
};
