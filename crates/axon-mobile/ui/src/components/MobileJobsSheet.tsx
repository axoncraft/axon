import React, { useEffect, useMemo, useState } from 'react';
import { formatDurationPadded } from '@axon/ui-core/conversation/format';
import { jobElapsedMs, type JobRow } from '@axon/ui-core/conversation/transcript';
import { jobDotState, jobRowConclusion } from '@axon/ui-core/components/conversation/jobRowStatus';
import { useJobLedger, type JobLedger } from '@axon/ui-core/components/conversation/useJobLedger';
import type { SessionJobFact } from '@axon/ui-core/types';
import { EmptyState, Panel, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import type { InspectorPlacement } from '../layout/inspectorPlacement';
import { MobileInspectorHost } from './MobileInspectorHost';

export interface MobileJobsSheetProps {
  /** 是否打开底部弹出层。 */
  open: boolean;
  /** 停靠形态。 */
  placement?: InspectorPlacement;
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

const JobCard: React.FC<{
  job: JobRow;
  sessionId: string | null;
  nowMs: number;
  expanded: boolean;
  running: boolean;
  status: string;
  live: boolean;
  fact: SessionJobFact | null;
  onToggle: () => void;
}> = ({ job, sessionId, nowMs, expanded, running, status, live, fact, onToggle }) => {
  const effectiveExitCode = fact?.exitCode ?? job.exitCode;
  const durationMs = jobElapsedMs(job, running, nowMs, fact?.elapsedMs ?? null);
  const durationText = durationMs === null ? null : formatDurationPadded(durationMs);
  const conclusion = jobRowConclusion({
    status,
    exitCode: effectiveExitCode,
    live,
    stoppedReason: null,
  });
  // 非零退出已经由 jobRowConclusion 写进状态文字，这里只补它没有承载的退出码。
  const exitText =
    !running && effectiveExitCode !== null && conclusion.text !== `exit ${effectiveExitCode}`
      ? `exit ${effectiveExitCode}`
      : null;
  const metaText = [durationText, exitText].filter((value): value is string => value !== null).join(' · ');
  const tail = outputTail(job.output);

  return (
    <div data-job-id={jobKey(job, sessionId)}>
      <button
        type="button"
        aria-expanded={expanded}
        aria-label={`${job.command}，${conclusion.text}${metaText.length > 0 ? `，${metaText}` : ''}`}
        className="w-full min-h-[52px] px-3 py-2.5 flex items-center gap-2.5 text-left transition-colors duration-100 hover:bg-hover mobile-pressable"
        onClick={onToggle}
      >
        <StateDot state={jobDotState(status, { running, stopped: false })} />
        <span className="min-w-0 flex-1 truncate font-mono text-xs text-text-primary" title={job.command}>
          {job.command}
        </span>
        <span className="shrink-0 max-w-[46%] flex flex-col items-end gap-0.5 text-right">
          <span
            className={`max-w-full truncate text-[11px] ${
              conclusion.danger ? 'text-danger' : 'text-text-secondary'
            }`}
          >
            {conclusion.text}
          </span>
          {metaText.length > 0 && (
            <span className="max-w-full truncate text-[10px] tabular-nums text-text-tertiary">{metaText}</span>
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
  ledger: JobLedger;
  onToggle: (key: string) => void;
}> = ({ label, jobs, sessionId, nowMs, expandedId, ledger, onToggle }) => (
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
            running={ledger.running(job)}
            status={ledger.statusOf(job)}
            live={ledger.isLive(job)}
            fact={ledger.factOf(job)}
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
  placement = 'sheet',
  jobs,
  sessionId,
  onClose,
}) => {
  // 面板打开才做后端对账：关闭时停掉轮询，不给会话挂常驻请求。
  const ledger = useJobLedger({ jobs, sessionId, enabled: open });
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const groups = useMemo(() => {
    const running: JobRow[] = [];
    const ended: JobRow[] = [];
    for (const job of ledger.ordered) {
      (ledger.running(job) ? running : ended).push(job);
    }
    running.sort(byStartedAtDesc);
    ended.sort(byStartedAtDesc);
    return { running, ended };
  }, [ledger.ordered, ledger.running]);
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
    <MobileInspectorHost open={open} placement={placement} onClose={onClose} title="后台任务">
      {ledger.ordered.length === 0 ? (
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
              ledger={ledger}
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
              ledger={ledger}
              onToggle={(key) => setExpandedId((current) => (current === key ? null : key))}
            />
          )}
        </div>
      )}
    </MobileInspectorHost>
  );
};
