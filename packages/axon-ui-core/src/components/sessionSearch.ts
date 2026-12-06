import type { SessionItem, WorkspaceItem } from '../types';
import type { ArchivedFilter } from './ViewOptionsMenu';

/** 弹窗会话搜索列表条目。 */
export interface SessionSearchEntry {
  workspace: WorkspaceItem;
  session: SessionItem;
}

/**
 * 按归档筛选与关键词筛选全局会话，置顶项优先、其余按最近活动倒序。
 *
 * 默认 `hide` 仅展示非归档会话，与桌面端侧栏筛选口径一致。
 */
export function filterSearchSessions(
  workspaces: readonly WorkspaceItem[],
  query: string,
  archivedFilter: ArchivedFilter = 'hide',
): SessionSearchEntry[] {
  const keyword = query.trim().toLowerCase();
  const entries: SessionSearchEntry[] = [];

  for (const workspace of workspaces) {
    for (const session of workspace.sessions) {
      // 草稿与尚未产生任何一轮的空会话都不是「对话」：它们只在首屏与侧栏的当场入口出现，
      // 不该进入最近对话或搜索结果，否则切走后会留下一条点开也没内容的条目。
      if (session.draft || session.pending) continue;
      if (archivedFilter === 'hide' && session.archived) continue;
      if (archivedFilter === 'only' && !session.archived) continue;
      if (keyword.length > 0) {
        const hitTitle = session.title.toLowerCase().includes(keyword);
        const hitWorkspace = workspace.name.toLowerCase().includes(keyword);
        if (!hitTitle && !hitWorkspace) continue;
      }
      entries.push({ workspace, session });
    }
  }

  entries.sort((left, right) => {
    if (left.session.pinned !== right.session.pinned) {
      return left.session.pinned ? -1 : 1;
    }
    return right.session.updated_at - left.session.updated_at;
  });

  return entries;
}

function twoDigits(value: number): string {
  return String(value).padStart(2, '0');
}

/** 格式化搜索列表右侧时间戳：当天 `HH:MM`，同年 `M月D日 HH:MM`，跨年 `YYYY年M月D日`。 */
export function formatSessionSearchTime(updatedAtMs: number, nowMs = Date.now()): string {
  if (!Number.isFinite(updatedAtMs) || updatedAtMs <= 0) return '';
  const target = new Date(updatedAtMs);
  const now = new Date(nowMs);
  const hhmm = `${twoDigits(target.getHours())}:${twoDigits(target.getMinutes())}`;

  const sameYear = target.getFullYear() === now.getFullYear();
  const sameDay =
    sameYear && target.getMonth() === now.getMonth() && target.getDate() === now.getDate();
  if (sameDay) return hhmm;

  const month = target.getMonth() + 1;
  const day = target.getDate();
  if (sameYear) return `${month}月${day}日 ${hhmm}`;

  return `${target.getFullYear()}年${month}月${day}日`;
}
