import React from 'react';

import type { GoalCardView, GoalDetailView } from '../../goalTypes';
import { hasSessionBinding } from '../../goals/model';
import { Dialog } from '../ui/overlays';
import { GoalDetailContent } from './GoalDetailContent';

/*
 * 目标详情弹窗。
 *
 * 顶部以紧凑信息格呈现状态、所属工作区、最近活动与执行轮次，
 * 主体直接复用 `GoalContractSections` 呈现目标内容、序号化步骤与验收标准，
 * 与执行会话顶部的概览卡保持同一套阅读排版。
 */

export interface GoalDetailDialogProps {
  /** 当前打开的目标；为空表示关闭。 */
  goal: GoalCardView | null;
  detail: GoalDetailView | null;
  loading: boolean;
  error: string | null;
  onClose: () => void;
  /** 进入执行会话；目标没有可订阅会话时不给这个动作。 */
  onEnterSession: (() => void) | null;
}

export const GoalDetailDialog: React.FC<GoalDetailDialogProps> = ({
  goal,
  detail,
  loading,
  error,
  onClose,
  onEnterSession,
}) => {
  if (goal === null) {
    return (
      <Dialog open={false} onClose={onClose} title="目标详情" size="lg">
        {null}
      </Dialog>
    );
  }

  // 详情比列表多解析一步全局目标的工作区，因此面板里的工作区与入口都以详情为准。
  const located = detail?.goal ?? goal;

  return (
    <Dialog
      open
      onClose={onClose}
      title={located.title}
      size="lg"
      primary={
        onEnterSession !== null && hasSessionBinding(located)
          ? { label: '进入会话', onClick: onEnterSession }
          : undefined
      }
    >
      <GoalDetailContent
        goal={goal}
        detail={detail}
        loading={loading}
        error={error}
      />
    </Dialog>
  );
};
