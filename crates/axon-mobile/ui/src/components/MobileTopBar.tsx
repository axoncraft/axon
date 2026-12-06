import React from 'react';
import { shortenMobileTitle } from './mobileTitle';
import { IconButton } from '@axon/ui-core/components/ui/controls';
import { StateDot, Text, type StateDotState } from '@axon/ui-core/components/ui/surfaces';
import {
  AgentIcon,
  ChecklistIcon,
  ChevronDownIcon,
  IconCompose,
  IconPanelLeft,
  RefreshIcon,
} from '@axon/ui-core/icons';
import type { MobileWindowClass } from '../layout/windowClass';
import { triggerHaptic } from '../layout/nativeBridge';
import { PhoneHandsetIcon } from './MobileIncomingCall';

export interface MobileTopBarProps {
  windowClass: MobileWindowClass;
  onToggleNav: () => void;
  title: string;
  statusDot: StateDotState;
  onOpenHostSheet: () => void;
  /** 仅主会话与首屏在左侧紧邻折叠键显示「新建会话」撰写按钮。 */
  showNewChat: boolean;
  /** 是否在对话页允许显示目标与子代理角标入口。 */
  showSessionBadges: boolean;
  /** 非对话页或未连接时在右侧显示刷新动作。 */
  showRefresh: boolean;
  /** 二级页面（设置、用量、记忆等）：左侧换成返回，标题点击也返回，不再弹主机面板。 */
  showBack?: boolean;
  onBack?: () => void;
  /** 首屏打电话：从顶栏直接发起语音通话，与输入坞里的「打电话」同一动作。 */
  onStartCall?: () => void;
  inSessionDetail: boolean;
  goalCount: number;
  subagentCount: number;
  refreshBusy: boolean;
  onCreateDraft: () => void;
  onOpenGoals: () => void;
  onOpenSubagents: () => void;
  onRefresh: () => void;
  /** 会话详情右上角：重新加载当前会话。 */
  onReloadSession?: () => void;
}

/** 移动端唯一 52px 原生顶部应用栏：左侧合并侧栏切换与新建撰写，右侧按需展示角标或刷新。 */
export const MobileTopBar: React.FC<MobileTopBarProps> = ({
  windowClass,
  onToggleNav,
  title,
  statusDot,
  onOpenHostSheet,
  showNewChat,
  showSessionBadges,
  showRefresh,
  showBack = false,
  onBack,
  onStartCall,
  inSessionDetail,
  goalCount,
  subagentCount,
  refreshBusy,
  onCreateDraft,
  onOpenGoals,
  onOpenSubagents,
  onRefresh,
  onReloadSession,
}) => (
  <header className="shrink-0 h-[52px] px-2.5 hairline-b border-border-hairline bg-canvas flex items-center justify-between gap-2">
    <div className="flex items-center gap-0.5 min-w-0 flex-1">
      {showBack ? (
        <IconButton
          label="返回"
          className="min-w-[44px] min-h-[44px] shrink-0 mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onBack?.();
          }}
        >
          <ChevronDownIcon size={18} className="rotate-90" />
        </IconButton>
      ) : (
        windowClass !== 'medium' && (
          <IconButton
            label="切换工作区导航"
            className="min-w-[44px] min-h-[44px] shrink-0 mobile-pressable"
            onClick={() => {
              triggerHaptic('selection');
              onToggleNav();
            }}
          >
            <IconPanelLeft size={18} />
          </IconButton>
        )
      )}
      {showNewChat && (
        <IconButton
          label="新建会话"
          className="min-w-[44px] min-h-[44px] shrink-0 mobile-pressable"
          onClick={onCreateDraft}
        >
          <IconCompose size={18} />
        </IconButton>
      )}

      <button
        type="button"
        aria-label={title}
        title={title}
        className="flex items-center gap-2 min-w-0 flex-1 text-left min-h-[44px] px-1 rounded-lg mobile-pressable"
        onClick={() => {
          triggerHaptic('selection');
          if (showBack) {
            onBack?.();
            return;
          }
          onOpenHostSheet();
        }}
      >
        <StateDot state={statusDot} />
        <Text size="sm" strong className="min-w-0 flex-1 truncate">
          {shortenMobileTitle(title)}
        </Text>
      </button>
    </div>

    <div className="flex items-center gap-0.5 shrink-0">
      {inSessionDetail && onReloadSession !== undefined && (
        <IconButton
          label="重新加载会话"
          className="min-w-[44px] min-h-[44px] mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onReloadSession();
          }}
        >
          <RefreshIcon size={18} />
        </IconButton>
      )}
      {!(inSessionDetail && onReloadSession !== undefined) && onStartCall !== undefined && (
        <IconButton
          label="打电话"
          className="min-w-[44px] min-h-[44px] mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onStartCall();
          }}
        >
          <PhoneHandsetIcon size={18} />
        </IconButton>
      )}
      {showSessionBadges && inSessionDetail && goalCount > 0 && (
        <IconButton
          label="目标"
          className="relative min-w-[44px] min-h-[44px] mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onOpenGoals();
          }}
        >
          <ChecklistIcon size={18} />
          <span className="absolute top-1.5 right-1.5 min-w-[16px] h-4 px-1 rounded-full bg-primary text-white text-[10px] leading-4 text-center tabular-nums">
            {goalCount}
          </span>
        </IconButton>
      )}
      {showSessionBadges && inSessionDetail && subagentCount > 0 && (
        <IconButton
          label="子代理"
          className="relative min-w-[44px] min-h-[44px] mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onOpenSubagents();
          }}
        >
          <AgentIcon size={18} />
          <span className="absolute top-1.5 right-1.5 min-w-[16px] h-4 px-1 rounded-full bg-primary text-white text-[10px] leading-4 text-center tabular-nums">
            {subagentCount}
          </span>
        </IconButton>
      )}
      {showRefresh && (
        <IconButton
          label="重新探测与刷新"
          disabled={refreshBusy}
          className="min-w-[44px] min-h-[44px] mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onRefresh();
          }}
        >
          <RefreshIcon size={17} />
        </IconButton>
      )}
    </div>
  </header>
);
