import React from 'react';

import { AlertCircleIcon, ChecklistIcon, RefreshIcon, SearchIcon } from '../../icons';
import type { GoalCardView, GoalDetailView } from '../../goalTypes';
import {
  countGoals,
  countSummary,
  hasSessionBinding,
  mobileSessionBlockedHint,
  selectGoals,
  type GoalColumnId,
  type GoalFilter,
} from '../../goals/model';
import { useGoalBoard, useGoalDetail } from '../../goals/useGoalBoard';
import { rememberGoalFocus, takeGoalFocus } from '../../goals/goalFocusReturn';
import { GOAL_LIST_LIMIT } from '../../goalIpc';
import { Button, Input, SegmentedControl } from '../ui/controls';
import { PageShell } from '../ui/shell';
import { Banner, EmptyState, LoadingState, Panel, Text } from '../ui/surfaces';
import { GoalBoard } from './GoalBoard';
import { GoalDetailDialog } from './GoalDetailDialog';
import { MobileGoalBoard } from './MobileGoalBoard';

/*
 * 目标看板页。
 *
 * 页面只负责看板本身：进入执行会话不再在这里画第二个页面，而是把执行会话的
 * 会话标识交给上层，由它选中 session 目标并切到真实会话视图。这样目标会话与
 * 普通子代理会话共用同一条渲染管线，逐字稿、轮次分割线与只读输入坞都是同一套实现。
 *
 * 数据只有一条来源：网关的只读 goals 面。页面不直连数据库，也不缓存第二份事实。
 */

/** 进入执行会话所需的会话目标。 */
export interface GoalSessionTarget {
  workspaceId: string;
  workspacePath: string;
  sessionId: string;
  title: string;
}

/** 自定义详情视图所需的参数（供移动端底部抽屉或其它宿主接管）。 */
export interface GoalDetailRenderProps {
  goal: GoalCardView | null;
  detail: GoalDetailView | null;
  loading: boolean;
  error: string | null;
  onClose: () => void;
  onEnterSession: (() => void) | null;
}

const FILTER_OPTIONS: readonly { value: GoalFilter; label: string }[] = [
  { value: 'all', label: '全部' },
  { value: 'open', label: '未完成' },
  { value: 'settled', label: '已结束' },
];

const PAGE_TITLE = '目标看板';

export interface GoalsPageProps {
  /** 进入执行会话：把会话目标交给上层，由它切到真实会话视图。 */
  onOpenSession?: (target: GoalSessionTarget) => void;
  /** 移动端看板布局（状态页签与自适应流式卡片）。 */
  mobile?: boolean;
  /** 嵌入移动工作台单顶栏，隐藏桌面 PageShell 顶栏。 */
  embedded?: boolean;
  /** 向外层顶栏注册看板刷新函数，避免页面内重复显示刷新按钮。 */
  onRegisterRefresh?: (refresh: (() => void) | null) => void;
  /** 自定义详情渲染（例如移动端接入原生底部抽屉）。 */
  renderDetail?: (props: GoalDetailRenderProps) => React.ReactNode;
}

export const GoalsPage: React.FC<GoalsPageProps> = ({
  onOpenSession,
  mobile = false,
  embedded = false,
  onRegisterRefresh,
  renderDetail,
}) => {
  const [query, setQuery] = React.useState('');
  const [filter, setFilter] = React.useState<GoalFilter>('all');
  const [expanded, setExpanded] = React.useState<GoalColumnId[]>([]);
  const [detailGoal, setDetailGoal] = React.useState<GoalCardView | null>(null);
  // 移动端「进入会话」不可用时的原地提示：不打开详情，也不静默失败。
  const [sessionHint, setSessionHint] = React.useState<string | null>(null);
  const sessionHintTimer = React.useRef<number | null>(null);
  const showSessionHint = React.useCallback((text: string) => {
    setSessionHint(text);
    if (sessionHintTimer.current !== null) window.clearTimeout(sessionHintTimer.current);
    sessionHintTimer.current = window.setTimeout(() => setSessionHint(null), 2600);
  }, []);
  React.useEffect(
    () => () => {
      if (sessionHintTimer.current !== null) window.clearTimeout(sessionHintTimer.current);
    },
    [],
  );
  // 看板始终是这一页的唯一视图，进入会话交给上层，因此看板不必为执行页暂停轮询。
  const feed = useGoalBoard();
  const detailFeed = useGoalDetail(detailGoal?.goalId ?? null, detailGoal !== null);

  React.useEffect(() => {
    if (onRegisterRefresh === undefined) return undefined;
    onRegisterRefresh(feed.refresh);
    return () => onRegisterRefresh(null);
  }, [onRegisterRefresh, feed.refresh]);

  const goals = feed.view?.goals ?? [];
  const visible = React.useMemo(
    () => selectGoals(goals, query, filter),
    [goals, query, filter],
  );
  // 计数口径取网关回执的 returned；筛选只改变看板里摆哪些卡。
  const counts = React.useMemo(
    () => countGoals(goals, feed.view?.returned ?? 0),
    [goals, feed.view?.returned],
  );
  const truncated = feed.view?.truncated === true;
  const hasActiveFilter = query.trim().length > 0 || filter !== 'all';

  /** 栏目一旦展开就保持展开：用户刚要求看全部，不该在下一拍轮询时被收回。 */
  const expandColumn = React.useCallback((column: GoalColumnId) => {
    setExpanded((current) => (current.includes(column) ? current : [...current, column]));
  }, []);

  const enterSession = React.useCallback(
    (goal: GoalCardView) => {
      const workspaceId = goal.workspaceId;
      const sessionId = goal.latestExecution?.sessionId ?? null;
      if (workspaceId === null || sessionId === null) return;
      setDetailGoal(null);
      // 记下来源卡：从执行会话退回看板时，焦点要落回这一张。
      rememberGoalFocus(goal.goalId);
      onOpenSession?.({
        workspaceId,
        workspacePath: goal.workspacePath ?? '',
        sessionId,
        title: goal.title,
      });
    },
    [onOpenSession],
  );

  /**
   * 退回看板时把焦点还给来源卡。
   *
   * 整页重新挂载过，不还原就落回 body。卡片要等这一拍的数据渲染出来才存在，因此
   * 取不到时把标识放回去，下一次数据到达再试一次；取到即清空，只还原一次。
   */
  const restoreFocus = React.useCallback(() => {
    const goalId = takeGoalFocus();
    if (goalId === null) return;
    const card = document.querySelector<HTMLElement>(`[data-goal-id="${goalId}"]`);
    const target = card?.querySelector<HTMLElement>('button:not([disabled])') ?? card ?? null;
    if (target === null) {
      rememberGoalFocus(goalId);
      return;
    }
    target.focus();
  }, []);

  const openGoal = React.useCallback(
    (goal: GoalCardView) => {
      if (hasSessionBinding(goal)) enterSession(goal);
      else setDetailGoal(goal);
    },
    [enterSession],
  );

  /**
   * 移动端「进入会话」的唯一入口。
   *
   * 能进就直达执行会话；进不去就原地给一条轻提示，绝不偷偷打开详情抽屉。
   * 两个按钮必须给出两种不同的回音，否则用户只会觉得点错了。
   */
  const openMobileSession = React.useCallback(
    (goal: GoalCardView) => {
      const hint = mobileSessionBlockedHint(goal);
      if (hint !== null) {
        showSessionHint(hint);
        return;
      }
      enterSession(goal);
    },
    [enterSession, showSessionHint],
  );

  const clearFilters = React.useCallback(() => {
    setQuery('');
    setFilter('all');
  }, []);

  /* 数据到达后再按来源卡复一次焦点：卡片这时候才真的在文档里。 */
  React.useEffect(() => {
    restoreFocus();
  }, [restoreFocus, visible]);

  const refreshAction = (
    <Button variant="ghost" size="sm" onClick={feed.refresh}>
      <RefreshIcon size={13} />
      刷新
    </Button>
  );

  const resolvedDetailGoal = detailGoal !== null ? (detailFeed.detail?.goal ?? detailGoal) : null;
  const detailProps: GoalDetailRenderProps = {
    goal: detailGoal,
    detail: detailFeed.detail,
    loading: detailFeed.loading,
    error: detailFeed.error,
    onClose: () => setDetailGoal(null),
    // 详情比列表多解析一步全局目标的工作区，因此「能否进会话」以详情为准：
    // 列表卡上没有工作区时，用户在这里仍然拿得到入口。
    onEnterSession:
      resolvedDetailGoal !== null && hasSessionBinding(resolvedDetailGoal)
        ? () => enterSession(resolvedDetailGoal)
        : null,
  };
  const detailNode = renderDetail !== undefined ? renderDetail(detailProps) : <GoalDetailDialog {...detailProps} />;

  if (mobile) {
    return (
      <>
        <MobileGoalBoard
          goals={goals}
          truncated={truncated}
          loading={feed.loading}
          error={feed.error}
          pollError={feed.pollError}
          hasData={feed.view !== null}
          query={query}
          onQueryChange={setQuery}
          expanded={expanded}
          onExpand={expandColumn}
          onRefresh={feed.refresh}
          hostRefreshHandled={onRegisterRefresh !== undefined}
          onInspectGoal={setDetailGoal}
          onOpenSession={openMobileSession}
        />
        {sessionHint !== null && (
          <div
            role="status"
            aria-live="polite"
            className="pointer-events-none fixed inset-x-0 bottom-6 z-50 flex justify-center px-6"
          >
            <span className="rounded-full bg-surface hairline border-border-hairline shadow-card px-4 py-2 text-xs text-text-primary">
              {sessionHint}
            </span>
          </div>
        )}
        {detailNode}
      </>
    );
  }

  const boardStage = (
      <div className="flex-1 min-h-0 flex flex-col gap-3.5">
        <div className="shrink-0 flex flex-wrap items-center gap-2.5">
          <div className="w-full sm:w-80">
            <Input
              icon={<SearchIcon size={13} />}
              value={query}
              placeholder="搜索目标、工作区或下一步"
              aria-label="搜索目标、工作区或下一步"
              onChange={(event) => setQuery(event.target.value)}
              onClear={query.length > 0 ? () => setQuery('') : undefined}
            />
          </div>
          <SegmentedControl
            label="按状态筛选"
            options={FILTER_OPTIONS}
            value={filter}
            onChange={setFilter}
          />
          <Text tone="tertiary" size="xs" className="ml-auto tabular-nums">
            {countSummary(counts, truncated, GOAL_LIST_LIMIT)}
          </Text>
        </div>

        {feed.pollError !== null && (
          <div className="shrink-0">
            <Banner
              tone="danger"
              icon={<AlertCircleIcon size={14} />}
              title={feed.pollError}
              action={refreshAction}
            />
          </div>
        )}

        {feed.loading ? (
          <LoadingState label="正在读取目标" className="flex-1" />
        ) : feed.view === null ? (
          <div className="shrink-0">
            <Banner
              tone="danger"
              icon={<AlertCircleIcon size={14} />}
              title={feed.error ?? '目标看板暂时读不到数据'}
              action={refreshAction}
            />
          </div>
        ) : goals.length === 0 ? (
          <Panel className="flex-1 min-h-0 flex items-center justify-center">
            <EmptyState
              icon={<ChecklistIcon size={20} />}
              title="还没有目标"
              description="在对话中交代需要持续推进的目标，进度会在这里集中跟进。"
            />
          </Panel>
        ) : visible.length === 0 && hasActiveFilter ? (
          <Panel className="flex-1 min-h-0 flex items-center justify-center">
            <EmptyState
              icon={<SearchIcon size={20} />}
              title="没有匹配的目标"
              description="换个关键词或切换状态筛选再看一次。"
              action={
                <Button variant="outline" size="sm" onClick={clearFilters}>
                  清除筛选
                </Button>
              }
            />
          </Panel>
        ) : (
          <GoalBoard
            goals={visible}
            expanded={expanded}
            onExpand={expandColumn}
            onOpenGoal={openGoal}
            now={Date.now()}
          />
        )}
      </div>
  );

  if (embedded) {
    return (
      <main className="flex-1 min-w-0 h-full flex flex-col bg-canvas overflow-clip">
        <div className="flex-1 min-h-0 overflow-clip">
          <div className="w-full h-full min-h-0 flex flex-col px-4 py-3.5">{boardStage}</div>
        </div>
        {detailNode}
      </main>
    );
  }

  return (
    <PageShell title={PAGE_TITLE} actions={refreshAction} fill wide>
      {boardStage}
      {detailNode}
    </PageShell>
  );
};
