import React from 'react';
import type { NotificationCell } from '../../conversation/transcript';
import { formatDurationPadded } from '../../conversation/format';
import { NOTIFICATION_STATUS_META, notificationIcon } from './notificationVisual';
import { DisclosureBody, DisclosureRow } from './DisclosureRow';

/*
 * 固定通知坞：钉在输入坞正上方，与计划卡、改动卡同一形态。
 *
 * 折叠态只留最新一条（摘要 + 状态与耗时），展开态是可滑动的通知列表：
 * 每行只呈现工具图标、内容摘要、状态与耗时，更早的历史在容器内纵向滑动回看。
 * 通知是提示不是正文，
 * 因此既不给每一条都铺一张完整卡片，也不随时间线滚走。
 */

/**
 * 取一行可读摘要。
 *
 * 标题才是「这条通知在说什么」（轮次开始 / 输出加快 / 长时间无输出 / 会话结束），
 * 摘要里装的往往是读数（已产出多大、静默多少秒、用时多少）；把读数当摘要会和右侧的
 * 状态、耗时重复一遍。因此标题优先，标题为空时才退回摘要首行。
 */
function notificationHeadline(cell: NotificationCell): string {
  const title = cell.title.trim();
  if (title.length > 0) return title;
  for (const line of cell.summary.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (trimmed.length > 0) return trimmed;
  }
  return '';
}

/**
 * 同一 correlationKey 组的墙钟耗时：组内最大 atMs 减最小 atMs。
 *
 * 没有 correlationKey 或组内不足两条时返回 null，调用方据此不占位。
 */
export function notificationElapsedMs(
  notifications: NotificationCell[],
  cell: NotificationCell,
): number | null {
  /*
   * 归约时同键已折叠成一条，组内首条时间随行带下（见 transcript/notifications）：
   * 有它就直接读首末差，这是实际会走到的路径。
   */
  if (cell.startedAtMs !== undefined && cell.atMs > cell.startedAtMs) {
    return cell.atMs - cell.startedAtMs;
  }
  const key = cell.correlationKey;
  if (key === undefined || key.length === 0) return null;
  let earliest = Number.POSITIVE_INFINITY;
  let latest = Number.NEGATIVE_INFINITY;
  let count = 0;
  for (const item of notifications) {
    if (item.correlationKey !== key) continue;
    count += 1;
    if (item.atMs < earliest) earliest = item.atMs;
    if (item.atMs > latest) latest = item.atMs;
  }
  if (count < 2) return null;
  return latest - earliest;
}

export const NotificationDock: React.FC<{
  notifications: NotificationCell[];
}> = ({ notifications }) => {
  const [open, setOpen] = React.useState(false);
  if (notifications.length === 0) return null;
  const latest = notifications[notifications.length - 1];
  const meta = NOTIFICATION_STATUS_META[latest.status] ?? NOTIFICATION_STATUS_META.info;
  /*
   * 摘要允许换行（构建日志、多行结果）；折叠行与展开行都是单行读数，
   * 只取第一行非空文本，完整内容留给 title 属性，避免把坞撑高。
   */
  const headline = notificationHeadline(latest);
  const elapsed = notificationElapsedMs(notifications, latest);
  const metaText =
    elapsed === null ? meta.label : `${meta.label} · ${formatDurationPadded(elapsed)}`;
  /* 新到旧：展开后第一眼看到的仍是最新那条。 */
  const ordered = [...notifications].reverse();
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
          label={`通知 ${notifications.length}`}
          title={headline}
          titleText={`${latest.title} ${latest.summary}`.trim()}
          meta={metaText}
        />
        {open && (
          <DisclosureBody>
            {/* 一屏 6 条（6 × 28px）；更早的历史在容器内纵向滑动查看。 */}
            <ul className="dock-scroll mb-1 max-h-[168px] overflow-y-auto pr-1">
              {ordered.map((cell) => {
                const rowMeta =
                  NOTIFICATION_STATUS_META[cell.status] ?? NOTIFICATION_STATUS_META.info;
                const headline = notificationHeadline(cell);
                const elapsed = notificationElapsedMs(notifications, cell);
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
                    <span className="min-w-0 flex-1 truncate text-row text-text-prose">
                      {headline}
                    </span>
                    <span className={`shrink-0 tabular-nums text-meta ${rowMeta.tone}`}>
                      {rowMeta.label}
                    </span>
                    {elapsed !== null && (
                      <span className="shrink-0 tabular-nums text-meta text-text-caption">
                        {formatDurationPadded(elapsed)}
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
