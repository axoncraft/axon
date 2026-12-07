import React, { useRef, useState } from 'react';
import type { ProfileView } from '@axon/ui-core/connectionTypes';
import * as ipc from '@axon/ui-core/ipc';
import type { SessionItem, WorkspaceItem } from '@axon/ui-core/types';
import { Button, IconButton, Input } from '@axon/ui-core/components/ui/controls';
import { Dropdown, MenuItem, MenuLabel } from '@axon/ui-core/components/ui/overlays';
import { Banner, Chip, ListRow, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import type { ArchivedFilter } from '@axon/ui-core/components/ViewOptionsMenu';
import { MobileBottomSheet } from './MobileBottomSheet';
import { MobileProfileList } from './MobileProfileList';
import { MobileUpdateHint } from './MobileUpdateHint';
import { triggerHaptic } from '../layout/nativeBridge';
import {
  AlertCircleIcon,
  ArchiveIcon,
  AxonLogo,
  ChartIcon,
  ChecklistIcon,
  ClockIcon,
  CloseIcon,
  DatabaseIcon,
  EditIcon,
  FolderIcon,
  IconCompose,
  MoreIcon,
  PinIcon,
  PinFillIcon,
  PlusIcon,
  RefreshIcon,
  SearchIcon,
  SettingsIcon,
  ViewFilterAllIcon,
  ViewFilterHiddenIcon,
  ViewFilterOnlyIcon,
} from '@axon/ui-core/icons';

export type MobileNavSection = 'chat' | 'automation' | 'goals' | 'memory' | 'usage' | 'settings';

export interface MobileNavDrawerProps {
  profiles: ProfileView[];
  activeProfileId: string | null;
  switchingId: string | null;
  onSwitchProfile: (profileId: string) => void;
  onOpenConnect: () => void;
  section: MobileNavSection;
  onSelectSection: (section: MobileNavSection) => void;
  /** 点击「对话」时回到会话首屏。 */
  onGoHome?: () => void;
  /** 打开全局弹窗搜索会话。 */
  onOpenSearch?: () => void;
  /** 归档当前打开会话时清空选中态。 */
  onClearSelection?: () => void;
  workspaces: WorkspaceItem[];
  selectedSessionId: string | null;
  onSelectSession: (workspace: WorkspaceItem, session: SessionItem) => void;
  onWorkspacesUpdated: (workspaces: WorkspaceItem[]) => void;
  onRefreshWorkspaces?: () => void;
  onCloseDrawer?: () => void;
}

const SECTION_ITEMS: Array<{ id: MobileNavSection; label: string; icon: React.ReactNode }> = [
  { id: 'chat', label: '新对话', icon: <IconCompose size={15} /> },
  { id: 'automation', label: '自动化任务', icon: <ClockIcon size={15} /> },
  { id: 'goals', label: '目标', icon: <ChecklistIcon size={15} /> },
  { id: 'memory', label: '记忆', icon: <DatabaseIcon size={15} /> },
  { id: 'usage', label: '用量', icon: <ChartIcon size={15} /> },
];

export const MobileNavDrawer: React.FC<MobileNavDrawerProps> = ({
  profiles,
  activeProfileId,
  switchingId,
  onSwitchProfile,
  onOpenConnect,
  section,
  onSelectSection,
  onGoHome,
  onOpenSearch,
  onClearSelection,
  workspaces,
  selectedSessionId,
  onSelectSession,
  onWorkspacesUpdated,
  onRefreshWorkspaces,
  onCloseDrawer,
}) => {
  const [actionTarget, setActionTarget] = useState<{ ws: WorkspaceItem; session: SessionItem } | null>(null);
  const [renameText, setRenameText] = useState('');
  const [busyAction, setBusyAction] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [expandedWorkspaces, setExpandedWorkspaces] = useState<Record<string, boolean>>({});
  const [workspaceAction, setWorkspaceAction] = useState<WorkspaceItem | null>(null);
  const [archivedFilter, setArchivedFilter] = useState<ArchivedFilter>('hide');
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

  React.useEffect(() => () => {
    if (longPressTimerRef.current !== null) {
      window.clearTimeout(longPressTimerRef.current);
      longPressTimerRef.current = null;
    }
  }, []);

  const openSessionSheet = (ws: WorkspaceItem, session: SessionItem): void => {
    triggerHaptic('long_press');
    setActionError(null);
    setRenameText(session.title);
    setActionTarget({ ws, session });
  };

  const handleNewDraft = async (workspaceId: string): Promise<void> => {
    setActionError(null);
    setBusyAction(true);
    try {
      const updated = await ipc.createSessionDraft(workspaceId);
      onWorkspacesUpdated(updated);
      const nextWs = updated.find((w) => w.id === workspaceId);
      const newest = nextWs?.sessions.find((s) => s.draft) ?? nextWs?.sessions[0];
      if (nextWs !== undefined && newest !== undefined) {
        onSelectSession(nextWs, newest);
      }
      onCloseDrawer?.();
    } catch (caught: unknown) {
      setActionError(caught instanceof Error ? caught.message : '新建会话草稿失败');
    } finally {
      setBusyAction(false);
    }
  };

  const handleRename = async (): Promise<void> => {
    if (actionTarget === null) return;
    const trimmed = renameText.trim();
    if (trimmed.length === 0) return;
    setBusyAction(true);
    setActionError(null);
    try {
      const updated = await ipc.renameSession(actionTarget.session.id, trimmed);
      onWorkspacesUpdated(updated);
      setActionTarget(null);
    } catch (caught: unknown) {
      setActionError(caught instanceof Error ? caught.message : '重命名失败');
    } finally {
      setBusyAction(false);
    }
  };

  const handleTogglePin = async (): Promise<void> => {
    if (actionTarget === null) return;
    setBusyAction(true);
    setActionError(null);
    try {
      const updated = await ipc.setSessionPinned(actionTarget.session.id, !actionTarget.session.pinned);
      onWorkspacesUpdated(updated);
      setActionTarget(null);
    } catch (caught: unknown) {
      setActionError(caught instanceof Error ? caught.message : '更新置顶状态失败');
    } finally {
      setBusyAction(false);
    }
  };

  const handleToggleArchive = async (): Promise<void> => {
    if (actionTarget === null) return;
    const nextArchived = !actionTarget.session.archived;
    const targetId = actionTarget.session.id;
    setBusyAction(true);
    setActionError(null);
    try {
      const updated = await ipc.setSessionArchived(targetId, nextArchived);
      onWorkspacesUpdated(updated);
      if (nextArchived && targetId === selectedSessionId) {
        onClearSelection?.();
      }
      setActionTarget(null);
    } catch (caught: unknown) {
      setActionError(caught instanceof Error ? caught.message : nextArchived ? '归档失败' : '取消归档失败');
    } finally {
      setBusyAction(false);
    }
  };
  const openWorkspaceSheet = (ws: WorkspaceItem): void => {
    triggerHaptic('long_press');
    setActionError(null);
    setWorkspaceAction(ws);
  };

  const handleRemoveWorkspace = async (): Promise<void> => {
    if (workspaceAction === null) return;
    const target = workspaceAction;
    setBusyAction(true);
    setActionError(null);
    try {
      const updated = await ipc.removeWorkspace(target.id);
      onWorkspacesUpdated(updated);
      if (target.sessions.some((item) => item.id === selectedSessionId)) {
        onClearSelection?.();
      }
      setWorkspaceAction(null);
    } catch (caught: unknown) {
      setActionError(caught instanceof Error ? caught.message : '移除工作区失败');
    } finally {
      setBusyAction(false);
    }
  };

  return (
    <div className="h-full flex flex-col bg-sidebar">
      <div className="px-3.5 py-3 hairline-b border-border-hairline flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 min-w-0">
          <AxonLogo size={20} className="shrink-0" />
          <Text size="sm" strong className="truncate">
            Axon
          </Text>
        </div>
        {onCloseDrawer !== undefined && (
          <IconButton label="关闭导航抽屉" className="min-w-[44px] min-h-[44px]" onClick={onCloseDrawer}>
            <CloseIcon size={16} />
          </IconButton>
        )}
      </div>

      <div className="flex-1 min-h-0 overflow-y-auto scroll-visible px-2.5 py-2.5 space-y-4">
        <div className="space-y-1">
          {SECTION_ITEMS.map((item) => (
            <ListRow
              key={item.id}
              selected={section === item.id}
              className="min-h-[48px] mobile-pressable"
              onClick={() => {
                triggerHaptic('selection');
                onSelectSection(item.id);
                if (item.id === 'chat') {
                  onGoHome?.();
                }
                onCloseDrawer?.();
              }}
            >
              {item.icon}
              <Text size="sm" strong={section === item.id}>
                {item.label}
              </Text>
            </ListRow>
          ))}
        </div>

        <div className="space-y-1.5">
          <div className="px-2 flex items-center justify-between gap-1">
            <Text tone="tertiary" size="micro" className="truncate">
              工作区与会话 ({workspaces.length})
            </Text>
            <div className="flex items-center gap-0.5 shrink-0">
              {onOpenSearch !== undefined && (
                <IconButton
                  label="搜索会话"
                  className="w-8 h-8"
                  onClick={() => {
                    triggerHaptic('selection');
                    onCloseDrawer?.();
                    onOpenSearch();
                  }}
                >
                  <SearchIcon size={13} />
                </IconButton>
              )}
              <Dropdown
                align="end"
                closeOnSelect
                menuClassName="min-w-[196px]"
                trigger={({ toggle, open }) => (
                  <IconButton
                    label="筛选归档会话"
                    className={`w-8 h-8 ${
                      archivedFilter !== 'hide'
                        ? 'bg-focus-soft text-text-link'
                        : open
                          ? 'bg-hover text-text-primary'
                          : ''
                    }`}
                    onClick={toggle}
                  >
                    {archivedFilter === 'only' ? (
                      <ViewFilterOnlyIcon size={13} />
                    ) : archivedFilter === 'show' ? (
                      <ViewFilterAllIcon size={13} />
                    ) : (
                      <ViewFilterHiddenIcon size={13} />
                    )}
                  </IconButton>
                )}
              >
                <MenuLabel>筛选会话</MenuLabel>
                <MenuItem
                  selected={archivedFilter === 'hide'}
                  icon={<ViewFilterHiddenIcon size={14} />}
                  onSelect={() => setArchivedFilter('hide')}
                >
                  隐藏已归档
                </MenuItem>
                <MenuItem
                  selected={archivedFilter === 'show'}
                  icon={<ViewFilterAllIcon size={14} />}
                  onSelect={() => setArchivedFilter('show')}
                >
                  全部对话（显示已归档）
                </MenuItem>
                <MenuItem
                  selected={archivedFilter === 'only'}
                  icon={<ViewFilterOnlyIcon size={14} />}
                  onSelect={() => setArchivedFilter('only')}
                >
                  仅显示已归档
                </MenuItem>
              </Dropdown>
              {onRefreshWorkspaces !== undefined && (
                <IconButton
                  label="刷新工作区与会话"
                  className="w-8 h-8"
                  onClick={() => {
                    triggerHaptic('selection');
                    onRefreshWorkspaces();
                  }}
                >
                  <RefreshIcon size={13} />
                </IconButton>
              )}
            </div>
          </div>
          {workspaces.length === 0 && (
            <div className="px-2 py-2.5 rounded-lg bg-surface hairline border-border-hairline space-y-2">
              <Text tone="tertiary" size="xs" className="block">
                暂未获取到远端工作区与会话列表
              </Text>
              {onRefreshWorkspaces !== undefined && (
                <Button variant="outline" size="sm" className="w-full min-h-[44px]" onClick={onRefreshWorkspaces}>
                  <RefreshIcon size={13} />
                  立即同步
                </Button>
              )}
            </div>
          )}
        </div>

        {workspaces.map((ws) => {
          /*
           * 列表只放「已经开始的会话」：
           * 草稿是本地占位（`session_draft` 只写本机待办，不碰服务端），还没有任何消息，
           * 不该占位，也不该抬高工作区后面的会话计数；发出首条消息后它被物化成真实会话才出现。
           * 已物化的空会话（`pending`）只保留当前打开的那一条，与桌面端侧栏同一口径：
           * 切走之后不再占位，不会留下一条点开也没内容的空会话。
           */
          const visibleSessions = ws.sessions.filter((item) => {
            if (item.draft === true) return false;
            if (item.pending && item.id !== selectedSessionId) return false;
            if (archivedFilter === 'hide') return !item.archived;
            if (archivedFilter === 'only') return item.archived;
            return true;
          });
          const expanded = expandedWorkspaces[ws.id] === true;
          const MAX_VISIBLE_SESSIONS = 6;
          const shownSessions =
            expanded || visibleSessions.length <= MAX_VISIBLE_SESSIONS
              ? visibleSessions
              : visibleSessions.slice(0, MAX_VISIBLE_SESSIONS);
          const hiddenCount = visibleSessions.length - shownSessions.length;
          return (
            <div key={ws.id} className="space-y-1">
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
                  onClick={() => openWorkspaceSheet(ws)}
                >
                  <MoreIcon size={14} />
                </IconButton>
                <IconButton
                  label={`在 ${ws.name} 新建会话`}
                  className="min-w-[44px] min-h-[44px]"
                  disabled={busyAction}
                  onClick={() => void handleNewDraft(ws.id)}
                >
                  <PlusIcon size={14} />
                </IconButton>
              </div>
              {shownSessions.length === 0 ? (
                <Text tone="tertiary" size="micro" className="block px-3 py-1">
                  {archivedFilter === 'only' ? '暂无已归档会话' : '暂无会话'}
                </Text>
              ) : (
                shownSessions.map((session) => (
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
                          openSessionSheet(ws, session);
                        }, 500);
                      }}
                      onPointerMove={(event) => {
                        const origin = longPressOriginRef.current;
                        if (origin === null) return;
                        if (
                          Math.abs(event.clientX - origin.x) > 8 ||
                          Math.abs(event.clientY - origin.y) > 8
                        ) {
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
                          onSelectSection('chat');
                          onCloseDrawer?.();
                        }}
                      >
                        <StateDot state={session.running ? 'ongoing' : 'idle'} />
                        <Text
                          size="sm"
                          tone={session.archived ? 'secondary' : 'primary'}
                          className="flex-1 min-w-0 truncate"
                        >
                          {session.title}
                        </Text>
                        {session.archived && <Chip className="shrink-0">已归档</Chip>}
                        {session.pinned && <PinFillIcon size={12} />}
                      </ListRow>
                    </div>
                    <IconButton
                      label={`管理会话 ${session.title}`}
                      className="min-w-[44px] min-h-[44px] shrink-0"
                      onClick={() => openSessionSheet(ws, session)}
                    >
                      <MoreIcon size={14} />
                    </IconButton>
                  </div>
                ))
              )}
              {(hiddenCount > 0 || (expanded && visibleSessions.length > MAX_VISIBLE_SESSIONS)) && (
                <Button
                  variant="ghost"
                  size="sm"
                  className="w-full min-h-[36px] text-text-tertiary"
                  onClick={() =>
                    setExpandedWorkspaces((prev) => ({ ...prev, [ws.id]: !expanded }))
                  }
                >
                  {expanded ? '收起会话' : `展开其余 ${hiddenCount} 个会话`}
                </Button>
              )}
            </div>
          );
        })}

        <div className="space-y-1.5 pt-2 hairline-t border-border-hairline">
          <div className="px-2 flex items-center justify-between">
            <Text tone="tertiary" size="micro">
              远端主机 ({profiles.length})
            </Text>
            <Button variant="ghost" size="sm" className="min-h-[44px]" onClick={onOpenConnect}>
              <PlusIcon size={14} />
              新增主机
            </Button>
          </div>
          {profiles.length > 0 && (
            <MobileProfileList
              profiles={profiles}
              activeProfileId={activeProfileId}
              switchingId={switchingId}
              onSwitch={onSwitchProfile}
              compact
            />
          )}
        </div>
      </div>

      <div className="p-2.5 hairline-t border-border-hairline">
        <MobileUpdateHint />
        <Button
          variant={section === 'settings' ? 'primary' : 'outline'}
          size="sm"
          className="w-full min-h-[44px] mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onSelectSection('settings');
            onCloseDrawer?.();
          }}
        >
          <SettingsIcon size={15} />
          设置
        </Button>
      </div>

      <MobileBottomSheet
        open={actionTarget !== null}
        onClose={() => setActionTarget(null)}
        title={actionTarget?.session.title ?? '会话操作'}
      >
        {actionError !== null && (
          <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={actionError} />
        )}
        <div className="space-y-3 pb-2">
          <div className="flex items-center gap-2">
            <Input
              value={renameText}
              onChange={(event) => setRenameText(event.target.value)}
              placeholder="输入新的会话标题"
              className="flex-1 min-w-0 min-h-[48px]"
            />
            <Button
              variant="primary"
              size="md"
              className="shrink-0 min-h-[48px] mobile-pressable"
              disabled={busyAction || renameText.trim().length === 0}
              onClick={() => void handleRename()}
            >
              <EditIcon size={14} />
              重命名
            </Button>
          </div>
          <Button
            variant="outline"
            size="md"
            className="w-full min-h-[48px] mobile-pressable"
            disabled={busyAction}
            onClick={() => void handleTogglePin()}
          >
            <PinIcon size={14} />
            {actionTarget?.session.pinned ? '取消置顶' : '置顶会话'}
          </Button>
          <Button
            variant={actionTarget?.session.archived ? 'outline' : 'danger'}
            size="md"
            className="w-full min-h-[48px] mobile-pressable"
            disabled={busyAction}
            onClick={() => void handleToggleArchive()}
          >
            <ArchiveIcon size={14} />
            {actionTarget?.session.archived ? '取消归档' : '归档会话'}
          </Button>
        </div>
      </MobileBottomSheet>

      <MobileBottomSheet
        open={workspaceAction !== null}
        onClose={() => setWorkspaceAction(null)}
        title={workspaceAction?.name ?? '工作区操作'}
      >
        {actionError !== null && (
          <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={actionError} />
        )}
        <div className="space-y-3 pb-2">
          <Text tone="secondary" size="xs" className="block">
            移除只是把它从列表里拿掉，磁盘上的文件和远端会话都会保留；需要时重新添加即可。
          </Text>
          <Button
            variant="danger"
            size="md"
            className="w-full min-h-[48px] mobile-pressable"
            disabled={busyAction}
            onClick={() => void handleRemoveWorkspace()}
          >
            <CloseIcon size={14} />
            移除工作区
          </Button>
        </div>
      </MobileBottomSheet>
    </div>
  );
};
