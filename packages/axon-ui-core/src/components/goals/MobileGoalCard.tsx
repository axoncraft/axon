import React from 'react';

import { ChecklistIcon, ChevronRightIcon, FolderIcon } from '../../icons';
import type { GoalCardView } from '../../goalTypes';
import {
  distinctObjectivePreview,
  goalStatusMeta,
  hasSessionBinding,
  mobileGoalCue,
} from '../../goals/model';
import { formatDateTime } from '../pageFormat';
import { Chip, StateDot } from '../ui/surfaces';

/*
 * 移动端目标卡：脱离桌面四栏 172px 定高约束，按内容自适应舒展。
 *
 * 交互分两条独立动线（严禁 button 内嵌套 button）：
 * 1. 点卡片主体（含底栏左侧信息）打开目标契约详情抽屉；
 * 2. 若已绑定可回看逐字稿的执行会话，底栏右下提供独立「进入会话」直达胶囊（44px 触控热区）。
 */

export interface MobileGoalCardProps {
  goal: GoalCardView;
  now: number;
  /** 打开目标详情抽屉。 */
  onInspect: () => void;
  /** 直接进入执行会话。 */
  onOpenSession: () => void;
}

export const MobileGoalCard: React.FC<MobileGoalCardProps> = ({
  goal,
  now,
  onInspect,
  onOpenSession,
}) => {
  const meta = goalStatusMeta(goal.status);
  const activity = formatDateTime(goal.lastActivityAtMs, now);
  const workspace = goal.workspaceName ?? '全局';
  const objective = distinctObjectivePreview(goal);
  const cue = mobileGoalCue(goal);
  const canEnterSession = hasSessionBinding(goal);
  const cueSurfaceClass =
    cue?.tone === 'warning'
      ? 'bg-gold-soft'
      : cue?.tone === 'danger'
        ? 'bg-danger-soft'
        : 'bg-surface-sunken/75';

  const cueLabelClass =
    cue?.tone === 'warning'
      ? 'text-gold-ink'
      : cue?.tone === 'danger'
        ? 'text-danger'
        : cue?.tone === 'ok'
          ? 'text-ok-ink'
          : 'text-text-secondary';

  return (
    <article
      data-goal-card=""
      data-goal-id={goal.goalId}
      className="goal-card-in flex flex-col rounded-md bg-surface hairline border-border shadow-card overflow-hidden"
    >
      <button
        type="button"
        onClick={onInspect}
        className="w-full text-left px-3.5 pt-3 pb-2.5 flex flex-col gap-2 focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus active:opacity-80 transition-opacity duration-100"
      >
        <div className="flex items-start gap-2 min-w-0">
          <span className="shrink-0 inline-flex items-center h-[22px]">
            <StateDot
              state={meta.dot}
              tone={meta.dot === 'ongoing' ? 'accent' : 'default'}
            />
          </span>
          <span className="min-w-0 flex-1 text-heading-4 font-medium leading-[22px] text-text-primary line-clamp-2 break-words text-pretty">
            {goal.title}
          </span>
          <span className="shrink-0 inline-flex items-center h-[22px]">
            <Chip tone={meta.chipTone}>{meta.label}</Chip>
          </span>
        </div>

        {objective.length > 0 && (
          <p className="text-row leading-5 text-text-secondary line-clamp-2 break-words text-pretty">
            {objective}
          </p>
        )}

        {cue !== null && (
          <div
            className={`w-full rounded-sm px-2.5 py-1.5 flex items-baseline gap-1.5 min-w-0 ${cueSurfaceClass}`}
          >
            <span className={`shrink-0 text-xs font-medium leading-[18px] ${cueLabelClass}`}>
              {cue.label}
            </span>
            <span className="min-w-0 flex-1 text-xs leading-[18px] text-text-primary line-clamp-2 break-words text-pretty">
              {cue.text}
            </span>
          </div>
        )}
      </button>

      <div className="hairline-t border-border-hairline flex items-center gap-2 pr-2.5">
        <button
          type="button"
          onClick={onInspect}
          aria-label={`查看目标 ${goal.title} 详情`}
          className="flex-1 min-w-0 min-h-[44px] text-left px-3.5 py-2 flex items-center gap-1.5 text-micro text-text-tertiary tabular-nums focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus active:opacity-75 transition-opacity duration-100"
        >
          <FolderIcon size={12} className="shrink-0 text-text-caption" />
          <span className="truncate">{workspace}</span>
          {goal.stepCount > 0 && (
            <>
              <span aria-hidden="true" className="shrink-0 text-text-caption">
                ·
              </span>
              <span className="shrink-0">{goal.stepCount} 步</span>
            </>
          )}
          <span aria-hidden="true" className="shrink-0 text-text-caption">
            ·
          </span>
          <span className="shrink-0 font-mono text-text-caption">{activity}</span>
        </button>

        {canEnterSession ? (
          <button
            type="button"
            onClick={onOpenSession}
            className="axon-hit-y relative shrink-0 inline-flex items-center gap-0.5 h-8 px-2.5 rounded-full bg-surface-sunken text-xs font-medium text-text-link hover:bg-hover active:scale-[0.98] transition-transform duration-100 focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus"
          >
            <span>进入会话</span>
            <ChevronRightIcon size={12} />
          </button>
        ) : (
          <button
            type="button"
            onClick={onInspect}
            aria-label={`查看 ${goal.title} 详情`}
            className="axon-hit-y relative shrink-0 inline-flex items-center gap-1 h-8 px-2 rounded-sm text-xs font-medium text-text-secondary hover:text-text-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus"
          >
            <ChecklistIcon size={12} />
            <span>详情</span>
          </button>
        )}
      </div>
    </article>
  );
};
