import React from "react";
import type {
  CronListResult,
  CronSessionFilter,
  CronSessionSummary,
  CronSessionsResult,
} from "../../types";
import * as ipc from "../../ipc";
import {
  AlertCircleIcon,
  ChevronDownIcon,
  ClockIcon,
  SearchIcon,
  SettingsIcon,
} from "../../icons";
import { Button, IconButton, Input, SegmentedControl } from "../ui/controls";
import { Dropdown, MenuItem } from "../ui/overlays";
import { Pagination, compactRange } from "../ui/pagination";
import {
  Banner,
  Chip,
  EmptyState,
  LoadingState,
  StateDot,
  Text,
} from "../ui/surfaces";
import { AutomationListShell } from "./AutomationListShell";
import { formatDateTime } from "../pageFormat";
import {
  SESSION_FILTERS,
  sessionCountText,
  sessionEmptyState,
  sessionJobLabel,
  sessionResultText,
  sessionRunState,
  sessionTitleOf,
} from "./sessionList";
import { JOB_FILTERS, jobFilterStatus, type JobFilter } from "./listFilters";

const PAGE_SIZE = 20;
const TASK_PAGE_SIZE = 20;
const POLL_MS = 5_000;
const SEARCH_DEBOUNCE_MS = 250;

const pageCount = (total: number, pageSize: number) =>
  Math.max(1, Math.ceil(total / pageSize));

const rangeSummary = (page: number, pageSize: number, total: number): string => {
  const start = (page - 1) * pageSize + 1;
  const end = Math.min(page * pageSize, total);
  return `第 ${start} 至 ${end} 条，共 ${total} 条`;
};

export interface AutomationSessionsPanelProps {
  /** 当前聚焦的任务标识；为空表示看全部自动化会话。 */
  focusedJobId: string | null;
  /** 清除聚焦，回到全部会话。 */
  onClearFocus: () => void;
  /** 聚焦某条任务的会话（不离开会话列表）。 */
  onFocusJob: (jobId: string) => void;
  /** 进入会话。 */
  onOpenSession: (session: CronSessionSummary) => void;
  /** 打开某条任务的详情。 */
  onOpenTask: (jobId: string) => void;
  className?: string;
}

/**
 * 自动化会话列表：任务产生的每一条 cron 会话都在这里直达。
 *
 * 宽屏是右侧主区，窄屏是默认首屏；两条路径共用同一份读取与同一套卡片，
 * 差异只在容器查询下的行内密度。列表本身不缓存第二份事实：分页、筛选与
 * 搜索都由网关完成，前端只按回执渲染。
 */
export const AutomationSessionsPanel: React.FC<AutomationSessionsPanelProps> = ({
  focusedJobId,
  onClearFocus,
  onFocusJob,
  onOpenSession,
  onOpenTask,
  className = "",
}) => {
  const [query, setQuery] = React.useState("");
  /** 搜索防抖后的生效值：输入法逐字触发时只发最后一次请求。 */
  const [appliedQuery, setAppliedQuery] = React.useState("");
  const [filter, setFilter] = React.useState<CronSessionFilter>("all");
  const [page, setPage] = React.useState(1);
  const [result, setResult] = React.useState<CronSessionsResult | null>(null);
  const [loading, setLoading] = React.useState(true);
  const [error, setError] = React.useState<string | null>(null);
  /** 任务选择弹窗：筛选、搜索与分页都在弹窗内完成，不占页面空间。 */
  const [taskOpen, setTaskOpen] = React.useState(false);
  const [taskQuery, setTaskQuery] = React.useState("");
  const [appliedTaskQuery, setAppliedTaskQuery] = React.useState("");
  const [taskFilter, setTaskFilter] = React.useState<JobFilter>("all");
  const [taskPage, setTaskPage] = React.useState(1);
  const [taskResult, setTaskResult] = React.useState<CronListResult | null>(null);
  const [taskLoading, setTaskLoading] = React.useState(false);
  const serial = React.useRef(0);
  const taskSerial = React.useRef(0);
  const focusedId = focusedJobId;

  React.useEffect(() => {
    const timer = window.setTimeout(() => setAppliedQuery(query.trim()), SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [query]);

  React.useEffect(() => {
    const timer = window.setTimeout(
      () => setAppliedTaskQuery(taskQuery.trim()),
      SEARCH_DEBOUNCE_MS,
    );
    return () => window.clearTimeout(timer);
  }, [taskQuery]);

  /** 弹窗打开后按「筛选 + 搜索 + 页码」读任务页；关闭时作废在途请求。 */
  React.useEffect(() => {
    if (!taskOpen) return undefined;
    const request = ++taskSerial.current;
    setTaskLoading(true);
    void ipc
      .cronList(taskPage, TASK_PAGE_SIZE, jobFilterStatus(taskFilter), appliedTaskQuery)
      .then((next) => {
        if (request === taskSerial.current) setTaskResult(next);
      })
      .catch(() => {
        if (request === taskSerial.current) {
          setTaskResult((current) => current ?? null);
        }
      })
      .finally(() => {
        if (request === taskSerial.current) setTaskLoading(false);
      });
    return () => {
      taskSerial.current += 1;
    };
  }, [taskOpen, taskPage, taskFilter, appliedTaskQuery]);

  const refresh = React.useCallback(
    async (targetPage = page, silent = false) => {
      const request = ++serial.current;
      if (!silent) setLoading(true);
      try {
        const next = await ipc.cronSessions({
          page: targetPage,
          pageSize: PAGE_SIZE,
          search: appliedQuery,
          jobId: focusedId ?? undefined,
          filter,
        });
        if (request !== serial.current) return;
        setResult(next);
        setError(null);
      } catch (failure) {
        if (request !== serial.current) return;
        setError(failure instanceof Error ? failure.message : "读取自动化会话失败");
      } finally {
        if (request === serial.current) setLoading(false);
      }
    },
    [appliedQuery, filter, focusedId, page],
  );

  React.useEffect(() => {
    setPage(1);
  }, [appliedQuery, filter, focusedId]);

  React.useEffect(() => {
    void refresh(page);
  }, [refresh, page]);

  const runningCount = result?.runningCount ?? 0;
  React.useEffect(() => {
    if (runningCount === 0) return;
    const timer = window.setInterval(() => {
      void refresh(page, true);
    }, POLL_MS);
    return () => window.clearInterval(timer);
  }, [runningCount, refresh, page]);

  const searching = appliedQuery.length > 0;
  const empty = sessionEmptyState(filter, searching);
  const sessions = result?.sessions ?? [];
  const focusedName =
    focusedId === null
      ? null
      : (taskResult?.jobs.find((job) => job.jobId === focusedId)?.name ??
        sessions[0]?.jobName ??
        "任务会话");

  return (
    <AutomationListShell
      className={className}
      toolbar={
        <>
          {/* 搜索 + 任务选择 + 状态筛选；标题与计数归页面外壳。 */}
          <Input
          className="h-10"
          icon={<SearchIcon size={14} />}
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder="搜索会话或任务"
          aria-label="搜索自动化会话"
          onClear={() => setQuery("")}
        />
        <div className="flex items-center gap-2">
          <Dropdown
            align="start"
            closeOnSelect
            className="min-w-0 flex-1"
            menuClassName="w-[360px] max-w-[calc(100vw-48px)] p-0 [&_button]:h-9"
            onOpenChange={(open) => {
              setTaskOpen(open);
              // 每次打开都从「全部 + 空搜索 + 第一页」开始：选择器不是记忆型控件。
              if (open) {
                setTaskQuery("");
                setAppliedTaskQuery("");
                setTaskFilter("all");
                setTaskPage(1);
              }
            }}
            trigger={({ open, toggle }) => (
              <Button
                variant="outline"
                size="sm"
                className="!h-10 w-full justify-between"
                aria-expanded={open}
                onClick={toggle}
              >
                <span className="min-w-0 truncate">
                  {focusedName === null ? "全部任务" : `任务：${focusedName}`}
                </span>
                <ChevronDownIcon size={12} className="shrink-0 text-text-tertiary" />
              </Button>
            )}
          >
            {/* 弹窗内自带搜索、状态筛选与分页：任务再多也不用在一个长列表里找。 */}
            <div className="space-y-1.5 p-1.5" onKeyDown={(event) => event.stopPropagation()}>
              <Input
                className="h-9"
                icon={<SearchIcon size={13} />}
                value={taskQuery}
                onChange={(event) => setTaskQuery(event.target.value)}
                placeholder="搜索任务"
                aria-label="搜索任务"
                onClear={() => setTaskQuery("")}
              />
              <SegmentedControl
                label="任务状态筛选"
                options={JOB_FILTERS}
                value={taskFilter}
                onChange={(next) => {
                  setTaskFilter(next);
                  setTaskPage(1);
                }}
                className="w-full [&_button]:h-7"
              />
            </div>
            <div className="max-h-[300px] overflow-y-auto scroll-visible border-t border-border-hairline p-1">
              <MenuItem selected={focusedId === null} onSelect={onClearFocus}>
                全部任务
              </MenuItem>
              {taskResult?.jobs.map((job) => (
                <MenuItem
                  key={job.jobId}
                  selected={job.jobId === focusedId}
                  onSelect={() => onFocusJob(job.jobId)}
                >
                  {job.name}
                </MenuItem>
              ))}
              {!taskLoading && taskResult !== null && taskResult.jobs.length === 0 && (
                <Text tone="tertiary" size="xs" className="block px-2 py-2">
                  没有匹配的任务
                </Text>
              )}
              {taskLoading && (
                <Text tone="tertiary" size="xs" className="block px-2 py-2">
                  读取中…
                </Text>
              )}
            </div>
            {(taskResult?.total ?? 0) > TASK_PAGE_SIZE && (
              <div
                className="flex items-center justify-between border-t border-border-hairline px-1 py-1"
                onKeyDown={(event) => event.stopPropagation()}
              >
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={taskPage <= 1 || taskLoading}
                  onClick={() => setTaskPage((current) => Math.max(1, current - 1))}
                >
                  上一页
                </Button>
                <Text tone="tertiary" size="xs" className="tabular-nums">
                  {taskPage} / {pageCount(taskResult?.total ?? 0, TASK_PAGE_SIZE)}
                </Text>
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={taskResult?.hasMore !== true || taskLoading}
                  onClick={() => setTaskPage((current) => current + 1)}
                >
                  下一页
                </Button>
              </div>
            )}
          </Dropdown>
          <SegmentedControl
            label="会话状态筛选"
            options={SESSION_FILTERS}
            value={filter}
            onChange={setFilter}
            className="shrink-0 [&_button]:h-8"
          />
        </div>
        </>
      }
      banner={
        error !== null && sessions.length > 0 ? (
          <Banner
            tone="danger"
            icon={<AlertCircleIcon size={14} />}
            title={error}
            action={
              <Button variant="outline" size="sm" onClick={() => void refresh(page)}>
                重试
              </Button>
            }
          />
        ) : undefined
      }
      footer={
        result !== null && result.total > PAGE_SIZE ? (
          <Pagination
            page={page}
            pageCount={pageCount(result.total, PAGE_SIZE)}
            pageSize={PAGE_SIZE}
            summary={rangeSummary(page, PAGE_SIZE, result.total)}
            compactSummary={compactRange(page, PAGE_SIZE, result.total)}
            onPageChange={setPage}
            label="自动化会话分页"
            busy={loading}
          />
        ) : undefined
      }
    >
        {loading && sessions.length === 0 ? (
          <LoadingState label="正在读取自动化会话" />
        ) : error !== null && sessions.length === 0 ? (
          <EmptyState
            icon={<AlertCircleIcon size={24} />}
            title="自动化会话读取失败"
            description={error}
            action={
              <Button variant="outline" size="sm" onClick={() => void refresh(page)}>
                重试
              </Button>
            }
          />
        ) : sessions.length === 0 ? (
          <EmptyState
            icon={<ClockIcon size={24} />}
            title={empty.title}
            description={empty.description}
          />
        ) : (
          <>
            {sessions.map((session) => (
              <SessionRow
                key={session.sessionId}
                session={session}
                onOpen={() => onOpenSession(session)}
                onOpenTask={() => onOpenTask(session.jobId)}
              />
            ))}
          </>
        )}
    </AutomationListShell>
  );
};

const SessionRow: React.FC<{
  session: CronSessionSummary;
  onOpen: () => void;
  onOpenTask: () => void;
}> = ({ session, onOpen, onOpenTask }) => {
  const title = sessionTitleOf(session);
  const jobLabel = sessionJobLabel(session);
  const result = sessionResultText(session);
  const state = sessionRunState(session);
  return (
    <div className="flex items-stretch gap-1 hairline-b border-border-hairline last:border-b-0 hover:bg-row-hover transition-colors duration-100">
      <button
        type="button"
        onClick={onOpen}
        aria-label={`进入会话 ${title}`}
        className="flex-1 min-w-0 flex items-start gap-2 px-3.5 py-3 text-left focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus"
      >
        <StateDot state={state} className="mt-1" />
        <div className="min-w-0 flex-1">
          <div className="flex items-baseline gap-2">
            <Text size="sm" strong truncate className="min-w-0 flex-1">
              {title}
            </Text>
            <Text tone="caption" size="xs" className="shrink-0 tabular-nums">
              {session.lastActivityAtMs > 0
                ? formatDateTime(session.lastActivityAtMs)
                : "未记录"}
            </Text>
          </div>
          <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 min-w-0">
            {jobLabel !== null && (
              <Text tone="tertiary" size="xs" truncate className="max-w-full">
                {jobLabel}
              </Text>
            )}
            {session.running ? (
              <Chip tone="ok">运行中</Chip>
            ) : (
              result !== null && (
                <Text
                  tone={session.lastRunSuccess === false ? "danger" : "secondary"}
                  size="xs"
                  className="shrink-0"
                >
                  {result}
                </Text>
              )
            )}
            <Text tone="secondary" size="xs" className="shrink-0 tabular-nums">
              {sessionCountText(session)}
            </Text>
            {session.subagentCount > 0 && (
              <Text tone="tertiary" size="xs" className="shrink-0 tabular-nums">
                子代理 {session.subagentCount}
              </Text>
            )}
            {session.system && <Chip>系统</Chip>}
          </div>
          {session.lastRunError != null && session.lastRunError.length > 0 && (
            <pre
              className={`mt-1 text-code whitespace-pre-wrap break-words font-mono line-clamp-2 ${
                session.lastRunSuccess === false ? "text-danger" : "text-text-secondary"
              }`}
            >
              {session.lastRunError}
            </pre>
          )}
        </div>
      </button>
      <div className="shrink-0 flex items-start py-2.5 pr-2">
        <IconButton label={`查看任务 ${session.jobName}`} onClick={onOpenTask}>
          <SettingsIcon size={14} />
        </IconButton>
      </div>
    </div>
  );
};
