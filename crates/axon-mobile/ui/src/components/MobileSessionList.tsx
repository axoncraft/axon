import React, { useMemo, useRef, useState } from 'react';
import type { SessionItem, WorkspaceItem } from '@axon/ui-core/types';
import type { ArchivedFilter, GroupMode } from '@axon/ui-core/components/ViewOptionsMenu';
import {
  buildWorkspaceTree,
  flattenWorkspaces,
  groupSessionsByStatus,
  type SessionStatusBucket,
  type SessionStatusGroup,
  type StatusSessionEntry,
} from '@axon/ui-core/sessionGrouping';
import { Button, IconButton } from '@axon/ui-core/components/ui/controls';
import { Chip, ListRow, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import {
  AlertCircleIcon,
  ChevronRightIcon,
  FolderIcon,
  MoreIcon,
  PinFillIcon,
  PlusIcon,
} from '@axon/ui-core/icons';

const MAX_VISIBLE_SESSIONS = 6;
const FLAT_INITIAL_LIMIT = 20;
const PAGE_STEP = 20;
const TREE_INDENT_PX = 12;

const EMPTY_CHILDREN = new Map<string, WorkspaceItem[]>();
const EMPTY_STATUS_GROUPS: SessionStatusGroup[] = [];
const EMPTY_FLAT_ENTRIES: StatusSessionEntry[] = [];

/** 按移动端既有口径过滤工作区下的可见会话：排除草稿、非当前选中空会话及不符合归档条件的条目。 */
export function filterMobileWorkspaces(
  workspaces: readonly WorkspaceItem[],
  archivedFilter: ArchivedFilter,
  selectedSessionId: string | null,
): WorkspaceItem[] {
  return workspaces.map((ws) => ({
    ...ws,
    sessions: ws.sessions.filter((item) => {
      if (item.draft === true) return false;
      if (item.pending && item.id !== selectedSessionId) return false;
      if (archivedFilter === 'hide') return !item.archived;
      if (archivedFilter === 'only') return item.archived;
      return true;
    }),
  }));
}

export interface MobileSessionListProps {
  groupBy: GroupMode;
  archivedFilter: ArchivedFilter;
  /** 已由外层完成过滤的工作区列表，避免父子重复遍历过滤。 */
  workspaces: WorkspaceItem[];
  selectedSessionId: string | null;
  liveRunningSessionId?: string | null;
  busyAction: boolean;
  onSelectSession: (workspace: WorkspaceItem, session: SessionItem) => void;
  onOpenSessionSheet: (workspace: WorkspaceItem, session: SessionItem) => void;
  onOpenWorkspaceSheet: (workspace: WorkspaceItem) => void;
  onNewDraft: (workspaceId: string) => void;
}

/** 移动端抽屉的工作区与会话列表：支持按工作区、工作区树、状态与单列表四种分组。 */
export const MobileSessionList: React.FC<MobileSessionListProps> = React.memo(({
  groupBy,
  archivedFilter,
  workspaces,
  selectedSessionId,
  liveRunningSessionId = null,
  busyAction,
  onSelectSession,
  onOpenSessionSheet,
  onOpenWorkspaceSheet,
  onNewDraft,
}) => {
  const [visibleLimits, setVisibleLimits] = useState<Record<string, number>>({});
  const [statusExpanded, setStatusExpanded] = useState<Partial<Record<SessionStatusBucket, boolean>>>({});
  const longPressTimerRef = useRef<number | null>(null);
  const longPressOriginRef = useRef<{ x: number; y: number } | null>(null);
  const longPressFiredRef = useRef(false);

  const clearLongPress = (): void => {
    if (longPressTimerRef.current !== null) {
      window.clearTimeout(longPressTimerRef.current);
      longPressTimerRef.current = null;
    }
    longPressOriginRef.current = null;
  };

  React.useEffect(
    () => () => {
      if (longPressTimerRef.current !== null) {
        window.clearTimeout(longPressTimerRef.current);
        longPressTimerRef.current = null;
      }
    },
    [],
  );

  const tree = useMemo(
    () =>
      groupBy === 'workspaceTree'
        ? buildWorkspaceTree(workspaces)
        : { roots: workspaces, children: EMPTY_CHILDREN },
    [groupBy, workspaces],
  );

  const statusGroups = useMemo(
    () =>
      groupBy === 'status'
        ? groupSessionsByStatus(workspaces, { liveRunningSessionId, orderBy: 'updated' })
        : EMPTY_STATUS_GROUPS,
    [groupBy, workspaces, liveRunningSessionId],
  );

  const flatEntries = useMemo(
    () => (groupBy === 'flat' ? flattenWorkspaces(workspaces, 'updated') : EMPTY_FLAT_ENTRIES),
    [groupBy, workspaces],
  );

  const emptyMessage = archivedFilter === 'only' ? '暂无已归档会话' : '暂无会话';

  const renderSessionRow = (ws: WorkspaceItem, session: SessionItem, subtitle?: string) => {
    const hasPendingQuestion = (session.pending_question_count ?? 0) > 0;
    const running = session.running || session.id === liveRunningSessionId;

    return (
      <div key={session.id} className="flex items-center gap-1">
        <div
          className="flex-1 min-w-0"
          onPointerDown={(event) => {
            clearLongPress();
            longPressFiredRef.current = false;
            longPressOriginRef.current = { x: event.clientX, y: event.clientY };
            longPressTimerRef.current = window.setTimeout(() => {
              longPressTimerRef.current = null;
              longPressFiredRef.current = true;
              onOpenSessionSheet(ws, session);
            }, 500);
          }}
          onPointerMove={(event) => {
            const origin = longPressOriginRef.current;
            if (origin === null) return;
            if (Math.abs(event.clientX - origin.x) > 8 || Math.abs(event.clientY - origin.y) > 8) {
              clearLongPress();
            }
          }}
          onPointerUp={clearLongPress}
          onPointerCancel={clearLongPress}
          onPointerLeave={clearLongPress}
        >
          <ListRow
            selected={selectedSessionId === session.id}
            className="w-full min-h-[44px]"
            onClick={() => {
              if (longPressFiredRef.current) {
                longPressFiredRef.current = false;
                return;
              }
              onSelectSession(ws, session);
            }}
          >
            {hasPendingQuestion ? (
              <span
                role="img"
                aria-label="有待答复提问"
                className="shrink-0 inline-flex text-gold-ink"
              >
                <AlertCircleIcon size={14} />
              </span>
            ) : (
              <StateDot state={running ? 'ongoing' : 'idle'} />
            )}
            <div className="flex-1 min-w-0">
              <Text
                size="sm"
                tone={session.archived ? 'secondary' : 'primary'}
                truncate
              >
                {session.title}
              </Text>
              {subtitle !== undefined && (
                <Text size="micro" tone="tertiary" truncate>
                  {subtitle}
                </Text>
              )}
            </div>
            {session.archived && <Chip className="shrink-0">已归档</Chip>}
            {session.pinned && <PinFillIcon size={12} />}
          </ListRow>
        </div>
        <IconButton
          label={`管理会话 ${session.title}`}
          className="min-w-[44px] min-h-[44px] shrink-0"
          onClick={() => onOpenSessionSheet(ws, session)}
        >
          <MoreIcon size={14} />
        </IconButton>
      </div>
    );
  };

  const renderPaginationControls = (key: string, totalCount: number, initialLimit: number) => {
    const limit = visibleLimits[key] ?? initialLimit;
    const hiddenCount = Math.max(0, totalCount - limit);
    const expanded = limit > initialLimit && totalCount > initialLimit;
    if (hiddenCount === 0 && !expanded) return null;

    return (
      <div className="flex items-center gap-2">
        {hiddenCount > 0 && (
          <Button
            variant="ghost"
            size="sm"
            className="flex-1 min-h-[36px] text-text-tertiary"
            onClick={() =>
              setVisibleLimits((prev) => ({
                ...prev,
                [key]: (prev[key] ?? initialLimit) + PAGE_STEP,
              }))
            }
          >
            {hiddenCount <= PAGE_STEP
              ? `展开其余 ${hiddenCount} 个会话`
              : `展开更多 ${PAGE_STEP} 个（剩余 ${hiddenCount} 个）`}
          </Button>
        )}
        {expanded && (
          <Button
            variant="ghost"
            size="sm"
            className="min-h-[36px] text-text-tertiary"
            onClick={() =>
              setVisibleLimits((prev) => {
                const next = { ...prev };
                delete next[key];
                return next;
              })
            }
          >
            收起会话
          </Button>
        )}
      </div>
    );
  };

  const renderWorkspaceGroup = (ws: WorkspaceItem, depth: number): React.ReactNode => {
    const visibleSessions = ws.sessions;
    const limit = visibleLimits[ws.id] ?? MAX_VISIBLE_SESSIONS;
    const shownSessions = visibleSessions.slice(0, limit);
    const nested = tree.children.get(ws.id) ?? [];

    return (
      <div
        key={ws.id}
        className="space-y-1"
        style={depth > 0 ? { paddingLeft: depth * TREE_INDENT_PX } : undefined}
      >
        <div className="px-2 flex items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 min-w-0">
            <FolderIcon size={14} />
            <Text tone="tertiary" size="micro" className="truncate">
              {ws.name}
            </Text>
            <Text tone="tertiary" size="micro">
              ({visibleSessions.length})
            </Text>
          </div>
          <IconButton
            label={`管理工作区 ${ws.name}`}
            className="min-w-[44px] min-h-[44px]"
            disabled={busyAction}
            onClick={() => onOpenWorkspaceSheet(ws)}
          >
            <MoreIcon size={14} />
          </IconButton>
          <IconButton
            label={`在 ${ws.name} 新建会话`}
            className="min-w-[44px] min-h-[44px]"
            disabled={busyAction}
            onClick={() => onNewDraft(ws.id)}
          >
            <PlusIcon size={14} />
          </IconButton>
        </div>
        {shownSessions.length === 0 ? (
          <Text tone="tertiary" size="micro" className="block px-3 py-1">
            {emptyMessage}
          </Text>
        ) : (
          shownSessions.map((session) => renderSessionRow(ws, session))
        )}
        {renderPaginationControls(ws.id, visibleSessions.length, MAX_VISIBLE_SESSIONS)}
        {nested.map((child) => renderWorkspaceGroup(child, depth + 1))}
      </div>
    );
  };

  if (workspaces.length === 0) return null;

  if (groupBy === 'status') {
    return (
      <div className="space-y-2">
        {statusGroups.map((group) => {
          const isExpanded = statusExpanded[group.id] ?? group.entries.length > 0;
          const pageKey = `status:${group.id}`;
          const limit = visibleLimits[pageKey] ?? MAX_VISIBLE_SESSIONS;
          const shown = group.entries.slice(0, limit);
          const chipTone =
            group.id === 'waiting' && group.entries.length > 0
              ? 'warning'
              : group.id === 'active' && group.entries.length > 0
                ? 'accent'
                : 'neutral';

          return (
            <div key={group.id} className="space-y-1">
              <button
                type="button"
                aria-expanded={isExpanded}
                onClick={() =>
                  setStatusExpanded((prev) => ({
                    ...prev,
                    [group.id]: !isExpanded,
                  }))
                }
                className="w-full min-h-[44px] px-2 rounded-sm flex items-center justify-between gap-2 text-left hover:bg-hover transition-colors duration-100"
              >
                <span className="flex items-center gap-1.5 min-w-0">
                  <ChevronRightIcon
                    size={12}
                    className={`shrink-0 text-text-tertiary transition-transform duration-150 ${
                      isExpanded ? 'rotate-90' : ''
                    }`}
                  />
                  <Text size="sm" strong truncate>
                    {group.label}
                  </Text>
                </span>
                <Chip tone={chipTone}>{group.entries.length}</Chip>
              </button>
              {isExpanded && (
                <div className="space-y-1">
                  {shown.length === 0 ? (
                    <Text tone="tertiary" size="micro" className="block px-3 py-1">
                      {group.emptyLabel}
                    </Text>
                  ) : (
                    shown.map(({ workspace, session }) =>
                      renderSessionRow(workspace, session, workspace.name),
                    )
                  )}
                  {renderPaginationControls(pageKey, group.entries.length, MAX_VISIBLE_SESSIONS)}
                </div>
              )}
            </div>
          );
        })}
      </div>
    );
  }

  if (groupBy === 'flat') {
    if (flatEntries.length === 0) {
      return (
        <Text tone="tertiary" size="micro" className="block px-3 py-1">
          {emptyMessage}
        </Text>
      );
    }
    const flatLimit = visibleLimits['flat'] ?? FLAT_INITIAL_LIMIT;
    const shownFlat = flatEntries.slice(0, flatLimit);
    return (
      <div className="space-y-1">
        {shownFlat.map(({ workspace, session }) =>
          renderSessionRow(workspace, session, workspace.name),
        )}
        {renderPaginationControls('flat', flatEntries.length, FLAT_INITIAL_LIMIT)}
      </div>
    );
  }

  return <>{tree.roots.map((ws) => renderWorkspaceGroup(ws, 0))}</>;
});
