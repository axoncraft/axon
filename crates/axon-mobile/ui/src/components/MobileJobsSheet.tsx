import React, { useEffect, useMemo, useState } from 'react';
import { formatDurationPadded } from '@axon/ui-core/conversation/format';
import { isActiveJob } from '@axon/ui-core/conversation/runtimeFacts';
import { jobElapsedMs, type JobRow } from '@axon/ui-core/conversation/transcript';
import { ABNORMAL_TERMINAL, jobStatusLabel } from '@axon/ui-core/components/conversation/jobRowStatus';
import { EmptyState, Panel, StateDot, Text, type StateDotState } from '@axon/ui-core/components/ui/surfaces';
import { MobileBottomSheet } from './MobileBottomSheet';

export interface MobileJobsSheetProps {
  /** 是否打开底部弹出层。 */
  open: boolean;
  /** 当前会话的后台任务行；只读展示，不发起停止。 */
  jobs: JobRow[];
  /** 当前会话标识；同一作业标识在不同会话内不复用。 */
  sessionId: string | null;
  /** 关闭回调。 */
  onClose: () => void;
}

/** 展开时保留的最近输出行数。 */
const OUTPUT_TAIL_LINES = 30;

/** 作业行在列表中的稳定键。 */
function jobKey(job: JobRow, sessionId: string | null): string {
  return `${sessionId ?? 'session'}:${job.id}`;
}

/** 作业行按启动时间倒序；缺少启动时间的行排在末尾。 */
function byStartedAtDesc(left: JobRow, right: JobRow): number {
  return (right.startedAtMs ?? 0) - (left.startedAtMs ?? 0);
}

/** 截取输出尾部，避免把长任务的完整归档一次性铺进面板。 */
function outputTail(output: string): string {
  if (output.length === 0) return '';
  const lines = output.replace(/\r\n?/g, '\n').split('\n');
  while (lines.length > 0 && lines[lines.length - 1] === '') lines.pop();
  return lines.slice(-OUTPUT_TAIL_LINES).join('\n');
}

/** 作业状态点：运行中持续转动，已结束按终态落在完成、警示或失败档。 */
function jobDotState(status: string, running: boolean): StateDotState {
  if (running) return 'ongoing';
  if (status === 'completed') return 'done';
  if (status === 'killed' || status === 'stopping') return 'warning';
  if (ABNORMAL_TERMINAL.has(status)) return 'error';
  return 'idle';
}

const JobCard: React.FC<{
  job: JobRow;
  sessionId: string | null;
  nowMs: number;
  expanded: boolean;
  onToggle: () => void;
}> = ({ job, sessionId, nowMs, expanded, onToggle }) => {
  const running = isActiveJob(job.status);
  const durationMs = running ? jobElapsedMs(job, true, nowMs, null) : job.durationMs;
  const durationText = durationMs === null ? null : formatDurationPadded(durationMs);
  const statusText = running ? '运行中' : jobStatusLabel(job.status);
  const exitText = !running && job.exitCode !== null ? `exit ${job.exitCode}` : null;
  const detailText = exitText === null ? statusText : `${statusText} · ${exitText}`;
  const tail = outputTail(job.output);

  return (
    <div data-job-id={jobKey(job, sessionId)}>
      <button
        type="button"
        aria-expanded={expanded}
        aria-label={`${job.command}，${detailText}`}
        className="w-full min-h-[52px] px-3 py-2.5 flex items-center gap-2.5 text-left transition-colors duration-100 hover:bg-hover mobile-pressable"
        onClick={onToggle}
      >
        <StateDot state={jobDotState(job.status, running)} />
        <span className="min-w-0 flex-1 truncate font-mono text-xs text-text-primary" title={job.command}>
          {job.command}
        </span>
        <span className="shrink-0 max-w-[46%] flex flex-col items-end gap-0.5 text-right">
          <span className="max-w-full truncate text-[11px] text-text-secondary">{detailText}</span>
          {durationText !== null && (
            <span className="text-[10px] tabular-nums text-text-tertiary">{durationText}</span>
          )}
        </span>
      </button>

      {expanded && (
        <div className="px-3 pb-3">
          {tail.length === 0 ? (
            <Text tone="secondary" size="micro" className="block">
              暂无输出
            </Text>
          ) : (
            <pre className="max-h-48 overflow-y-auto scroll-visible rounded-md bg-surface-sunken p-2 font-mono text-[11px] leading-5 text-text-secondary whitespace-pre-wrap break-words">
              {tail}
            </pre>
          )}
        </div>
      )}
    </div>
  );
};

const JobGroup: React.FC<{
  label: string;
  jobs: JobRow[];
  sessionId: string | null;
  nowMs: number;
  expandedId: string | null;
  onToggle: (key: string) => void;
}> = ({ label, jobs, sessionId, nowMs, expandedId, onToggle }) => (
  <section className="space-y-1.5">
    <Text tone="secondary" size="xs" className="block px-1">
      {label}
    </Text>
    <Panel className="divide-y divide-border-hairline overflow-hidden">
      {jobs.map((job) => {
        const key = jobKey(job, sessionId);
        return (
          <JobCard
            key={key}
            job={job}
            sessionId={sessionId}
            nowMs={nowMs}
            expanded={expandedId === key}
            onToggle={() => onToggle(key)}
          />
        );
      })}
    </Panel>
  </section>
);

/** 移动端当前会话后台任务清单：只读分组查看，行内可展开最近输出。 */
export const MobileJobsSheet: React.FC<MobileJobsSheetProps> = ({
  open,
  jobs,
  sessionId,
  onClose,
}) => {
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const groups = useMemo(() => {
    const running: JobRow[] = [];
    const ended: JobRow[] = [];
    for (const job of jobs) {
      (isActiveJob(job.status) ? running : ended).push(job);
    }
    running.sort(byStartedAtDesc);
    ended.sort(byStartedAtDesc);
    return { running, ended };
  }, [jobs]);
  const hasRunning = groups.running.length > 0;

  useEffect(() => {
    if (!open) setExpandedId(null);
  }, [open]);

  useEffect(() => {
    if (!open || !hasRunning) return undefined;
    setNowMs(Date.now());
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [open, hasRunning]);

  return (
    <MobileBottomSheet open={open} onClose={onClose} title="后台任务">
      {jobs.length === 0 ? (
        <EmptyState title="暂无后台任务" />
      ) : (
        <div className="space-y-4 pb-2">
          {groups.running.length > 0 && (
            <JobGroup
              label="运行中"
              jobs={groups.running}
              sessionId={sessionId}
              nowMs={nowMs}
              expandedId={expandedId}
              onToggle={(key) => setExpandedId((current) => (current === key ? null : key))}
            />
          )}
          {groups.ended.length > 0 && (
            <JobGroup
              label="已结束"
              jobs={groups.ended}
              sessionId={sessionId}
              nowMs={nowMs}
              expandedId={expandedId}
              onToggle={(key) => setExpandedId((current) => (current === key ? null : key))}
            />
          )}
        </div>
      )}
    </MobileBottomSheet>
  );
};
