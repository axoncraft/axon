import React from 'react';
import * as ipc from '../../ipc';
import type { JobRow } from '../../conversation/transcript';
import type { SessionJobFact } from '../../types';
import { isActiveJob, JOB_ROSTER_REFRESH_MS } from '../../conversation/runtimeFacts';
import { settlementAskOf } from '../../conversation/jobRoster';

/*
 * 后台作业台账。
 *
 * 转录里的作业状态只是启动快照，作业收口后那一行不会自己更新。桌面端与移动端
 * 必须共用同一条对账链：活作业名册回答「谁还在跑」，带 ids 的收口查询回答
 * 「已经跑完的作业多久、怎么结束」，两者都按**行标识**落账，进程代际变化时整批作废。
 */

export interface JobLedgerInput {
  /** 当前会话的作业台账行。 */
  jobs: readonly JobRow[];
  /** 当前会话标识；换会话时清空上一条车道的名册与收口事实。 */
  sessionId: string | null;
  /**
   * 是否开启后端对账。
   *
   * 对账是定期请求（名册 + 收口事实），只在真正展示作业列表时才有意义：
   * 面板关闭、下拉收起时置 false，避免后台空转打接口。关闭期间只读启动快照。
   */
  enabled?: boolean;
}

export interface JobLedger {
  /** 台账行，保持会话投影给出的顺序。 */
  ordered: readonly JobRow[];
  /** 这一行此刻的真实状态：收口事实优先，未取到事实时沿用启动快照。 */
  statusOf: (job: JobRow) => string;
  /** 这一行的收口事实；没有作业标识或还没取到时为空。 */
  factOf: (job: JobRow) => SessionJobFact | null;
  /** 这一行是否仍是后端持有的活作业。 */
  isLive: (job: JobRow) => boolean;
  /** 这一行是否确实在跑：后端仍持有、状态为进行中，且不是被重用的旧行。 */
  running: (job: JobRow) => boolean;
  /** 确实在跑的台账行，按原台账顺序排列。 */
  active: readonly JobRow[];
  /** 后端此刻真正持有的作业标识；`null` 表示还没对过账。 */
  liveJobIds: ReadonlySet<string> | null;
}

export function useJobLedger({ jobs, sessionId, enabled = true }: JobLedgerInput): JobLedger {
  /**
   * 后端此刻真正持有的作业标识。
   *
   * `null` 表示还没对过账（例如刚打开面板）：此时不把任何行判成失效，
   * 免得网络慢一拍就把正在跑的作业显示成已结束。
   */
  const [liveJobIds, setLiveJobIds] = React.useState<Set<string> | null>(null);
  /** 后端给出的收口事实：真实耗时、终态与退出码，按**行**标识索引。 */
  const [settledFacts, setSettledFacts] = React.useState<Record<string, SessionJobFact>>({});
  /** 已经问过收口事实的作业标识：同一条作业的终态不会再变，只问一次。 */
  const askedSettledRef = React.useRef<Set<string>>(new Set());
  /** 上一次对账看到的后端进程代际：代际一变，作业标识会从 1 重新计数。 */
  const epochRef = React.useRef('');
  /** 作业行的最新快照：对账回调里要按当前台账点名，不能读挂载时那一份。 */
  const jobsRef = React.useRef<readonly JobRow[]>(jobs);

  React.useEffect(() => {
    jobsRef.current = jobs;
  }, [jobs]);

  // 换车道即清空收口事实与活名册：上一条车道的作业结局与在跑集合都与这一条无关。
  // 名册回到「还没对过账」的 null，`isLive` 据此不把任何行判成失效，免得新车道里
  // 快照还写着 running 的历史行在名册回来之前先闪一下「已结束」。
  React.useEffect(() => {
    askedSettledRef.current = new Set();
    setSettledFacts({});
    setLiveJobIds(null);
  }, [sessionId]);

  // 作业行的对账：transcript 投影是历史事实，进程重启后旧行不会自己消失，
  // 因此定期向后端要一次活作业名册，不在这份名册里的行不再算「运行中」。
  React.useEffect(() => {
    if (!enabled || sessionId === null || jobs.length === 0) {
      setLiveJobIds(null);
      return undefined;
    }
    let cancelled = false;
    const refresh = () => {
      void ipc
        .conversationSessionJobs(sessionId)
        .then((roster) => {
          if (cancelled) return;
          /*
           * 后端进程代际一变，作业标识就从 1 重新计数：上一代的收口事实与「已经问过」
           * 记录必须一起作废，否则新一代同名作业的收口事实会被永久挡掉。
           */
          if (roster.epoch.length > 0 && roster.epoch !== epochRef.current) {
            epochRef.current = roster.epoch;
            askedSettledRef.current = new Set();
            setSettledFacts({});
          }
          const live = new Set(roster.jobIds);
          setLiveJobIds(live);
          /*
           * 名册已不再持有、又没有实测耗时的行：顺带问一次它们的收口事实。
           * 启动回执测的是那条调用本身（常见 0 秒），拿它当作业耗时就是造假；
           * 真实耗时只在后端事件日志里，界面因此点名要一次，取到即不再问。
           * 该点哪些交给 `settlementAskOf`：它同时管住「还在跑的别问」「问过的别问」
           * 与「标识重用只认最后一行」。
           */
          const ask = settlementAskOf({
            jobs: jobsRef.current,
            live,
            asked: askedSettledRef.current,
          });
          if (ask.ids.length === 0) return;
          for (const id of ask.ids) askedSettledRef.current.add(id);
          void ipc
            .conversationSessionJobs(sessionId, ask.ids)
            .then((detail) => {
              if (cancelled) return;
              const facts = detail.settled ?? [];
              if (facts.length === 0) return;
              const byJobId = new Map(facts.map((fact) => [fact.jobId, fact]));
              /*
               * 事实按**行**落账，不按作业标识：标识在进程重启后从 1 重计，
               * 按标识落账会让新一代作业读到上一代的结局。
               */
              setSettledFacts((current) => {
                let next: Record<string, SessionJobFact> | null = null;
                for (const row of ask.rows) {
                  const fact = row.jobId === null ? undefined : byJobId.get(row.jobId);
                  if (fact === undefined) continue;
                  next ??= { ...current };
                  next[row.id] = fact;
                }
                return next ?? current;
              });
            })
            .catch(() => {
              /*
               * 取不到收口事实就按「没有事实」呈现：不画耗时，也不臆造一个。
               * 不在下一拍重试：一行耗时属于可缺的读数，为它每十秒重发一次请求，
               * 代价远大于收益；重新进入会话时会再问一次。
               */
            });
        })
        .catch(() => {
          // 对账失败保持上一次结论：宁可短暂显示旧状态，也不要误判成已结束。
        });
    };
    refresh();
    const timer = window.setInterval(refresh, JOB_ROSTER_REFRESH_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [enabled, sessionId, jobs.length]);

  /**
   * 同一个作业标识可能对应多行：作业 ID 在进程内单调，但**重启后会从 1 重新计数**，
   * 于是「上一代的死作业」和「这一代的活作业」可以撞同一个 ID。
   * 按出现顺序只认最后一行，旧行一律按失效处理，停止键因此永远指向活的那个。
   */
  const lastRowByJobId = React.useMemo(() => {
    const last = new Map<string, string>();
    for (const job of jobs) {
      if (job.jobId !== null) last.set(job.jobId, job.id);
    }
    return last;
  }, [jobs]);

  /** 这一行是否仍是后端持有的活作业。 */
  const isLive = React.useCallback(
    (job: JobRow): boolean => {
      if (job.jobId === null) return false;
      if (lastRowByJobId.get(job.jobId) !== job.id) return false;
      if (liveJobIds === null) return true;
      return liveJobIds.has(job.jobId);
    },
    [lastRowByJobId, liveJobIds],
  );

  /** 这一行的收口事实；没有作业标识或还没取到时为空。 */
  const factOf = React.useCallback(
    (job: JobRow): SessionJobFact | null => settledFacts[job.id] ?? null,
    [settledFacts],
  );

  /** 收口事实给出的终态优先于启动快照，且在跑的行不被上一代事实覆盖。 */
  const statusOf = React.useCallback(
    (job: JobRow): string => {
      const fact = factOf(job);
      if (fact === null || fact.status === null || fact.status === undefined || fact.status.length === 0) {
        return job.status;
      }
      if (isLive(job) && isActiveJob(job.status)) return job.status;
      return fact.status;
    },
    [factOf, isLive],
  );

  /** 确实在跑的行：后端仍持有，且当前状态属于进行中。 */
  const running = React.useCallback(
    (job: JobRow): boolean => isLive(job) && isActiveJob(statusOf(job)),
    [isLive, statusOf],
  );

  const active = React.useMemo(() => jobs.filter((job) => running(job)), [jobs, running]);

  return {
    ordered: jobs,
    statusOf,
    factOf,
    isLive,
    running,
    active,
    liveJobIds,
  };
}
