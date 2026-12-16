import React, { useCallback, useMemo, useState } from 'react';
import type { ProfileView } from '@axon/ui-core/connectionTypes';
import * as ipc from '@axon/ui-core/ipc';
import type { PersonaVisualBundle } from '@axon/ui-core/personaAssets';
import type { SessionItem, WorkspaceItem } from '@axon/ui-core/types';
import { Button, IconButton, Input } from '@axon/ui-core/components/ui/controls';
import { Banner, ListRow, Text } from '@axon/ui-core/components/ui/surfaces';
import { ViewOptionsMenu, type ArchivedFilter } from '@axon/ui-core/components/ViewOptionsMenu';
import { useGroupMode } from '@axon/ui-core/sessionGrouping';
import { MobileBottomSheet } from './MobileBottomSheet';
import { MobilePartnerRow } from './MobilePartnerSheet';
import { MobileProfileList } from './MobileProfileList';
import { MobileSessionList, filterMobileWorkspaces } from './MobileSessionList';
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
  IconCompose,
  PinIcon,
  PlusIcon,
  RefreshIcon,
  SearchIcon,
  SettingsIcon,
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
  /** 当前界面上正在实时运行中的会话标识（用于补足快照刷新间隔）。 */
  liveRunningSessionId?: string | null;
  onSelectSession: (workspace: WorkspaceItem, session: SessionItem) => void;
  onWorkspacesUpdated: (workspaces: WorkspaceItem[]) => void;
  onRefreshWorkspaces?: () => void;
  onCloseDrawer?: () => void;
  personaName?: string;
  personaRole?: string;
  personaReady?: boolean;
  personaVisuals?: PersonaVisualBundle;
  onOpenPartnerSheet?: () => void;
  /** 抽屉当前是否处于屏幕可见态；收起时冻结离屏头像定时器。 */
  drawerActive?: boolean;
}

const SECTION_ITEMS: Array<{ id: MobileNavSection; label: string; icon: React.ReactNode }> = [
  { id: 'chat', label: '新对话', icon: <IconCompose size={15} /> },
  { id: 'automation', label: '自动化任务', icon: <ClockIcon size={15} /> },
  { id: 'goals', label: '目标', icon: <ChecklistIcon size={15} /> },
  { id: 'memory', label: '记忆', icon: <DatabaseIcon size={15} /> },
  { id: 'usage', label: '用量', icon: <ChartIcon size={15} /> },
];

export const MobileNavDrawer: React.FC<MobileNavDrawerProps> = React.memo(({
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
  liveRunningSessionId = null,
  onSelectSession,
  onWorkspacesUpdated,
  onRefreshWorkspaces,
  onCloseDrawer,
  personaName = 'Axon',
  personaRole = '',
  personaReady = false,
  personaVisuals,
  onOpenPartnerSheet,
  drawerActive = true,
}) => {
  const [actionTarget, setActionTarget] = useState<{ ws: WorkspaceItem; session: SessionItem } | null>(null);
  const [renameText, setRenameText] = useState('');
  const [busyAction, setBusyAction] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [workspaceAction, setWorkspaceAction] = useState<WorkspaceItem | null>(null);
  const [groupBy, setGroupBy] = useGroupMode();
  const [archivedFilter, setArchivedFilter] = useState<ArchivedFilter>('hide');

  const filteredWorkspaces = useMemo(
    () => filterMobileWorkspaces(workspaces, archivedFilter, selectedSessionId),
    [workspaces, archivedFilter, selectedSessionId],
  );

  const totalVisibleSessions = useMemo(
    () => filteredWorkspaces.reduce((sum, ws) => sum + ws.sessions.length, 0),
    [filteredWorkspaces],
  );

  const sectionTitle =
    groupBy === 'status'
      ? `会话状态 (${totalVisibleSessions})`
      : groupBy === 'flat'
        ? `会话 (${totalVisibleSessions})`
        : `工作区与会话 (${workspaces.length})`;

  const openSessionSheet = useCallback((ws: WorkspaceItem, session: SessionItem): void => {
    triggerHaptic('long_press');
    setActionError(null);
    setRenameText(session.title);
    setActionTarget({ ws, session });
  }, []);

  const handleNewDraft = useCallback(
    async (workspaceId: string): Promise<void> => {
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
    },
    [onWorkspacesUpdated, onSelectSession, onCloseDrawer],
  );

  const handleSelectSessionFromList = useCallback(
    (ws: WorkspaceItem, session: SessionItem): void => {
      onSelectSession(ws, session);
      onSelectSection('chat');
      onCloseDrawer?.();
    },
    [onSelectSession, onSelectSection, onCloseDrawer],
  );

  const handleNewDraftFromList = useCallback(
    (workspaceId: string): void => {
      void handleNewDraft(workspaceId);
    },
    [handleNewDraft],
  );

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
  const openWorkspaceSheet = useCallback((ws: WorkspaceItem): void => {
    triggerHaptic('long_press');
    setActionError(null);
    setWorkspaceAction(ws);
  }, []);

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
              {sectionTitle}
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
              <ViewOptionsMenu
                groupBy={groupBy}
                archivedFilter={archivedFilter}
                onGroupPick={setGroupBy}
                onArchivedPick={setArchivedFilter}
                triggerClassName="w-8 h-8"
                iconSize={13}
                highlightActive
                closeOnSelect
              />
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

        <MobileSessionList
          groupBy={groupBy}
          archivedFilter={archivedFilter}
          workspaces={filteredWorkspaces}
          selectedSessionId={selectedSessionId}
          liveRunningSessionId={liveRunningSessionId}
          busyAction={busyAction}
          onSelectSession={handleSelectSessionFromList}
          onOpenSessionSheet={openSessionSheet}
          onOpenWorkspaceSheet={openWorkspaceSheet}
          onNewDraft={handleNewDraftFromList}
        />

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
        {personaVisuals !== undefined && onOpenPartnerSheet !== undefined && (
          <MobilePartnerRow
            personaName={personaName}
            personaRole={personaRole}
            personaReady={personaReady}
            visuals={personaVisuals}
            active={drawerActive}
            onClick={() => {
              onCloseDrawer?.();
              onOpenPartnerSheet();
            }}
          />
        )}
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
});
