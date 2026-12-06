import React from 'react';
import { AlertCircleIcon, CheckIcon, ChecklistIcon, ClockIcon, TerminalIcon, ToolIcon } from '../../icons';
import type { TranscriptCell } from '../../conversation/transcript/state';
import { formatClockTime } from '../../conversation/format';
import { openWebLink } from '../../conversation/openWebLink';
import { Text } from '../ui/surfaces';

type NotificationCell = Extract<TranscriptCell, { role: 'notification' }>;

export const NOTIFICATION_STATUS_META: Record<NotificationCell['status'], { label: string; tone: string; icon: React.ReactNode; bar: string }> = {
  info: { label: '信息', tone: 'text-text-secondary', icon: <AlertCircleIcon size={14} />, bar: 'bg-border-strong' },
  running: { label: '进行中', tone: 'text-text-link', icon: <ClockIcon size={14} />, bar: 'bg-text-link' },
  success: { label: '成功', tone: 'text-ok-ink', icon: <CheckIcon size={14} />, bar: 'bg-ok' },
  warning: { label: '警告', tone: 'text-gold-ink', icon: <AlertCircleIcon size={14} />, bar: 'bg-gold' },
  error: { label: '失败', tone: 'text-danger', icon: <AlertCircleIcon size={14} />, bar: 'bg-danger' },
};

export function notificationIcon(icon: string, fallback: React.ReactNode): React.ReactNode {
  if (icon.startsWith('tool/')) return <ToolIcon size={14} />;
  switch (icon) {
    case 'check':
      return <CheckIcon size={14} />;
    case 'alert':
      return <AlertCircleIcon size={14} />;
    case 'clock':
      return <ClockIcon size={14} />;
    case 'info':
      return <AlertCircleIcon size={14} />;
    default:
      return fallback;
  }
}

function progressLabel(progress: NonNullable<NotificationCell['progress']>): string {
  const total = typeof progress.total === 'number' && Number.isFinite(progress.total) ? progress.total : null;
  const base = total !== null ? `${progress.current}/${total}` : `${progress.current}`;
  return progress.label && progress.label.length > 0 ? `${base} ${progress.label}` : base;
}

export const NotificationCard: React.FC<{ cell: NotificationCell }> = ({ cell }) => {
  const meta = NOTIFICATION_STATUS_META[cell.status] ?? NOTIFICATION_STATUS_META.info;
  /** 外链打不开时的可读原因；openWebLink 已把地址复制到剪贴板。 */
  const [linkFailure, setLinkFailure] = React.useState<string | null>(null);
  const time = formatClockTime(cell.atMs);
  const progressPct =
    cell.progress && typeof cell.progress.total === 'number' && cell.progress.total > 0
      ? Math.max(0, Math.min(100, (cell.progress.current / cell.progress.total) * 100))
      : null;

  return (
    <div
      className="w-full rounded-lg border border-border bg-surface px-3 py-2.5 shadow-panel"
      data-notification-id={cell.notificationId}
      data-notification-status={cell.status}
    >
      <div className="flex items-start gap-2.5">
        <span className={`mt-0.5 shrink-0 ${meta.tone}`} aria-hidden="true">
          {notificationIcon(cell.icon, meta.icon)}
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2 min-w-0">
            <Text tone="primary" size="row" strong className="min-w-0 truncate">
              {cell.title}
            </Text>
            <span className={`shrink-0 text-meta ${meta.tone}`}>{meta.label}</span>
            {cell.wake && <span className="shrink-0 text-meta text-text-tertiary">已唤醒</span>}
            {!cell.wake && <span className="shrink-0 text-meta text-text-caption">进度</span>}
            {time.length > 0 && <span className="ml-auto shrink-0 text-meta text-text-caption">{time}</span>}
          </div>
          <Text tone="secondary" size="meta" className="mt-1 block whitespace-pre-wrap break-words">
            {cell.summary}
          </Text>
          {cell.progress && (
            <div className="mt-2">
              <div className="flex items-center justify-between gap-2 text-meta text-text-tertiary">
                <span className="inline-flex items-center gap-1">
                  <ChecklistIcon size={12} />
                  {progressLabel(cell.progress)}
                </span>
                {progressPct !== null && <span>{Math.round(progressPct)}%</span>}
              </div>
              {progressPct !== null && (
                <div
                  className="mt-1 h-1.5 w-full overflow-hidden rounded-full bg-surface-sunken"
                  role="progressbar"
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={Math.round(progressPct)}
                >
                  <div className={`h-full rounded-full ${meta.bar}`} style={{ width: `${progressPct}%` }} />
                </div>
              )}
            </div>
          )}
          {cell.links.length > 0 && (
            <div className="mt-2 flex flex-wrap gap-x-3 gap-y-1">
              {cell.links.map((link) => (
                <button
                  key={`${link.href}:${link.label}`}
                  type="button"
                  onClick={() => {
                    // 统一走系统外链入口：打不开时它会把地址复制到剪贴板，
                    // 不再把「点击后加载什么」交给 WebView 的默认行为。
                    void openWebLink(link.href).then(setLinkFailure);
                  }}
                  className="inline-flex items-center gap-1 text-meta text-text-link underline decoration-border-muted underline-offset-2 hover:text-primary"
                >
                  <TerminalIcon size={12} />
                  {link.label}
                </button>
              ))}
            </div>
          )}
          {linkFailure !== null && (
            <Text tone="danger" size="meta" className="mt-1 block">
              {linkFailure}
            </Text>
          )}
        </div>
      </div>
    </div>
  );
};
