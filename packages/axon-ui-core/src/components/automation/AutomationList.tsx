import React from "react";
import type { CronJob } from "../../types";
import {
  AlertCircleIcon,
  ChevronRightIcon,
  ClockIcon,
  PlusIcon,
  SearchIcon,
} from "../../icons";
import { Button, IconButton, Input, SegmentedControl } from "../ui/controls";
import {
  Chip,
  EmptyState,
  Hairline,
  ListRow,
  LoadingState,
  Panel,
  StateDot,
  Text,
} from "../ui/surfaces";
import { Pagination } from "../ui/pagination";
import { scheduleText } from "./schedule";
import { taskSessionHint } from "./sessionList";
import { jobState } from "./status";
import {
  JOB_FILTERS,
  jobEmptyState,
  jobMomentText,
  type JobFilter,
} from "./listFilters";

export type { JobFilter } from "./listFilters";

const pageCount = (total: number, pageSize: number) =>
  Math.max(1, Math.ceil(total / pageSize));

const rangeSummary = (page: number, pageSize: number, total: number): string => {
  const start = (page - 1) * pageSize + 1;
  const end = Math.min(page * pageSize, total);
  return `第 ${start} 至 ${end} 条，共 ${total} 条`;
};

export interface AutomationListProps {
  jobs: CronJob[];
  selectedId: string | null;
  /** 右侧当前展示的是「全部会话」：列表顶部锚点据此高亮。 */
  sessionsActive: boolean;
  query: string;
  filter: JobFilter;
  page: number;
  total: number;
  pageSize: number;
  busy: boolean;
  /** 首屏还在读第一页：不要先画一次「还没有任务」的假空态。 */
  loading: boolean;
  /**
   * 读取失败的原因。
   *
   * 列表里一条数据都没有时必须由它接管：读取失败还说「还没有自动化任务」并递上
   * 「新建任务」，等于让人对着一次失败的读取去建一条本已存在的任务。
   */
  loadError?: string | null;
  /** 重新读取当前页；只在读取失败的空列表上用得到。 */
  onRetry: () => void;
  /** 列表里同时存在系统任务与用户任务时，才逐行标注「系统」。 */
  showSystemChip: boolean;
  className?: string;
  /** 点击「全部会话」锚点。 */
  onShowSessions: () => void;
  onQueryChange: (value: string) => void;
  onFilterChange: (value: JobFilter) => void;
  onSelect: (jobId: string) => void;
  onCreate: () => void;
  /** 切到「全部」：暂停或已结束页签为空时，给一条看全量的出口。 */
  onShowAll: () => void;
  onPageChange: (page: number) => void;
  /** 从任务行直接进入它的会话；不给时不渲染行尾入口。 */
  onOpenSession?: (job: CronJob) => void;
}

/**
 * 紧凑任务列表：搜索、状态筛选与分页固定在卡片首尾，只有行区域在列内滚动。
 *
 * 行内只保留「名称、状态点、下次时刻、计划与一句会话读数」：自动化页的主视角
 * 是右侧会话列表，任务在这里是索引而不是内容；提示词、Skills 与执行历史都在
 * 详情里按需展开。
 */
export const AutomationList: React.FC<AutomationListProps> = ({
  jobs,
  selectedId,
  sessionsActive,
  query,
  filter,
  page,
  total,
  pageSize,
  busy,
  loading,
  loadError = null,
  onRetry,
  showSystemChip,
  className = "",
  onShowSessions,
  onQueryChange,
  onFilterChange,
  onSelect,
  onCreate,
  onShowAll,
  onPageChange,
  onOpenSession,
}) => {
  const searching = query.trim().length > 0;
  const empty = jobEmptyState(filter, searching);
  return (
    <Panel clip className={`flex min-h-0 flex-col ${className}`}>
      <div className="shrink-0 p-4 space-y-2.5">
        <Input
          icon={<SearchIcon size={14} />}
          value={query}
          onChange={(event) => onQueryChange(event.target.value)}
          placeholder="搜索任务"
          aria-label="搜索任务"
          onClear={() => onQueryChange("")}
        />
        <SegmentedControl
          label="任务状态筛选"
          options={JOB_FILTERS}
          value={filter}
          onChange={onFilterChange}
        />
      </div>
      <Hairline />
      <div className="min-h-0 flex-1 @[780px]:overflow-y-auto @[780px]:scroll-visible">
        {loading && jobs.length === 0 ? (
          <LoadingState label="正在读取任务" />
        ) : loadError !== null && jobs.length === 0 ? (
          <EmptyState
            icon={<AlertCircleIcon size={24} />}
            title="自动化任务读取失败"
            description={loadError}
            action={
              <Button variant="outline" size="sm" onClick={onRetry}>
                重试
              </Button>
            }
          />
        ) : jobs.length === 0 ? (
          <EmptyState
            icon={searching ? <SearchIcon size={24} /> : <ClockIcon size={24} />}
            title={empty.title}
            description={empty.description}
            action={
              empty.action === "create" ? (
                <Button variant="primary" size="sm" onClick={onCreate}>
                  <PlusIcon size={14} />
                  新建任务
                </Button>
              ) : empty.action === "showAll" ? (
                <Button variant="outline" size="sm" onClick={onShowAll}>
                  查看全部任务
                </Button>
              ) : (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => onQueryChange("")}
                >
                  清除搜索
                </Button>
              )
            }
          />
        ) : (
          <>
            <ListRow selected={sessionsActive} onClick={onShowSessions}>
              <ClockIcon size={14} className="shrink-0 text-text-tertiary" />
              <div className="min-w-0 flex-1">
                <Text size="sm" strong truncate>
                  全部会话
                </Text>
                <Text tone="secondary" size="xs" className="mt-0.5 block">
                  按最近活动查看每条任务的会话
                </Text>
              </div>
            </ListRow>
            {jobs.map((job) => {
              const running = job.running === true;
              const hint = taskSessionHint(job);
              const canOpen = job.sessionId != null && job.workspaceId != null;
              return (
                <ListRow
                  key={job.jobId}
                  selected={job.jobId === selectedId}
                  onClick={() => onSelect(job.jobId)}
                >
                  <StateDot state={jobState(job)} />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-baseline gap-2">
                      <Text size="sm" strong truncate className="min-w-0 flex-1">
                        {job.name}
                      </Text>
                      <Text
                        tone="caption"
                        size="xs"
                        className="shrink-0 tabular-nums"
                      >
                        {jobMomentText(job)}
                      </Text>
                    </div>
                    <div className="mt-0.5 flex items-center gap-1.5 min-w-0">
                      {running && <Chip tone="ok">运行中</Chip>}
                      <Text tone="secondary" size="xs" truncate className="min-w-0">
                        {scheduleText(job.schedule)}
                      </Text>
                      {hint !== null && (
                        <Text tone="tertiary" size="xs" className="shrink-0">
                          {hint}
                        </Text>
                      )}
                      {showSystemChip && job.system === true && (
                        <Chip className="ml-auto">系统</Chip>
                      )}
                    </div>
                  </div>
                  {onOpenSession !== undefined && canOpen && (
                    <IconButton
                      label={`进入会话 ${job.name}`}
                      onClick={(event) => {
                        event.stopPropagation();
                        onOpenSession(job);
                      }}
                    >
                      <ChevronRightIcon size={12} />
                    </IconButton>
                  )}
                </ListRow>
              );
            })}
          </>
        )}
      </div>
      {total > pageSize && (
        <Pagination
          page={page}
          pageCount={pageCount(total, pageSize)}
          pageSize={pageSize}
          busy={busy}
          summary={rangeSummary(page, pageSize, total)}
          onPageChange={onPageChange}
          label="任务分页"
        />
      )}
    </Panel>
  );
};
