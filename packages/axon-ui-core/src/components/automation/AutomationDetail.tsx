import React from "react";
import type { CronHistoryResult, CronJob } from "../../types";
import {
  ChecklistIcon,
  ChevronRightIcon,
  ClockIcon,
  CloseIcon,
  EditIcon,
  MoreIcon,
  OpenInAppIcon,
  StopIcon,
  TrashIcon,
  TriangleRightFillIcon,
} from "../../icons";
import { Button, IconButton } from "../ui/controls";
import { Dropdown, MenuItem, MenuSeparator } from "../ui/overlays";
import {
  FormField,
  Panel,
  SectionHeading,
  StateDot,
  Text,
} from "../ui/surfaces";
import { formatMoment } from "../pageFormat";
import { AutomationEditor } from "./AutomationEditor";
import { DisclosureRow } from "../conversation/DisclosureRow";
import { wakeLabel, type FormState } from "./jobForm";
import { AutomationHistory } from "./AutomationHistory";
import { scheduleText, type ScheduleForm } from "./schedule";
import { jobState, statusText } from "./status";

export type { FormState } from "./jobForm";

export interface AutomationDetailProps {
  selected: CronJob | null;
  editing: boolean;
  form: FormState;
  scheduleForm: ScheduleForm;
  history: CronHistoryResult | null;
  historyLoading: boolean;
  historyError: string | null;
  historyPage: number;
  pageSize: number;
  showHistory: boolean;
  busy: boolean;
  className?: string;
  onFormChange: (form: FormState) => void;
  onScheduleChange: (value: ScheduleForm) => void;
  onEdit: () => void;
  onCancel: () => void;
  onClose: () => void;
  onSave: () => void;
  onPause: () => void;
  onResume: () => void;
  onRun: () => void;
  onDelete: () => void;
  onHistory: (page?: number) => void;
  /** 展开或收起执行历史；收起只切换本地视图，不重复请求。 */
  onToggleHistory: () => void;
  onOpenSession: (job: CronJob) => void;
}

/**
 * 任务详情：调度、任务内容、执行历史三段纵向排列，动作固定在卡片底部。
 * 卡片自身是唯一的滚动容器，页面不再出现第二层滚动。
 */
export const AutomationDetail: React.FC<AutomationDetailProps> = ({
  selected,
  editing,
  form,
  scheduleForm,
  history,
  historyLoading,
  historyError,
  historyPage,
  pageSize,
  showHistory,
  busy,
  className = "",
  onFormChange,
  onScheduleChange,
  onEdit,
  onCancel,
  onClose,
  onSave,
  onPause,
  onResume,
  onRun,
  onDelete,
  onHistory,
  onToggleHistory,
  onOpenSession,
}) => {
  const title = selected?.name ?? "新建自动化任务";
  const updateForm = (patch: Partial<FormState>) =>
    onFormChange({ ...form, ...patch });
  return (
    <Panel clip className={`flex min-h-0 flex-col ${className}`}>
      <header className="shrink-0 flex items-start gap-2 px-5 pt-4 pb-3 hairline-b border-border-hairline">
        <div className="min-w-0 flex-1">
          <h2
            className="text-body font-semibold leading-5 text-text-primary line-clamp-2"
            title={title}
          >
            {title}
          </h2>
          <div className="mt-1.5 flex items-center gap-2 min-w-0">
            {selected !== null ? (
              <>
                <span className="inline-flex items-center gap-1.5">
                  <StateDot state={jobState(selected)} />
                  <Text tone="secondary" size="xs">
                    {statusText(selected.status)}
                  </Text>
                </span>
                <span
                  className="ml-auto shrink-0 text-2xs text-text-caption"
                  title={selected.jobId}
                >
                  {selected.system === true ? "系统任务" : "自定义任务"}
                </span>
              </>
            ) : (
              <Text tone="caption" size="xs">
                尚未保存
              </Text>
            )}
          </div>
        </div>
        <IconButton label="关闭任务详情" onClick={onClose} disabled={busy}>
          <CloseIcon size={14} />
        </IconButton>
      </header>
      <div className="flex-1 min-h-0 overflow-y-auto scroll-visible px-5 py-4">
        {editing ? (
          <AutomationEditor
            form={form}
            scheduleForm={scheduleForm}
            busy={busy}
            onFormChange={updateForm}
            onScheduleChange={onScheduleChange}
            onCancel={onCancel}
            onSave={onSave}
          />
        ) : selected !== null ? (
          <DetailBody
            key={selected.jobId}
            job={selected}
            history={history}
            historyLoading={historyLoading}
            historyError={historyError}
            historyPage={historyPage}
            pageSize={pageSize}
            showHistory={showHistory}
            onHistory={onHistory}
            onToggleHistory={onToggleHistory}
            onEnterSession={() => onOpenSession(selected)}
          />
        ) : null}
      </div>
      {!editing && selected !== null && (
        <footer className="shrink-0 flex items-center gap-2 px-5 py-3 bg-surface-sunken/30 hairline-t border-border-hairline">
          <Button
            variant="outline"
            size="sm"
            disabled={busy || selected.running === true}
            onClick={onRun}
          >
            <TriangleRightFillIcon size={10} />
            {selected.running === true ? "执行中" : "立即执行"}
          </Button>
          {selected.system === true ? null : (
            <Dropdown
              align="end"
              menuClassName="min-w-[190px]"
              trigger={({ toggle, open }) => (
                <Button
                  variant="outline"
                  size="sm"
                  className={open ? "bg-hover text-text-primary" : ""}
                  onClick={toggle}
                >
                  <MoreIcon size={14} />
                  更多
                </Button>
              )}
            >
              {selected.status === "active" && (
                <MenuItem icon={<StopIcon size={14} />} onSelect={onPause}>
                  暂停
                </MenuItem>
              )}
              {selected.status === "paused" && (
                <MenuItem
                  icon={<TriangleRightFillIcon size={14} />}
                  onSelect={onResume}
                >
                  恢复
                </MenuItem>
              )}
              <MenuItem icon={<EditIcon size={14} />} onSelect={onEdit}>
                编辑
              </MenuItem>
              {!selected.noAgent && selected.workspaceId != null && (
                <MenuItem
                  icon={<OpenInAppIcon size={14} />}
                  onSelect={() => onOpenSession(selected)}
                >
                  进入会话
                </MenuItem>
              )}
              <MenuSeparator />
              <MenuItem danger icon={<TrashIcon size={14} />} onSelect={onDelete}>
                删除
              </MenuItem>
            </Dropdown>
          )}
        </footer>
      )}
    </Panel>
  );
};

/** 任务内容折叠时的单行摘要：只取首行并收掉多余空白。 */
function contentPreview(text: string | null | undefined): string {
  const first = (text ?? "").split("\n").find((line) => line.trim().length > 0);
  return (first ?? "").trim();
}

const DetailBody: React.FC<{
  job: CronJob;
  history: CronHistoryResult | null;
  historyLoading: boolean;
  historyError: string | null;
  historyPage: number;
  pageSize: number;
  showHistory: boolean;
  onHistory: (page?: number) => void;
  onToggleHistory: () => void;
  onEnterSession: () => void;
}> = ({
  job,
  history,
  historyLoading,
  historyError,
  historyPage,
  pageSize,
  showHistory,
  onHistory,
  onToggleHistory,
  onEnterSession,
}) => {
  const [contentOpen, setContentOpen] = React.useState(false);
  const canEnterSession = job.workspaceId != null && job.sessionId != null;
  const contentText = job.noAgent === true ? job.script : job.prompt;
  const preview = contentPreview(contentText);
  return (
    <div className="space-y-4">
      {job.sessionId != null && (
        <section className="space-y-2">
          <SectionHeading
            title="会话"
            description="这条任务的执行落在自己的会话里，历史与停止都在那边。"
          />
          <button
            type="button"
            disabled={!canEnterSession}
            onClick={onEnterSession}
            className="w-full flex items-center gap-3 rounded-md bg-surface-sunken/45 hairline border-border-hairline px-3.5 py-2.5 text-left transition-colors duration-100 enabled:hover:bg-hover disabled:cursor-not-allowed disabled:opacity-60 focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus"
          >
            <StateDot state={jobState(job)} />
            <span className="min-w-0 flex-1">
              <Text size="sm" strong truncate>
                {job.sessionTitle ?? job.name}
              </Text>
              <Text tone="secondary" size="xs" className="mt-0.5 block truncate">
                {(job.sessionTurnCount ?? 0) > 0
                  ? `${job.sessionTurnCount} 轮 · `
                  : ""}
                {job.sessionLastActivityAtMs != null
                  ? `最近 ${formatMoment(job.sessionLastActivityAtMs)}`
                  : "尚未产生轮次"}
              </Text>
            </span>
            <ChevronRightIcon size={14} className="shrink-0 text-text-tertiary" />
          </button>
        </section>
      )}

      <section className="@container space-y-2">
        <SectionHeading
          title="调度"
          description="按 Gateway 所在设备的本地时区执行。"
        />
        <div className="rounded-md bg-surface-sunken/45 hairline border-border-hairline p-3 grid grid-cols-1 @[360px]:grid-cols-2 gap-2.5">
          <FormField label="执行计划">
            <Text size="sm" strong>
              {scheduleText(job.schedule)}
            </Text>
          </FormField>
          <FormField label="状态">
            <span className="flex items-center gap-1.5">
              <StateDot state={jobState(job)} />
              <Text size="sm" strong>
                {statusText(job.status)}
              </Text>
            </span>
          </FormField>
          <FormField label="下次执行">
            <Text size="sm" className="tabular-nums">
              {job.status === "completed" ? "不再执行" : formatMoment(job.nextRunAtMs)}
            </Text>
          </FormField>
          <FormField label="上次执行">
            <Text size="sm" className="tabular-nums">
              {formatMoment(job.lastRunAtMs)}
            </Text>
          </FormField>
        </div>
        {job.lastRunSuccess === false && (
          <div
            className={`rounded-md hairline px-3 py-2 space-y-0.5 ${
              job.lastRunInterrupted
                ? "bg-gold-soft/60 border-gold/25"
                : "bg-danger-soft/60 border-danger/25"
            }`}
          >
            <Text
              tone={job.lastRunInterrupted ? "warning" : "danger"}
              size="xs"
              strong
              className="block"
            >
              {job.lastRunInterrupted ? "上次执行已中断" : "上次执行失败"}
            </Text>
            {/* 中断是「按人的意思停下」，原因读作事实说明，不染危险色。 */}
            <Text
              tone={job.lastRunInterrupted ? "secondary" : "danger"}
              size="xs"
              className="block break-words"
            >
              {job.lastRunError ?? "原因未知"}
            </Text>
          </div>
        )}
      </section>

      <section className="space-y-2">
        <div className="rounded-md bg-surface-sunken/45 hairline border-border-hairline px-2">
          <DisclosureRow
            open={contentOpen}
            onToggle={() => setContentOpen((current) => !current)}
            icon={<ChecklistIcon size={14} />}
            label={job.noAgent === true ? "脚本" : "提示词"}
            title={contentOpen ? undefined : preview}
            titleText={preview}
            meta={job.skills.length > 0 ? `Skills ${job.skills.length}` : undefined}
          />
        </div>
        {contentOpen && (
          <div className="space-y-2.5">
            <pre
              className={`rounded-md bg-code-block hairline border-border-hairline px-3.5 py-2.5 whitespace-pre-wrap break-words max-h-[40vh] overflow-y-auto scroll-visible ${
                job.noAgent === true
                  ? "font-mono text-code text-code-ink"
                  : "font-sans text-row text-text-prose"
              }`}
            >
              {job.noAgent === true ? job.script : job.prompt}
            </pre>
            {job.skills.length > 0 && (
              <FormField label="Skills">
                <Text size="sm">{job.skills.join("、")}</Text>
              </FormField>
            )}
            {job.workdir != null && job.workdir.length > 0 && (
              <FormField label="工作目录">
                <Text size="sm" mono className="block break-all">
                  {job.workdir}
                </Text>
              </FormField>
            )}
            <FormField label="投递目标">
              <Text
                size="sm"
                mono={job.wake != null}
                className="block break-all"
                tone={job.wake != null ? "primary" : "tertiary"}
              >
                {wakeLabel(job.wake)}
              </Text>
            </FormField>
          </div>
        )}
      </section>

      <section className="space-y-2">
        <div className="rounded-md bg-surface-sunken/45 hairline border-border-hairline px-2">
          <DisclosureRow
            open={showHistory}
            onToggle={onToggleHistory}
            icon={<ClockIcon size={14} />}
            label="执行历史"
            title={showHistory ? undefined : "每次调度都会留下一条记录"}
            meta={history !== null ? `共 ${history.total} 条` : undefined}
            active={historyLoading}
          />
        </div>
        {showHistory && (
          <AutomationHistory
            history={history}
            loading={historyLoading}
            error={historyError}
            page={historyPage}
            pageSize={pageSize}
            onLoad={(page) => onHistory(page)}
          />
        )}
      </section>
    </div>
  );
};
