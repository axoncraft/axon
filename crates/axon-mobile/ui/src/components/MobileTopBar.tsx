import React from 'react';
import { shortenMobileTitle } from './mobileTitle';
import { IconButton } from '@axon/ui-core/components/ui/controls';
import { StateDot, Text, type StateDotState } from '@axon/ui-core/components/ui/surfaces';
import {
  AgentIcon,
  ChecklistIcon,
  ChevronDownIcon,
  GaugeIcon,
  IconCompose,
  IconPanelLeft,
  MoreIcon,
  RefreshIcon,
  TerminalIcon,
} from '@axon/ui-core/icons';
import type { MobileWindowClass } from '../layout/windowClass';
import { registerBackHandler, triggerHaptic } from '../layout/nativeBridge';
import { PhoneHandsetIcon } from './MobileIncomingCall';
import {
  entryAriaLabel,
  formatEntryBadgeCount,
  moreAriaLabel,
  resolveTopBarSessionEntries,
  type SessionEntryKey,
} from './mobileTopBarEntries';

export interface MobileTopBarProps {
  windowClass: MobileWindowClass;
  /** 矮屏横屏态：顶栏压缩为 44px 并把指标详情收入右上角图标入口。 */
  shortViewport?: boolean;
  /** 超窄竖屏（<360px 折叠外屏/分屏）：会话详情且已有角标时避让顶栏电话键，避免挤压标题。 */
  ultraCompact?: boolean;
  onToggleNav: () => void;
  title: string;
  statusDot: StateDotState;
  onOpenHostSheet: () => void;
  /** 仅主会话与首屏在左侧紧邻折叠键显示「新建会话」撰写按钮。 */
  showNewChat: boolean;
  /** 是否在对话页允许显示后台任务、子代理与目标入口。 */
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
  goalRunningCount?: number;
  subagentCount: number;
  subagentRunningCount?: number;
  jobCount: number;
  jobRunningCount?: number;
  refreshBusy: boolean;
  onCreateDraft: () => void;
  onOpenGoals: () => void;
  onOpenSubagents: () => void;
  onOpenJobs: () => void;
  onOpenMetrics?: () => void;
  onRefresh: () => void;
  /** 会话详情右上角：重新加载当前会话。 */
  onReloadSession?: () => void;
}

/** 叠在右上角入口图标上的运行中数量角标；没有运行中任务时不渲染。 */
const EntryBadge: React.FC<{ count: number }> = ({ count }) => {
  const text = formatEntryBadgeCount(count);
  if (text === null) return null;
  return (
    <span
      aria-hidden="true"
      className="pointer-events-none absolute top-1.5 right-1.5 min-w-[16px] h-4 px-1 rounded-full bg-primary text-white text-[10px] leading-4 text-center tabular-nums"
    >
      {text}
    </span>
  );
};

const ENTRY_ICON: Record<SessionEntryKey, React.ReactNode> = {
  jobs: <TerminalIcon size={18} />,
  subagents: <AgentIcon size={18} />,
  goals: <ChecklistIcon size={18} />,
};

/** 移动端唯一 52px 原生顶部应用栏：左侧合并侧栏切换与新建撰写，右侧按需展示角标或刷新。 */
export const MobileTopBar: React.FC<MobileTopBarProps> = ({
  windowClass,
  shortViewport = false,
  ultraCompact = false,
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
  goalRunningCount = 0,
  subagentCount,
  subagentRunningCount = 0,
  jobCount,
  jobRunningCount = 0,
  refreshBusy,
  onCreateDraft,
  onOpenGoals,
  onOpenSubagents,
  onOpenJobs,
  onOpenMetrics,
  onRefresh,
  onReloadSession,
}) => {
  const [moreOpen, setMoreOpen] = React.useState(false);
  const moreRootRef = React.useRef<HTMLDivElement | null>(null);
  const entryPlan = resolveTopBarSessionEntries(showSessionBadges && inSessionDetail, {
    goalCount,
    goalRunningCount,
    subagentCount,
    subagentRunningCount,
    jobCount,
    jobRunningCount,
  });
  const onOpenByKey: Record<SessionEntryKey, () => void> = {
    jobs: onOpenJobs,
    subagents: onOpenSubagents,
    goals: onOpenGoals,
  };
  const onlyEntry = entryPlan.singleEntry;
  const showMore = entryPlan.mode === 'more';

  React.useEffect(() => {
    if (!moreOpen) return undefined;
    if (!showMore) {
      setMoreOpen(false);
      return undefined;
    }
    const closeOnOutsidePointer = (event: PointerEvent): void => {
      const target = event.target;
      if (target instanceof Node && moreRootRef.current?.contains(target) === true) return;
      setMoreOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent): void => {
      if (event.key !== 'Escape') return;
      event.preventDefault();
      setMoreOpen(false);
    };
    const offBack = registerBackHandler(() => {
      setMoreOpen(false);
      return true;
    });
    document.addEventListener('pointerdown', closeOnOutsidePointer, true);
    document.addEventListener('keydown', closeOnEscape);
    return () => {
      offBack();
      document.removeEventListener('pointerdown', closeOnOutsidePointer, true);
      document.removeEventListener('keydown', closeOnEscape);
    };
  }, [moreOpen, showMore]);

  return (
  <header className={`shrink-0 ${shortViewport ? 'h-[44px]' : 'h-[52px]'} px-2.5 hairline-b border-border-hairline bg-canvas flex items-center justify-between gap-2`}>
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
      {shortViewport && showSessionBadges && inSessionDetail && onOpenMetrics !== undefined && (
        <IconButton
          label="指标详情"
          className="min-w-[44px] min-h-[44px] mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onOpenMetrics();
          }}
        >
          <GaugeIcon size={17} />
        </IconButton>
      )}
      {showSessionBadges && inSessionDetail && onReloadSession !== undefined && (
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
      {showSessionBadges &&
        onStartCall !== undefined &&
        !(ultraCompact && inSessionDetail && (onlyEntry !== null || showMore)) && (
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
      {onlyEntry !== null && (
        <IconButton
          label={entryAriaLabel(onlyEntry.label, onlyEntry.runningCount, onlyEntry.totalCount)}
          className="relative min-w-[44px] min-h-[44px] mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onOpenByKey[onlyEntry.key]();
          }}
        >
          {ENTRY_ICON[onlyEntry.key]}
          <EntryBadge count={onlyEntry.runningCount} />
        </IconButton>
      )}
      {showMore && (
        <div ref={moreRootRef} className="relative">
          <IconButton
            label={moreAriaLabel(entryPlan.totalRunningCount, entryPlan.entries.length)}
            aria-haspopup="menu"
            aria-expanded={moreOpen}
            className="relative min-w-[44px] min-h-[44px] mobile-pressable"
            onClick={() => {
              triggerHaptic('selection');
              setMoreOpen((open) => !open);
            }}
          >
            <MoreIcon size={18} />
            <EntryBadge count={entryPlan.totalRunningCount} />
          </IconButton>
          {moreOpen && (
            <div
              role="menu"
              className="absolute right-0 top-[calc(100%+4px)] z-[900] w-48 rounded-xl border border-border-hairline bg-surface p-1 shadow-panel"
            >
              {entryPlan.entries.map((entry) => {
                const badgeText = formatEntryBadgeCount(entry.runningCount);
                return (
                  <button
                    key={entry.key}
                    type="button"
                    role="menuitem"
                    aria-label={entryAriaLabel(entry.label, entry.runningCount, entry.totalCount)}
                    className="w-full min-h-[44px] px-2.5 py-2 flex items-center gap-2 rounded-lg text-left transition-colors duration-100 hover:bg-hover mobile-pressable"
                    onClick={() => {
                      triggerHaptic('selection');
                      setMoreOpen(false);
                      onOpenByKey[entry.key]();
                    }}
                  >
                    <span className="shrink-0 text-text-secondary">{ENTRY_ICON[entry.key]}</span>
                    <Text size="sm" className="min-w-0 flex-1 truncate">
                      {entry.label}
                    </Text>
                    {badgeText !== null && (
                      <span
                        aria-hidden="true"
                        className="shrink-0 min-w-[20px] h-5 px-1.5 rounded-full bg-primary text-white text-[11px] leading-5 text-center tabular-nums"
                      >
                        {badgeText}
                      </span>
                    )}
                  </button>
                );
              })}
            </div>
          )}
        </div>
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
};
