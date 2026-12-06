import React from 'react';
import type { NotificationCell } from '../../conversation/transcript';
import { formatClockTime } from '../../conversation/format';
import { NOTIFICATION_STATUS_META, notificationIcon } from './notificationVisual';
import { DisclosureBody, DisclosureRow } from './DisclosureRow';

/*
 * 固定通知坞：钉在输入坞正上方，与计划卡、改动卡同一形态。
 *
 * 折叠态只留最新一条（标题 + 摘要 + 条数与时间读数），展开态是可滑动的通知列表：
 * 一屏按 6 条计（6 × 28px），更早的历史在容器内纵向滑动回看。通知是提示不是正文，
 * 因此既不给每一条都铺一张完整卡片，也不随时间线滚走。
 */

export const NotificationDock: React.FC<{
  notifications: NotificationCell[];
}> = ({ notifications }) => {
  const [open, setOpen] = React.useState(false);
  if (notifications.length === 0) return null;
  const latest = notifications[notifications.length - 1];
  const meta = NOTIFICATION_STATUS_META[latest.status] ?? NOTIFICATION_STATUS_META.info;
  const time = formatClockTime(latest.atMs);
  /*
   * 摘要允许换行（构建日志、多行结果）；折叠行是单行读数，只取第一行，
   * 完整内容留给卡片与日志，避免把坞撑高。
   */
  const summaryLine = latest.summary.split('\n')[0].trim();
  /* 新到旧：展开后第一眼看到的仍是最新那条。 */
  const ordered = [...notifications].reverse();
  const count = `${notifications.length} 条`;
  return (
    <section
      aria-label="通知"
      data-testid="notification-dock"
      className="popover-up-in shrink-0 flex justify-center px-4 pt-2"
    >
      <div className="w-full max-w-chat rounded-md hairline border-border shadow-card bg-surface px-1.5 py-0.5">
        <DisclosureRow
          open={open}
          onToggle={() => setOpen((value) => !value)}
          icon={notificationIcon(latest.icon, meta.icon)}
          label="通知"
          title={
            <>
              {latest.title}
              {summaryLine.length > 0 && (
                <span className="ml-2 text-text-tertiary">{summaryLine}</span>
              )}
            </>
          }
          titleText={`通知 ${latest.title} ${summaryLine}`.trim()}
          meta={time.length > 0 ? `${count} · ${time}` : count}
        />
        {open && (
          <DisclosureBody>
            {/* 一屏 6 条（6 × 28px）；更早的历史在容器内纵向滑动查看。 */}
            <ul className="dock-scroll mb-1 max-h-[168px] overflow-y-auto pr-1">
              {ordered.map((cell) => {
                const rowMeta =
                  NOTIFICATION_STATUS_META[cell.status] ?? NOTIFICATION_STATUS_META.info;
                const rowTime = formatClockTime(cell.atMs);
                return (
                  <li
                    key={cell.id}
                    className="flex h-7 items-center gap-2 min-w-0"
                    data-notification-id={cell.notificationId}
                    data-notification-status={cell.status}
                    title={`${cell.title} ${cell.summary}`.trim()}
                  >
                    <span className={`shrink-0 ${rowMeta.tone}`} aria-hidden="true">
                      {notificationIcon(cell.icon, rowMeta.icon)}
                    </span>
                    <span className="shrink-0 max-w-[38%] truncate text-row text-text-prose">
                      {cell.title}
                    </span>
                    <span className="min-w-0 flex-1 truncate text-meta text-text-tertiary">
                      {cell.summary}
                    </span>
                    {rowTime.length > 0 && (
                      <span className="shrink-0 tabular-nums text-meta text-text-caption">
                        {rowTime}
                      </span>
                    )}
                  </li>
                );
              })}
            </ul>
          </DisclosureBody>
        )}
      </div>
    </section>
  );
};
