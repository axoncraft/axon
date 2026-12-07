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

export interface MobileTopBarProps {
  windowClass: MobileWindowClass;
  /** 矮屏横屏态：顶栏压缩为 44px 并把指标详情收入右上角图标入口。 */
  shortViewport?: boolean;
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
  subagentCount: number;
  jobCount: number;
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

/** 会话详情右上角可收敛的入口。 */
interface SessionEntry {
  key: string;
  label: string;
  count: number;
  icon: React.ReactNode;
  onOpen: () => void;
}

/** 直接展示单一入口时叠在图标上的数量角标。 */
const EntryBadge: React.FC<{ count: number }> = ({ count }) => (
  <span className="absolute top-1.5 right-1.5 min-w-[16px] h-4 px-1 rounded-full bg-primary text-white text-[10px] leading-4 text-center tabular-nums">
    {count}
  </span>
);

/** 移动端唯一 52px 原生顶部应用栏：左侧合并侧栏切换与新建撰写，右侧按需展示角标或刷新。 */
export const MobileTopBar: React.FC<MobileTopBarProps> = ({
  windowClass,
  shortViewport = false,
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
  jobCount,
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
  const entries: SessionEntry[] = showSessionBadges && inSessionDetail
    ? [
        { key: 'jobs', label: '后台任务', count: jobCount, icon: <TerminalIcon size={18} />, onOpen: onOpenJobs },
        { key: 'subagents', label: '子代理', count: subagentCount, icon: <AgentIcon size={18} />, onOpen: onOpenSubagents },
        { key: 'goals', label: '目标', count: goalCount, icon: <ChecklistIcon size={18} />, onOpen: onOpenGoals },
      ].filter((entry) => entry.count > 0)
    : [];
  const onlyEntry = entries.length === 1 ? entries[0] : null;
  const showMore = entries.length >= 2;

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
      {showSessionBadges && !(inSessionDetail && onReloadSession !== undefined) && onStartCall !== undefined && (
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
          label={onlyEntry.label}
          className="relative min-w-[44px] min-h-[44px] mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onlyEntry.onOpen();
          }}
        >
          {onlyEntry.icon}
          <EntryBadge count={onlyEntry.count} />
        </IconButton>
      )}
      {showMore && (
        <div ref={moreRootRef} className="relative">
          <IconButton
            label="更多会话入口"
            aria-haspopup="menu"
            aria-expanded={moreOpen}
            className="min-w-[44px] min-h-[44px] mobile-pressable"
            onClick={() => {
              triggerHaptic('selection');
              setMoreOpen((open) => !open);
            }}
          >
            <MoreIcon size={18} />
          </IconButton>
          {moreOpen && (
            <div
              role="menu"
              className="absolute right-0 top-[calc(100%+4px)] z-[900] w-48 rounded-xl border border-border-hairline bg-surface p-1 shadow-panel"
            >
              {entries.map((entry) => (
                <button
                  key={entry.key}
                  type="button"
                  role="menuitem"
                  className="w-full min-h-[44px] px-2.5 py-2 flex items-center gap-2 rounded-lg text-left transition-colors duration-100 hover:bg-hover mobile-pressable"
                  onClick={() => {
                    triggerHaptic('selection');
                    setMoreOpen(false);
                    entry.onOpen();
                  }}
                >
                  <span className="shrink-0 text-text-secondary">{entry.icon}</span>
                  <Text size="sm" className="min-w-0 flex-1 truncate">
                    {entry.label}
                  </Text>
                  <span className="shrink-0 min-w-[20px] h-5 px-1.5 rounded-full bg-surface-sunken text-[11px] leading-5 text-center tabular-nums text-text-secondary">
                    {entry.count}
                  </span>
                </button>
              ))}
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
