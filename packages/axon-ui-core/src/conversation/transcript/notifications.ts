import type { ConversationState, NotificationCell } from './state';

export interface WireNotificationProgress {
  current: number;
  total?: number;
  label?: string;
}

export interface WireNotificationLink {
  label: string;
  href: string;
}

export interface WireNotificationEvent {
  notificationId: string;
  kind: string;
  title: string;
  summary: string;
  status: 'info' | 'running' | 'success' | 'warning' | 'error';
  icon: string;
  wake: boolean;
  atMs: number;
  correlationKey?: string;
  progress?: WireNotificationProgress;
  links?: WireNotificationLink[];
}

/** 会话级通知保留条数上限：卡片只是提示，不是历史。 */
const NOTIFICATION_LIMIT = 50;

/*
 * 通知是会话级事实，不归属任何用户轮次。
 *
 * 放进轮次会带来两个无法修复的问题：一是同 correlationKey 跨轮到达会生成多张卡片，
 * 违背「同键折叠为一条」；二是自动折叠会按内容分类丢弃通知单元。因此这里直接写
 * 会话级集合，按 cellId 定点覆盖，保留最新状态。
 */
export function applyNotification(
  state: ConversationState,
  event: WireNotificationEvent,
): ConversationState {
  const title = typeof event.title === 'string' ? event.title.trim() : '';
  const summary = typeof event.summary === 'string' ? event.summary.trim() : '';
  if (title.length === 0 || summary.length === 0) return state;
  const atMs = typeof event.atMs === 'number' && Number.isFinite(event.atMs) ? event.atMs : 0;
  const notificationId =
    typeof event.notificationId === 'string' && event.notificationId.trim().length > 0
      ? event.notificationId
      : `notification:${atMs}:${title}`;
  const links = Array.isArray(event.links)
    ? event.links
        .filter(
          (link): link is WireNotificationLink =>
            typeof link?.label === 'string' &&
            typeof link?.href === 'string' &&
            link.label.length > 0 &&
            link.href.length > 0,
        )
        .map((link) => ({ label: link.label, href: link.href }))
    : [];
  const progress =
    event.progress && typeof event.progress.current === 'number' && Number.isFinite(event.progress.current)
      ? {
          current: event.progress.current,
          ...(typeof event.progress.total === 'number' && Number.isFinite(event.progress.total)
            ? { total: event.progress.total }
            : {}),
          ...(typeof event.progress.label === 'string' && event.progress.label.length > 0
            ? { label: event.progress.label }
            : {}),
        }
      : undefined;
  const correlationKey =
    typeof event.correlationKey === 'string' && event.correlationKey.trim().length > 0
      ? event.correlationKey
      : undefined;
  const cellId = correlationKey ? `notification:${correlationKey}` : `notification:${notificationId}`;
  const cell: NotificationCell = {
    id: cellId,
    role: 'notification',
    notificationId,
    title,
    summary,
    status: event.status ?? 'info',
    icon: typeof event.icon === 'string' && event.icon.length > 0 ? event.icon : 'info',
    wake: event.wake === true,
    atMs,
    ...(correlationKey ? { correlationKey } : {}),
    ...(progress ? { progress } : {}),
    links,
  };

  const existing = state.notifications.findIndex((item) => item.id === cellId);
  let notifications: NotificationCell[];
  if (existing >= 0) {
    // 倒序到达时同键可能先来新的、再来旧的：旧快照不允许把状态覆盖回去。
    if (cell.atMs < state.notifications[existing].atMs) return state;
    /*
     * 同键折叠只留最新一条，组内首条时间随行带下来：通知坞的耗时按「首末差」读，
     * 折叠掉中间几条之后仍要算得出这一组从开始到现在花了多久。
     */
    const previous = state.notifications[existing];
    const startedAtMs = previous.startedAtMs ?? previous.atMs;
    notifications = state.notifications.map((item, index) =>
      index === existing ? { ...cell, startedAtMs } : item,
    );
  } else {
    notifications = insertByAtMs(state.notifications, cell);
  }
  return {
    ...state,
    notifications:
      notifications.length > NOTIFICATION_LIMIT
        ? notifications.slice(notifications.length - NOTIFICATION_LIMIT)
        : notifications,
  };
}

/** 服务端撤回或过期：按通知标识摘掉卡片。 */
export function dismissNotification(
  state: ConversationState,
  notificationId: string,
): ConversationState {
  const id = typeof notificationId === 'string' ? notificationId.trim() : '';
  if (id.length === 0) return state;
  const notifications = state.notifications.filter((item) => item.notificationId !== id);
  return notifications.length === state.notifications.length
    ? state
    : { ...state, notifications };
}

/** 按到达时间有序插入：列表尾部始终是最新一张，截断丢掉的才真是最旧的。 */
function insertByAtMs(items: NotificationCell[], cell: NotificationCell): NotificationCell[] {
  let at = items.length;
  while (at > 0 && items[at - 1].atMs > cell.atMs) at -= 1;
  return [...items.slice(0, at), cell, ...items.slice(at)];
}
