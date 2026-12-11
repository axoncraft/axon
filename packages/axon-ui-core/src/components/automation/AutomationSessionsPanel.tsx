import React from "react";
import type { CronSessionFilter, CronSessionSummary, CronSessionsResult } from "../../types";
import * as ipc from "../../ipc";
import {
  AlertCircleIcon,
  ClockIcon,
  SearchIcon,
  SettingsIcon,
} from "../../icons";
import { Button, IconButton, Input, SegmentedControl } from "../ui/controls";
import { Pagination } from "../ui/pagination";
import { PanelHeader } from "../ui/PanelHeader";
import {
  Banner,
  Chip,
  EmptyState,
  LoadingState,
  Panel,
  StateDot,
  Text,
} from "../ui/surfaces";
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

const PAGE_SIZE = 20;
const POLL_MS = 5_000;
const SEARCH_DEBOUNCE_MS = 250;
const MAX_JOB_PILLS = 48;

const pageCount = (total: number, pageSize: number) =>
  Math.max(1, Math.ceil(total / pageSize));

const rangeSummary = (page: number, pageSize: number, total: number): string => {
  const start = (page - 1) * pageSize + 1;
  const end = Math.min(page * pageSize, total);
  return `第 ${start} 至 ${end} 条，共 ${total} 条`;
};

/** 快筛胶囊里的一项任务。 */
interface JobPill {
  jobId: string;
  name: string;
}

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
  const [pills, setPills] = React.useState<JobPill[]>([]);
  const serial = React.useRef(0);
  const focusedId = focusedJobId;

  React.useEffect(() => {
    const timer = window.setTimeout(() => setAppliedQuery(query.trim()), SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [query]);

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
        // 快筛胶囊只在「全部 + 无聚焦」这一档更新：进入聚焦后任务集合不变，
        // 若跟着收窄，胶囊会随点击逐个消失。
        if (focusedId === null && filter === "all") {
          setPills((current) => {
            const seen = new Map(current.map((item) => [item.jobId, item]));
            for (const session of next.sessions) {
              seen.set(session.jobId, { jobId: session.jobId, name: session.jobName });
            }
            // 任务总数有限，但不会无限增长：只保留最近出现的一批作为快筛入口。
            return [...seen.values()].slice(-MAX_JOB_PILLS);
          });
        }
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
      : (pills.find((pill) => pill.jobId === focusedId)?.name ??
        sessions[0]?.jobName ??
        "任务会话");

  return (
    <Panel clip className={`@container flex min-h-0 flex-col ${className}`}>
      <PanelHeader
        title={focusedName ?? "全部自动化会话"}
        description={
          focusedId !== null
            ? "这条任务产生的会话，点一行进入。"
            : "任务执行落在各自的会话里，点一行进入。"
        }
        action={
          focusedId !== null ? (
            <Button variant="ghost" size="sm" onClick={onClearFocus}>
              查看全部
            </Button>
          ) : result !== null ? (
            <Text tone="tertiary" size="xs" className="tabular-nums">
              共 {result.total} 条会话
            </Text>
          ) : undefined
        }
      />

      <div className="shrink-0 p-3 space-y-2.5">
        <Input
          icon={<SearchIcon size={14} />}
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder="搜索会话或任务"
          aria-label="搜索自动化会话"
          onClear={() => setQuery("")}
        />
        <SegmentedControl
          label="会话状态筛选"
          options={SESSION_FILTERS}
          value={filter}
          onChange={setFilter}
          className="max-w-full"
        />
        {pills.length > 1 && (
          <div className="-mx-0.5 flex gap-1.5 overflow-x-auto px-0.5 pb-1 scroll-visible [touch-action:pan-x_pan-y]">
            <button
              type="button"
              onClick={onClearFocus}
              aria-pressed={focusedId === null}
              className={`shrink-0 h-7 px-2.5 rounded-full hairline text-micro transition-colors duration-100 ${
                focusedId === null
                  ? "bg-active text-text-primary border-border-strong font-medium"
                  : "bg-surface text-text-secondary border-border-hairline hover:bg-hover"
              }`}
            >
              全部会话
            </button>
            {pills.map((pill) => (
              <button
                key={pill.jobId}
                type="button"
                title={pill.name}
                aria-pressed={pill.jobId === focusedId}
                onClick={() => onFocusJob(pill.jobId)}
                className={`shrink-0 h-7 px-2.5 rounded-full hairline text-micro transition-colors duration-100 max-w-[180px] truncate ${
                  pill.jobId === focusedId
                    ? "bg-active text-text-primary border-border-strong font-medium"
                    : "bg-surface text-text-secondary border-border-hairline hover:bg-hover"
                }`}
              >
                {pill.name}
              </button>
            ))}
          </div>
        )}
      </div>

      {error !== null && sessions.length > 0 && (
        <div className="shrink-0 px-3 pb-2">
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
        </div>
      )}

      <div className="min-h-0 flex-1 @[780px]:overflow-y-auto @[780px]:scroll-visible">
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
      </div>

      {result !== null && result.total > PAGE_SIZE && (
        <Pagination
          page={page}
          pageCount={pageCount(result.total, PAGE_SIZE)}
          pageSize={PAGE_SIZE}
          summary={rangeSummary(page, PAGE_SIZE, result.total)}
          onPageChange={setPage}
          label="自动化会话分页"
          busy={loading}
        />
      )}
    </Panel>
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
