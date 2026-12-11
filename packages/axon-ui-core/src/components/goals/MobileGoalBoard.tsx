import React from 'react';

import { AlertCircleIcon, ChecklistIcon, RefreshIcon, SearchIcon } from '../../icons';
import type { GoalCardView } from '../../goalTypes';
import {
  GOAL_MOBILE_TABS,
  countMobileTabs,
  matchesQuery,
  mobileGoalGroups,
  mobileTabEmptyCopy,
  mobileTabSlice,
  type GoalColumnId,
  type GoalColumnSlice,
  type GoalMobileTabId,
} from '../../goals/model';
import { GOAL_LIST_LIMIT } from '../../goalIpc';
import { Button, IconButton, Input } from '../ui/controls';
import { Banner, EmptyState, LoadingState, Panel, StateDot, Text } from '../ui/surfaces';
import { MobileGoalCard } from './MobileGoalCard';

export interface MobileGoalBoardProps {
  goals: readonly GoalCardView[];
  truncated: boolean;
  loading: boolean;
  error: string | null;
  pollError: string | null;
  hasData: boolean;
  query: string;
  onQueryChange: (next: string) => void;
  expanded: readonly GoalColumnId[];
  onExpand: (column: GoalColumnId) => void;
  onRefresh: () => void;
  /** 是否已由外层宿主的单顶栏承接刷新动作（有则不重复渲染行内刷新按钮）。 */
  hostRefreshHandled?: boolean;
  onInspectGoal: (goal: GoalCardView) => void;
  onOpenSession: (goal: GoalCardView) => void;
}

/** 移动端目标看板：吸顶搜索 + 五档状态页签 + 自适应流式卡组。 */
export const MobileGoalBoard: React.FC<MobileGoalBoardProps> = ({
  goals,
  truncated,
  loading,
  error,
  pollError,
  hasData,
  query,
  onQueryChange,
  expanded,
  onExpand,
  onRefresh,
  hostRefreshHandled = false,
  onInspectGoal,
  onOpenSession,
}) => {
  const [activeTab, setActiveTab] = React.useState<GoalMobileTabId>('all');
  const scrollRef = React.useRef<HTMLDivElement | null>(null);
  /** 页签按钮引用：键盘切换时把真实焦点一并带走，保证 roving tabindex 与选中态同步。 */
  const tabRefs = React.useRef<Partial<Record<GoalMobileTabId, HTMLButtonElement | null>>>({});
  const searchRef = React.useRef<HTMLInputElement | null>(null);
  const hasQuery = query.trim().length > 0;
  const now = Date.now();

  const searchedGoals = React.useMemo(
    () => (hasQuery ? goals.filter((goal) => matchesQuery(goal, query)) : [...goals]),
    [goals, query],
  );

  const tabCounts = React.useMemo(() => countMobileTabs(searchedGoals), [searchedGoals]);

  const groups = React.useMemo(() => {
    if (activeTab === 'all') {
      return mobileGoalGroups(searchedGoals, expanded);
    }
    const slice = mobileTabSlice(searchedGoals, activeTab, expanded);
    return slice.total > 0 ? [slice] : [];
  }, [activeTab, searchedGoals, expanded]);

  const handleTabChange = (nextTab: GoalMobileTabId, moveFocus = false): void => {
    setActiveTab(nextTab);
    scrollRef.current?.scrollTo({ top: 0 });
    if (moveFocus) tabRefs.current[nextTab]?.focus();
  };

  const handleTabKeyDown = (event: React.KeyboardEvent<HTMLDivElement>): void => {
    const index = GOAL_MOBILE_TABS.findIndex((tab) => tab.id === activeTab);
    if (index < 0) return;
    if (event.key === 'ArrowRight') {
      event.preventDefault();
      const next = GOAL_MOBILE_TABS[(index + 1) % GOAL_MOBILE_TABS.length];
      handleTabChange(next.id, true);
    } else if (event.key === 'ArrowLeft') {
      event.preventDefault();
      const next =
        GOAL_MOBILE_TABS[(index - 1 + GOAL_MOBILE_TABS.length) % GOAL_MOBILE_TABS.length];
      handleTabChange(next.id, true);
    } else if (event.key === 'Home') {
      event.preventDefault();
      handleTabChange(GOAL_MOBILE_TABS[0].id, true);
    } else if (event.key === 'End') {
      event.preventDefault();
      handleTabChange(GOAL_MOBILE_TABS[GOAL_MOBILE_TABS.length - 1].id, true);
    }
  };

  const renderGroupSection = (group: GoalColumnSlice, showHeader: boolean) => (
    <section key={group.id} aria-label={`${group.label}，${group.total} 个目标`} className="space-y-2.5">
      {showHeader && (
        <header className="flex items-center gap-2 px-0.5">
          <StateDot
            state={group.dot}
            tone={group.dot === 'ongoing' ? 'accent' : 'default'}
          />
          <Text size="xs" tone="secondary" strong>
            {group.label}
          </Text>
          <span className="inline-flex items-center justify-center min-w-5 h-4 px-1.5 rounded-full bg-surface hairline border-border-hairline font-mono text-micro tabular-nums text-text-tertiary">
            {group.total}
          </span>
        </header>
      )}

      <div className="grid grid-cols-1 @[560px]:grid-cols-2 gap-2.5">
        {group.visible.map((goal) => (
          <MobileGoalCard
            key={goal.goalId}
            goal={goal}
            now={now}
            onInspect={() => onInspectGoal(goal)}
            onOpenSession={() => onOpenSession(goal)}
          />
        ))}
      </div>

      {group.hidden > 0 && (
        <button
          type="button"
          onClick={() => onExpand(group.id)}
          className="btn-tactile w-full h-9 rounded-sm bg-surface hairline border-border-hairline text-xs font-medium text-text-secondary hover:text-text-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus"
        >
          显示其余 {group.hidden} 个{showHeader ? group.label : ''}
        </button>
      )}
    </section>
  );

  const renderBody = () => {
    if (loading) {
      return <LoadingState label="正在读取目标" className="min-h-[240px]" />;
    }
    if (!hasData) {
      return (
        <Banner
          tone="danger"
          icon={<AlertCircleIcon size={14} />}
          title={error ?? '目标看板暂时读不到数据'}
          action={
            <Button variant="outline" size="sm" onClick={onRefresh}>
              重试
            </Button>
          }
        />
      );
    }
    if (goals.length === 0) {
      return (
        <Panel className="p-4">
          <EmptyState
            icon={<ChecklistIcon size={20} />}
            title="还没有目标"
            description="在对话中交代需要持续推进的目标，进度会在这里集中跟进。"
          />
        </Panel>
      );
    }
    if (groups.length === 0) {
      const empty = mobileTabEmptyCopy(activeTab, hasQuery);
      return (
        <Panel className="p-4">
          <EmptyState
            icon={hasQuery ? <SearchIcon size={20} /> : <ChecklistIcon size={20} />}
            title={empty.title}
            description={empty.description}
            action={
              empty.action === 'clear-query' ? (
                <div className="flex flex-wrap items-center justify-center gap-2">
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={(event) => {
                      onQueryChange('');
                      // 键盘触发时把焦点送回搜索框，触屏点击则不弹键盘。
                      if (event.detail === 0) searchRef.current?.focus();
                    }}
                  >
                    清除搜索
                  </Button>
                  {activeTab !== 'all' && (
                    <Button variant="ghost" size="sm" onClick={() => handleTabChange('all', true)}>
                      查看全部
                    </Button>
                  )}
                </div>
              ) : empty.action === 'show-all' ? (
                <Button variant="outline" size="sm" onClick={() => handleTabChange('all', true)}>
                  查看全部目标
                </Button>
              ) : undefined
            }
          />
        </Panel>
      );
    }
    return (
      <div className="space-y-4">
        {groups.map((group) => renderGroupSection(group, activeTab === 'all'))}
        {truncated && (
          <Text tone="caption" size="micro" className="block text-center pb-1 tabular-nums">
            已达上限，仅显示 {GOAL_LIST_LIMIT} 个目标
          </Text>
        )}
      </div>
    );
  };

  return (
    <div className="flex-1 min-h-0 flex flex-col bg-canvas overflow-clip">
      <div className="shrink-0 bg-canvas hairline-b border-border-hairline">
        <div className="px-3.5 pt-2.5 pb-1.5 flex items-center gap-2">
          <div className="flex-1 min-w-0">
            <Input
              ref={searchRef}
              icon={<SearchIcon size={14} />}
              value={query}
              placeholder="搜索目标、工作区或下一步"
              aria-label="搜索目标、工作区或下一步"
              className="h-9"
              onChange={(event) => onQueryChange(event.target.value)}
              onClear={hasQuery ? () => onQueryChange('') : undefined}
            />
          </div>
          {!hostRefreshHandled && (
            <IconButton
              label="刷新目标看板"
              size="md"
              className="shrink-0"
              onClick={onRefresh}
            >
              <RefreshIcon size={16} />
            </IconButton>
          )}
        </div>

        <div
          role="tablist"
          aria-label="目标状态分类"
          onKeyDown={handleTabKeyDown}
          className="flex items-center justify-between sm:justify-start gap-1 sm:gap-4 px-3.5 overflow-x-auto whitespace-nowrap"
        >
          {GOAL_MOBILE_TABS.map((tab) => {
            const active = tab.id === activeTab;
            const count = tabCounts[tab.id];
            return (
              <button
                key={tab.id}
                ref={(node) => {
                  tabRefs.current[tab.id] = node;
                }}
                type="button"
                role="tab"
                id={`goal-mobile-tab-${tab.id}`}
                aria-selected={active}
                aria-controls="goal-mobile-goal-panel"
                tabIndex={active ? 0 : -1}
                onClick={() => handleTabChange(tab.id)}
                className={`relative shrink-0 inline-flex items-center gap-1 px-1 min-h-[44px] text-row transition-colors duration-100 focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus ${
                  active
                    ? 'text-text-primary font-medium'
                    : 'text-text-secondary hover:text-text-primary'
                }`}
              >
                <span>{tab.label}</span>
                <span
                  className={`inline-flex items-center justify-center min-w-[16px] h-4 px-1 rounded-full font-mono text-micro tabular-nums ${
                    active
                      ? 'bg-surface-sunken text-text-primary'
                      : count > 0
                        ? 'bg-surface-sunken text-text-tertiary'
                        : 'text-text-caption'
                  }`}
                >
                  {count}
                </span>
                <span
                  aria-hidden="true"
                  className={`absolute left-0.5 right-0.5 bottom-0 h-0.5 rounded-full transition-opacity duration-100 ${
                    active ? 'bg-primary opacity-100' : 'opacity-0'
                  }`}
                />
              </button>
            );
          })}
        </div>
      </div>

      <div
        ref={scrollRef}
        id="goal-mobile-goal-panel"
        role="tabpanel"
        aria-labelledby={`goal-mobile-tab-${activeTab}`}
        tabIndex={0}
        className="@container flex-1 min-h-0 overflow-y-auto bg-surface-sunken/45 px-3.5 py-3 space-y-3 focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus"
      >
        {pollError !== null && (
          <Banner
            tone="danger"
            icon={<AlertCircleIcon size={14} />}
            title={pollError}
            action={
              <Button variant="outline" size="sm" onClick={onRefresh}>
                刷新
              </Button>
            }
          />
        )}
        {renderBody()}
      </div>
    </div>
  );
};
