import React from 'react';
import { GoalDetailContent } from '@axon/ui-core/components/goals/GoalDetailContent';
import type { GoalDetailRenderProps } from '@axon/ui-core/components/goals/GoalsPage';
import { Button } from '@axon/ui-core/components/ui/controls';
import { hasSessionBinding } from '@axon/ui-core/goals/model';
import { ChevronRightIcon } from '@axon/ui-core/icons';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileBottomSheet } from './MobileBottomSheet';

/** 移动端目标详情底部抽屉：紧凑概览 + 契约正文 + 贴底直达执行会话动作。 */
export const MobileGoalDetailSheet: React.FC<GoalDetailRenderProps> = ({
  goal,
  detail,
  loading,
  error,
  onClose,
  onEnterSession,
}) => {
  const located = detail?.goal ?? goal;
  const canEnter = located !== null && onEnterSession !== null && hasSessionBinding(located);

  return (
    <MobileBottomSheet
      open={goal !== null}
      onClose={onClose}
      title={located?.title ?? '目标详情'}
    >
      {goal !== null && (
        <div className="pb-1">
          <GoalDetailContent
            goal={goal}
            detail={detail}
            loading={loading}
            error={error}
            compact
          />
          {canEnter && (
            <div className="sticky bottom-0 -mx-4 mt-3 px-4 pt-2.5 pb-1 bg-surface hairline-t border-border-hairline">
              <Button
                variant="primary"
                size="md"
                className="w-full h-11"
                onClick={() => {
                  triggerHaptic('selection');
                  onEnterSession();
                }}
              >
                <span>进入执行会话</span>
                <ChevronRightIcon size={15} />
              </Button>
            </div>
          )}
        </div>
      )}
    </MobileBottomSheet>
  );
};
