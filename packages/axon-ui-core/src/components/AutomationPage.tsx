import React from "react";
import * as ipc from "../ipc";
import type {
  CronConfigResult,
  CronHistoryResult,
  CronJob,
  CronSessionSummary,
  CronSessionTarget,
} from "../types";
import {
  AlertCircleIcon,
  CloseIcon,
  PlusIcon,
  RefreshIcon,
  SettingsIcon,
  TrashIcon,
} from "../icons";
import { Button, IconButton, SegmentedControl } from "./ui/controls";
import { Dialog } from "./ui/overlays";
import { PageShell } from "./ui/shell";
import {
  Banner,
  EmptyState,
  LoadingState,
  Panel,
  Text,
} from "./ui/surfaces";
import { AutomationDetail } from "./automation/AutomationDetail";
import {
  EMPTY_FORM,
  formFromJob,
  requestFromForm,
  wakeError,
  type FormState,
} from "./automation/jobForm";
import { AutomationList, type JobFilter } from "./automation/AutomationList";
import { AutomationSessionsPanel } from "./automation/AutomationSessionsPanel";
import { AutomationConfigDialog } from "./automation/AutomationConfigDialog";
import { jobTargetOf, sessionTargetOf } from "./automation/sessionList";
import {
  DEFAULT_JOB_FILTER,
  jobFilterStatus,
} from "./automation/listFilters";
import {
  emptySchedule,
  encodeSchedule,
  parseSchedule,
  scheduleError,
  type ScheduleForm,
} from "./automation/schedule";

const PAGE_SIZE = 20;
const RUN_POLL_MS = 2_000;

/**
 * 内容区高度：视口减去 PageShell 的顶栏 36px、上下内边距 40px、
 * 一行说明 16px 及其下外边距 16px，向上取整留 4px 余量（7rem）。
 * 高度必须在这里给定：只有容器高度确定，左列与右列才能各自成为独立滚动区，
 * 页面本身也就不会出现第二层滚动。
 */
/** 内容区直接吃满舞台余下高度：页壳已经给了确定高度，不再自己算 100vh。 */
const CONTENT_HEIGHT = "h-full";

const pageCount = (total: number, size: number) =>
  Math.max(1, Math.ceil(total / size));

export interface AutomationPageProps {
  onOpenSession: (job: CronJob) => void;
  /** 进入一条自动化会话；给出时优先于 onOpenSession。 */
  onOpenSessionTarget?: (target: CronSessionTarget) => void;
  /** 详情页展开状态变更回调（供移动端接入系统返回栈）。 */
  onDetailOpenChange?: (open: boolean) => void;
  /** 外部递增此令牌可请求关闭当前详情页。 */
  closeDetailTrigger?: number;
  /** 移动端布局：顶栏已承载刷新与返回，页内不再重复刷新键。 */
  mobile?: boolean;
}

export const AutomationPage: React.FC<AutomationPageProps> = ({
  onOpenSession,
  onOpenSessionTarget,
  onDetailOpenChange,
  closeDetailTrigger = 0,
  mobile = false,
}) => {
  const [jobs, setJobs] = React.useState<CronJob[]>([]);
  const [jobPage, setJobPage] = React.useState(1);
  const [jobTotal, setJobTotal] = React.useState(0);
  /**
   * 右侧视图：会话列表（可聚焦某条任务）或任务详情。
   *
   * 任务详情不再依赖左侧当前页：从会话列表点进来时那条任务可能被搜索或页签
   * 过滤在外，因此按标识单独读取一次快照再渲染。
   */
  const [rightPane, setRightPane] = React.useState<
    { kind: "sessions"; jobId: string | null } | { kind: "task"; jobId: string | null }
  >({ kind: "sessions", jobId: null });
  const [detailJob, setDetailJob] = React.useState<CronJob | null>(null);
  const [detailLoading, setDetailLoading] = React.useState(false);
  const [detailError, setDetailError] = React.useState<string | null>(null);
  /** 详情快照的版本号：页面动作成功后递增，触发一次按标识的重新读取。 */
  const [detailVersion, setDetailVersion] = React.useState(0);
  /** 窄屏双段：会话列表 / 任务管理。 */
  const [mobileTab, setMobileTab] = React.useState<"sessions" | "tasks">("sessions");
  const [history, setHistory] = React.useState<CronHistoryResult | null>(null);
  const [historyPage, setHistoryPage] = React.useState(1);
  const [historyLoading, setHistoryLoading] = React.useState(false);
  const [historyError, setHistoryError] = React.useState<string | null>(null);
  const [query, setQuery] = React.useState("");
  const [filter, setFilter] = React.useState<JobFilter>(DEFAULT_JOB_FILTER);
  const [form, setForm] = React.useState<FormState>(EMPTY_FORM);
  const [scheduleForm, setScheduleForm] =
    React.useState<ScheduleForm>(emptySchedule());
  const [editing, setEditing] = React.useState(false);
  const [config, setConfig] = React.useState<CronConfigResult | null>(null);
  const [configLoading, setConfigLoading] = React.useState(false);
  const [configError, setConfigError] = React.useState<string | null>(null);
  const [showConfig, setShowConfig] = React.useState(false);
  const [showHistory, setShowHistory] = React.useState(false);
  const [confirmDelete, setConfirmDelete] = React.useState(false);
  const [busy, setBusy] = React.useState(false);
  const [loaded, setLoaded] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const serial = React.useRef(0);
  const historySerial = React.useRef(0);
  const paneJobId = rightPane.jobId;
  const selected =
    rightPane.kind === "task" && paneJobId !== null
      ? (detailJob?.jobId === paneJobId
          ? detailJob
          : (jobs.find((job) => job.jobId === paneJobId) ?? null))
      : null;
  const refresh = React.useCallback(
    async (page = jobPage) => {
      const request = ++serial.current;
      try {
        const result = await ipc.cronList(
          page,
          PAGE_SIZE,
          jobFilterStatus(filter),
          query.trim(),
        );
        if (request !== serial.current) return;
        setJobs(result.jobs);
        setJobPage(
          result.total > 0
            ? Math.min(result.page, pageCount(result.total, PAGE_SIZE))
            : 1,
        );
        setJobTotal(result.total);
        setError(null);
      } catch (failure) {
        if (request === serial.current)
          setError(
            failure instanceof Error ? failure.message : "读取自动化任务失败",
          );
      } finally {
        if (request === serial.current) setLoaded(true);
      }
    },
    [filter, jobPage, query],
  );
  React.useEffect(() => {
    setJobPage(1);
  }, [filter, query]);
  React.useEffect(() => {
    void refresh(jobPage);
  }, [refresh, jobPage]);

  /** 轮询只静默刷新历史，不把已经展开的列表打回读取中。 */
  const refreshHistorySilently = React.useCallback(
    (jobId: string, page: number) => {
      const request = ++historySerial.current;
      void ipc
        .cronHistory(jobId, page, PAGE_SIZE)
        .then((result) => {
          if (request !== historySerial.current) return;
          setHistory(result);
          setHistoryError(null);
        })
        .catch((failure) => {
          if (request === historySerial.current)
            setHistoryError(
              failure instanceof Error ? failure.message : "读取执行历史失败",
            );
        });
    },
    [],
  );

  const hasRunningJob = jobs.some((job) => job.running === true);
  React.useEffect(() => {
    if (!hasRunningJob) return;
    const timer = window.setInterval(() => {
      void refresh(jobPage);
      if (paneJobId !== null && showHistory) {
        refreshHistorySilently(paneJobId, historyPage);
      }
    }, RUN_POLL_MS);
    return () => window.clearInterval(timer);
  }, [
    hasRunningJob,
    refresh,
    jobPage,
    paneJobId,
    showHistory,
    historyPage,
    refreshHistorySilently,
  ]);

  const selectedJobKey = selected?.jobId ?? null;
  React.useEffect(() => {
    ++historySerial.current;
    setHistoryLoading(false);
    setHistoryError(null);
    if (!selected) return;
    setForm(formFromJob(selected));
    setScheduleForm(parseSchedule(selected.schedule));
    setEditing(false);
    setShowHistory(false);
    setHistory(null);
  }, [selectedJobKey]);

  /**
   * 任务详情按标识读一次快照，不跟随列表轮询重复请求。
   *
   * 打开详情的那条任务可能被搜索或页签过滤在列表之外，所以不能只依赖
   * `jobs`；反过来，把 `jobs` 放进依赖会让每次 5 秒轮询都重发一次详情请求。
   * 页面动作成功后递增 `detailVersion`，才重新读一次。
   */
  React.useEffect(() => {
    if (rightPane.kind !== "task" || rightPane.jobId === null) {
      setDetailJob(null);
      setDetailLoading(false);
      setDetailError(null);
      return undefined;
    }
    let cancelled = false;
    setDetailLoading(true);
    setDetailError(null);
    void ipc
      .cronGet(rightPane.jobId)
      .then((job) => {
        if (!cancelled) setDetailJob(job);
      })
      .catch((failure) => {
        if (!cancelled)
          setDetailError(
            failure instanceof Error ? failure.message : "读取任务详情失败",
          );
      })
      .finally(() => {
        if (!cancelled) setDetailLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [rightPane.kind, rightPane.jobId, detailVersion]);

  const mutate = async (
    action: () => Promise<unknown>,
    success?: () => void,
  ) => {
    setBusy(true);
    setError(null);
    try {
      await action();
      success?.();
      await refresh(jobPage);
      // 动作可能改了任务的调度或内容：让详情快照跟上，列表轮询不负责详情。
      if (rightPane.kind === "task" && rightPane.jobId !== null) {
        setDetailVersion((current) => current + 1);
      }
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : "操作失败");
    } finally {
      setBusy(false);
    }
  };

  const create = () => {
    // 新建的任务一定在「进行中」：在已暂停或已结束页签里点新建时先回到这一档，
    // 否则保存成功后刷新仍是原页签，刚建好的任务不会出现在列表里。
    setFilter(DEFAULT_JOB_FILTER);
    setQuery("");
    setRightPane({ kind: "task", jobId: null });
    setMobileTab("tasks");
    setForm(EMPTY_FORM);
    setScheduleForm(emptySchedule());
    setEditing(true);
    setHistory(null);
    setShowHistory(false);
  };

  const save = () =>
    void mutate(
      async () => {
        const validation = scheduleError(scheduleForm);
        if (validation) throw new Error(validation);
        const wakeValidation = wakeError(form.wake);
        if (wakeValidation) throw new Error(wakeValidation);
        const next = { ...form, schedule: encodeSchedule(scheduleForm) };
        if (selected === null) return ipc.cronCreate(requestFromForm(next));
        const updated = await ipc.cronUpdate(selected.jobId, {
          ...requestFromForm(next),
          replaceWake: true,
          replaceWorkdir: true,
          replaceScript: true,
        });
        // 网关的更新只写计划，不把已收口的任务放回调度队列：
        // 已完成的任务被重新编辑，说明它要重新存在，这里补一次恢复。
        if (selected.status === "completed") {
          await ipc.cronResume(selected.jobId);
        }
        return updated;
      },
      () => {
        setEditing(false);
        // 新建保存后回到会话列表：此时右栏没有任何已选任务，停在详情会是一块空面板。
        if (selected === null) backToSessions();
      },
    );

  const loadHistory = (page = 1) => {
    if (!selected) return;
    setShowHistory(true);
    setHistoryPage(page);
    setHistoryLoading(true);
    setHistoryError(null);
    const request = ++historySerial.current;
    void ipc
      .cronHistory(selected.jobId, page, PAGE_SIZE)
      .then((result) => {
        if (request !== historySerial.current) return;
        setHistory(result);
      })
      .catch((failure) => {
        if (request !== historySerial.current) return;
        setHistoryError(
          failure instanceof Error ? failure.message : "读取执行历史失败",
        );
      })
      .finally(() => {
        if (request === historySerial.current) setHistoryLoading(false);
      });
  };

  const loadConfig = () => {
    setShowConfig(true);
    setConfigLoading(true);
    setConfigError(null);
    void ipc
      .cronConfig()
      .then(setConfig)
      .catch((failure) =>
        setConfigError(
          failure instanceof Error ? failure.message : "读取配置失败",
        ),
      )
      .finally(() => setConfigLoading(false));
  };

  const splitView = rightPane.kind === "task" || editing;

  React.useEffect(() => {
    onDetailOpenChange?.(splitView);
  }, [splitView, onDetailOpenChange]);

  /** 收起详情并回到会话列表；历史读取一并作废，避免旧响应落进新视图。 */
  const backToSessions = React.useCallback(() => {
    setRightPane({ kind: "sessions", jobId: null });
    setEditing(false);
    setShowHistory(false);
    setHistory(null);
    setHistoryError(null);
    setHistoryLoading(false);
    ++historySerial.current;
  }, []);

  /** 打开任务详情：右侧切详情；窄屏同时切到任务页签。 */
  const openTask = React.useCallback((jobId: string | null) => {
    setRightPane({ kind: "task", jobId });
    setMobileTab("tasks");
    setShowConfig(false);
  }, []);

  /** 会话列表内聚焦某条任务；窄屏停在会话页签。 */
  const focusJobSessions = React.useCallback((jobId: string) => {
    setRightPane({ kind: "sessions", jobId });
    setMobileTab("sessions");
  }, []);

  /** 点会话行进入会话：优先新签名，老调用方在任务同页时退回旧签名。 */
  const openSession = (session: CronSessionSummary) => {
    const target = sessionTargetOf(session);
    if (target !== null && onOpenSessionTarget !== undefined) {
      onOpenSessionTarget(target);
      return;
    }
    const job = jobs.find((item) => item.jobId === session.jobId);
    if (job !== undefined) onOpenSession(job);
  };

  /** 展开或收起执行历史：展开才读一次，收起只切视图。 */
  const toggleHistory = () => {
    if (showHistory) {
      setShowHistory(false);
      return;
    }
    loadHistory(1);
  };

  const closeDetailRef = React.useRef(closeDetailTrigger);
  React.useEffect(() => {
    if (closeDetailTrigger === closeDetailRef.current) return;
    closeDetailRef.current = closeDetailTrigger;
    // 与页面内关闭走同一条收口：历史读取一并作废，避免旧响应落进新视图。
    backToSessions();
  }, [backToSessions, closeDetailTrigger]);

  const showSystemChip =
    jobs.some((job) => job.system === true) &&
    jobs.some((job) => job.system !== true);
  /** 详情快照尚未到达：右栏先给加载态，避免闪一帧空面板。 */
  const detailMissing =
    rightPane.kind === "task" && rightPane.jobId !== null && selected === null;
  /** 窄屏任务页签且未打开详情时才展示任务列；宽屏由容器查询恒显示。 */
  const taskColumnVisible = mobileTab === "tasks" && !splitView;
  /** 窄屏下两列互斥：详情归任务页签，会话列表归会话页签。 */
  const rightColumnVisible = splitView
    ? mobileTab === "tasks"
    : mobileTab === "sessions";
  return (
    <>
      <PageShell
        title="自动化任务"
        description={
          splitView
            ? "查看任务的调度、会话与执行历史。"
            : mobile
              ? "任务产生的会话都在这里，点一行进入。"
              : "按计划运行的任务。右侧是任务产生的会话，点一行进入。"
        }
        actions={
          <>
            {!mobile && (
              <IconButton
                label="刷新任务"
                onClick={() => void refresh()}
                disabled={busy}
              >
                <RefreshIcon size={14} />
              </IconButton>
            )}
            <Button variant="outline" size="sm" onClick={loadConfig}>
              <SettingsIcon size={14} />
              配置详情
            </Button>
            <Button variant="primary" size="sm" disabled={busy} onClick={create}>
              <PlusIcon size={14} />
              新建任务
            </Button>
          </>
        }
        fill
      >
        <div className={`flex min-h-0 flex-col gap-3 ${CONTENT_HEIGHT}`}>
          {/*
            列表为空时的读取失败交给列表自己呈现（错误态 + 重试）：
            同一个原因在两处各说一遍，只会让人以为界面上有两个问题。
            列表里还有数据时（动作失败、翻页失败）才挂这条页面级回执。
          */}
          {error !== null && jobs.length > 0 && (
            <div className="shrink-0">
              <Banner
                tone="danger"
                icon={<AlertCircleIcon size={14} />}
                title={error}
              />
            </div>
          )}
          <div className="shrink-0 @[780px]:hidden">
            <SegmentedControl
              label="自动化视图"
              options={[
                { value: "sessions", label: "会话列表" },
                { value: "tasks", label: "任务管理" },
              ]}
              value={mobileTab}
              onChange={(next) => {
                setMobileTab(next);
                if (next === "sessions") backToSessions();
              }}
              className="w-full"
            />
          </div>
          <div className="flex min-h-0 flex-1 flex-col gap-3 @[780px]:flex-row @[780px]:items-stretch @[780px]:gap-4">
            <AutomationList
              jobs={jobs}
              selectedId={rightPane.kind === "task" ? rightPane.jobId : null}
              sessionsActive={rightPane.kind === "sessions" && rightPane.jobId === null}
              query={query}
              filter={filter}
              page={jobPage}
              total={jobTotal}
              pageSize={PAGE_SIZE}
              busy={busy}
              loading={!loaded}
              loadError={error}
              onRetry={() => void refresh()}
              showSystemChip={showSystemChip}
              className={`${taskColumnVisible ? "flex" : "hidden"} @[780px]:flex @[780px]:w-[300px] @[780px]:shrink-0`}
              onQueryChange={setQuery}
              onFilterChange={setFilter}
              onSelect={(jobId) => openTask(jobId)}
              onCreate={create}
              onShowSessions={() => {
                backToSessions();
                setMobileTab("sessions");
              }}
              onShowAll={() => {
                setQuery("");
                setFilter("all");
              }}
              onPageChange={(page) => void refresh(page)}
              onOpenSession={(job) => {
                if (onOpenSessionTarget !== undefined) {
                  const target = jobTargetOf(job);
                  if (target !== null) {
                    onOpenSessionTarget(target);
                    return;
                  }
                }
                onOpenSession(job);
              }}
            />
            <div
              className={`${rightColumnVisible ? "flex" : "hidden"} min-h-0 min-w-0 flex-1 flex-col @[780px]:flex`}
            >
              {splitView ? (
                detailMissing && detailError !== null ? (
                  <Panel clip className="flex min-h-0 flex-1 flex-col">
                    <EmptyState
                      icon={<AlertCircleIcon size={24} />}
                      title="任务详情读取失败"
                      description={detailError}
                      action={
                        <Button variant="outline" size="sm" onClick={backToSessions}>
                          返回会话列表
                        </Button>
                      }
                    />
                  </Panel>
                ) : detailMissing || detailLoading ? (
                  <Panel clip className="flex min-h-0 flex-1 flex-col">
                    <LoadingState label="正在读取任务详情" />
                  </Panel>
                ) : (
                  <AutomationDetail
                    selected={selected}
                    editing={editing}
                    form={form}
                    scheduleForm={scheduleForm}
                    history={history}
                    historyLoading={historyLoading}
                    historyError={historyError}
                    historyPage={historyPage}
                    pageSize={PAGE_SIZE}
                    showHistory={showHistory}
                    busy={busy}
                    className="flex-1 min-w-0 @[780px]:min-w-[380px]"
                    onFormChange={setForm}
                    onScheduleChange={setScheduleForm}
                    onEdit={() => {
                      if (selected) {
                        setForm(formFromJob(selected));
                        setScheduleForm(parseSchedule(selected.schedule));
                      }
                      setEditing(true);
                    }}
                    onCancel={() => {
                      setEditing(false);
                      if (selected === null) {
                        backToSessions();
                      } else {
                        setForm(formFromJob(selected));
                        setScheduleForm(parseSchedule(selected.schedule));
                      }
                    }}
                    onClose={backToSessions}
                    onSave={save}
                    onPause={() =>
                      selected && void mutate(() => ipc.cronPause(selected.jobId))
                    }
                    onResume={() =>
                      selected && void mutate(() => ipc.cronResume(selected.jobId))
                    }
                    onRun={() =>
                      selected && void mutate(() => ipc.cronRun(selected.jobId))
                    }
                    onDelete={() => setConfirmDelete(true)}
                    onHistory={(page) => loadHistory(page)}
                    onToggleHistory={toggleHistory}
                    onOpenSession={(job) => {
                      if (onOpenSessionTarget !== undefined) {
                        const target = jobTargetOf(job);
                        if (target !== null) {
                          onOpenSessionTarget(target);
                          return;
                        }
                      }
                      onOpenSession(job);
                    }}
                  />
                )
              ) : (
                <AutomationSessionsPanel
                  focusedJobId={rightPane.jobId}
                  onClearFocus={backToSessions}
                  onFocusJob={focusJobSessions}
                  onOpenSession={openSession}
                  onOpenTask={(jobId) => openTask(jobId)}
                />
              )}
            </div>
          </div>
        </div>
      </PageShell>
      <Dialog
        open={confirmDelete}
        onClose={() => setConfirmDelete(false)}
        title="删除自动化任务？"
        primary={{
          label: busy ? "删除中" : "确认删除",
          icon: <TrashIcon size={14} />,
          busy,
          onClick: () =>
            selected &&
            void mutate(
              () => ipc.cronRemove(selected.jobId),
              () => {
                setConfirmDelete(false);
                backToSessions();
              },
            ),
        }}
        secondary={{
          label: "取消",
          icon: <CloseIcon size={14} />,
          disabled: busy,
          onClick: () => setConfirmDelete(false),
        }}
        hint={selected?.name ?? ""}
      >
        <Text size="sm" tone="secondary">
          删除后任务不会再被调度，执行历史会保留。
        </Text>
      </Dialog>
      <AutomationConfigDialog
        open={showConfig}
        config={config}
        loading={configLoading}
        error={configError}
        onClose={() => setShowConfig(false)}
        onRetry={loadConfig}
      />
    </>
  );
};
