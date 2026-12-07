import React from 'react';
import { GoalLine } from '@axon/ui-core/components/conversation/GoalActions';
import { EmptyState, HairlineStack, Text } from '@axon/ui-core/components/ui/surfaces';
import type { GoalCardView } from '@axon/ui-core/goalTypes';
import type { InspectorPlacement } from '../layout/inspectorPlacement';
import { MobileInspectorHost } from './MobileInspectorHost';

export interface MobileGoalsSheetProps {
  /** 是否打开目标抽屉。 */
  open: boolean;
  /** 停靠形态：宽屏右侧停靠或底部弹出层。 */
  placement?: InspectorPlacement;
  /** 本会话创建的目标列表。 */
  goals: GoalCardView[];
  /** 关闭回调。 */
  onClose: () => void;
  /** 点击目标条目跳转执行会话。 */
  onOpenGoal: (goal: GoalCardView) => void;
}

/** 移动端当前会话产生的目标清单面板。 */
export const MobileGoalsSheet: React.FC<MobileGoalsSheetProps> = ({
  open,
  placement = 'sheet',
  goals,
  onClose,
  onOpenGoal,
}) => {
  const now = Date.now();
  return (
    <MobileInspectorHost open={open} placement={placement} onClose={onClose} title={`目标 ${goals.length}`}>
      <div className="space-y-3">
        <Text tone="secondary" size="xs" className="block">
          展示本会话创建的后台执行目标，点选一行进入其执行会话。
        </Text>
        {goals.length === 0 ? (
          <EmptyState title="暂无关联目标" description="当前会话尚未创建后台执行目标。" />
        ) : (
          <HairlineStack>
            {goals.map((goal) => (
              <GoalLine
                key={goal.goalId}
                goal={goal}
                now={now}
                onOpen={() => onOpenGoal(goal)}
              />
            ))}
          </HairlineStack>
        )}
      </div>
    </MobileInspectorHost>
  );
};
