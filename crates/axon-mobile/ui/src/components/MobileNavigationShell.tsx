import React, { useRef } from 'react';
import type { ConnectionSnapshot } from '@axon/ui-core/connectionTypes';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import type { SessionItem, WorkspaceItem } from '@axon/ui-core/types';
import { SessionSearchModal } from '@axon/ui-core/components/SessionSearchModal';
import { Button, IconButton } from '@axon/ui-core/components/ui/controls';
import { StateDot, Text, type StateDotState } from '@axon/ui-core/components/ui/surfaces';
import { useFocusTrap } from '@axon/ui-core/components/ui/useFocusTrap';
import {
  ChartIcon,
  ChecklistIcon,
  ClockIcon,
  DatabaseIcon,
  IconPanelLeft,
  PlusIcon,
  SearchIcon,
  SettingsIcon,
  ViewFilterAllIcon,
} from '@axon/ui-core/icons';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileHostSheet } from './MobileHostSheet';
import { MobileUpdateHint } from './MobileUpdateHint';
import {
  MobileNavDrawer,
  type MobileNavDrawerProps,
  type MobileNavSection,
} from './MobileNavDrawer';

export interface MobileMediumRailProps {
  section: MobileNavSection;
  statusDot: StateDotState;
  onToggleDrawer: () => void;
  onGoHome: () => void;
  onOpenSearch: () => void;
  onOpenHostSheet: () => void;
  onOpenConnect: () => void;
  onSelectSection: (section: MobileNavSection) => void;
}

const RAIL_NAV_ITEMS: ReadonlyArray<{
  id: Exclude<MobileNavSection, 'settings'>;
  label: string;
  icon: React.ReactNode;
}> = [
  { id: 'chat', label: '对话', icon: <ViewFilterAllIcon size={18} /> },
  { id: 'automation', label: '自动化任务', icon: <ClockIcon size={18} /> },
  { id: 'goals', label: '目标看板', icon: <ChecklistIcon size={18} /> },
  { id: 'memory', label: '长期记忆', icon: <DatabaseIcon size={18} /> },
  { id: 'usage', label: '用量统计', icon: <ChartIcon size={18} /> },
];

/** 中屏与收轨态 56px 全功能图标轨：覆盖全部主导航、全局搜索、主机连接状态与设置。 */
export const MobileMediumRail: React.FC<MobileMediumRailProps> = ({
  section,
  statusDot,
  onToggleDrawer,
  onGoHome,
  onOpenSearch,
  onOpenHostSheet,
  onOpenConnect,
  onSelectSection,
}) => (
  <aside className="w-14 shrink-0 h-full bg-sidebar hairline-r border-border-hairline flex flex-col items-center py-2.5 gap-1.5">
    <IconButton
      label="展开工作区导航"
      className="min-w-[44px] min-h-[44px] mobile-pressable"
      onClick={() => {
        triggerHaptic('selection');
        onToggleDrawer();
      }}
    >
      <IconPanelLeft size={18} />
    </IconButton>

    <IconButton
      label="搜索会话"
      className="min-w-[44px] min-h-[44px] mobile-pressable"
      onClick={() => {
        triggerHaptic('selection');
        onOpenSearch();
      }}
    >
      <SearchIcon size={18} />
    </IconButton>

    <div className="w-6 h-hairline bg-border-hairline my-0.5" />

    {RAIL_NAV_ITEMS.map((item) => {
      const active = section === item.id;
      return (
        <IconButton
          key={item.id}
          label={item.label}
          aria-current={active ? 'page' : undefined}
          className={`min-w-[44px] min-h-[44px] mobile-pressable ${
            active ? 'bg-surface shadow-lift text-text-primary hairline border-border-hairline' : ''
          }`}
          onClick={() => {
            triggerHaptic('selection');
            onSelectSection(item.id);
            if (item.id === 'chat') onGoHome();
          }}
        >
          {item.icon}
        </IconButton>
      );
    })}

    <div className="mt-auto flex flex-col items-center gap-1.5">
      <IconButton
        label="主机连接状态"
        className="min-w-[44px] min-h-[44px] mobile-pressable"
        onClick={() => {
          triggerHaptic('selection');
          onOpenHostSheet();
        }}
      >
        <StateDot state={statusDot} />
      </IconButton>
      <IconButton
        label="新增远端主机"
        className="min-w-[44px] min-h-[44px] mobile-pressable"
        onClick={onOpenConnect}
      >
        <PlusIcon size={18} />
      </IconButton>
      <MobileUpdateHint compact />
      <IconButton
        label="设置"
        aria-current={section === 'settings' ? 'page' : undefined}
        className={`min-w-[44px] min-h-[44px] mobile-pressable ${
          section === 'settings'
            ? 'bg-surface shadow-lift text-text-primary hairline border-border-hairline'
            : ''
        }`}
        onClick={() => {
          triggerHaptic('selection');
          onSelectSection('settings');
        }}
      >
        <SettingsIcon size={18} />
      </IconButton>
    </div>
  </aside>
);

export interface MobileDrawerOverlayProps {
  open: boolean;
  /** 跟手滑动时的实时 X 偏移（-290 ~ 0），非空时禁用 CSS 过渡实现 1:1 跟手。 */
  dragOffsetX?: number | null;
  onClose: () => void;
  drawerProps: MobileNavDrawerProps;
}

const DRAWER_WIDTH_PX = 290;

/** 小屏与中屏滑出式导航抽屉与遮罩。 */
export const MobileDrawerOverlay: React.FC<MobileDrawerOverlayProps> = ({
  open,
  dragOffsetX = null,
  onClose,
  drawerProps,
}) => {
  const drawerAsideRef = useRef<HTMLElement | null>(null);
  useFocusTrap(drawerAsideRef, open);
  const dragging = dragOffsetX !== null;
  const visible = open || dragging;
  const clampedOffset = dragging ? Math.max(-DRAWER_WIDTH_PX, Math.min(0, dragOffsetX)) : null;
  const backdropOpacity = clampedOffset !== null
    ? Math.max(0, Math.min(1, (DRAWER_WIDTH_PX + clampedOffset) / DRAWER_WIDTH_PX))
    : open
      ? 1
      : 0;

  return (
    <div
      aria-hidden={!visible}
      inert={!visible}
      style={{ height: 'var(--app-viewport-height, 100dvh)' }}
      className={`fixed inset-x-0 top-0 z-40 flex ${visible ? '' : 'pointer-events-none'}`}
    >
      <div
        className="mobile-backdrop fixed inset-x-0 top-0 bg-scrim"
        style={{
          height: 'var(--app-viewport-height, 100dvh)',
          opacity: backdropOpacity,
          transition: dragging ? 'none' : undefined,
        }}
        onClick={onClose}
        aria-hidden="true"
      />
      <aside
        ref={drawerAsideRef}
        role={open ? 'dialog' : undefined}
        aria-modal={open ? true : undefined}
        aria-label="工作区与导航"
        tabIndex={-1}
        style={{
          paddingTop: 'var(--safe-top)',
          paddingBottom: 'var(--effective-safe-bottom, var(--safe-bottom))',
          paddingLeft: 'var(--safe-left)',
          transform: clampedOffset !== null ? `translate3d(${clampedOffset}px, 0, 0)` : undefined,
          transition: dragging ? 'none' : undefined,
        }}
        className={`mobile-drawer-panel relative z-10 w-[290px] max-w-[85vw] h-full bg-sidebar shadow-panel focus:outline-none ${
          clampedOffset !== null ? '' : open ? 'translate-x-0' : '-translate-x-full'
        }`}
      >
        <MobileNavDrawer {...drawerProps} onCloseDrawer={onClose} />
      </aside>
    </div>
  );
};

export interface DeepLinkTargetDto {
  sessionId: string;
}

export interface SharedPayloadDto {
  kind: string;
  text?: string | null;
  name?: string | null;
  dataBase64?: string | null;
}

export interface LocalNoticePayload {
  title: string;
  body: string;
  sessionId: string;
}

export const MOBILE_SECTION_TITLE: Record<Exclude<MobileNavSection, 'chat'>, string> = {
  automation: '自动化任务',
  goals: '目标看板',
  memory: '长期记忆',
  usage: '用量统计',
  settings: '设置',
};

export const selectionOf = (ws: WorkspaceItem, session: SessionItem): SessionSelection => ({
  workspaceId: ws.id,
  workspacePath: ws.path,
  sessionId: session.id,
  destination: session.destination,
  title: session.title,
  channel: session.channel,
  pending: session.pending,
  draft: session.draft,
});

export const findSessionIn = (
  workspaces: WorkspaceItem[],
  sessionId: string,
): { ws: WorkspaceItem; session: SessionItem } | null => {
  for (const ws of workspaces) {
    const found = ws.sessions.find((item) => item.id === sessionId);
    if (found !== undefined) return { ws, session: found };
  }
  return null;
};

export const MobileLocalNoticeBanner: React.FC<{
  notice: LocalNoticePayload;
  onOpenSession: (sessionId: string) => void;
  onDismiss: () => void;
}> = ({ notice, onOpenSession, onDismiss }) => (
  <div className="flex items-center justify-between gap-2 px-3 py-2 rounded-lg bg-surface hairline border-border-hairline">
    <button
      type="button"
      className="flex-1 min-w-0 text-left min-h-[44px] mobile-pressable"
      onClick={() => {
        const sid = notice.sessionId;
        onDismiss();
        if (sid.trim().length > 0) onOpenSession(sid.trim());
      }}
    >
      <Text size="xs" strong className="block truncate">
        {notice.title}
      </Text>
      <Text tone="secondary" size="micro" className="block truncate">
        {notice.body}
      </Text>
    </button>
    <Button variant="ghost" size="sm" className="min-h-[44px]" onClick={onDismiss}>
      关闭
    </Button>
  </div>
);

export interface MobileWorkspaceOverlaysProps {
  hostSheetOpen: boolean;
  onCloseHostSheet: () => void;
  snapshot: ConnectionSnapshot | null;
  busy: boolean;
  switchingId: string | null;
  onRetryProbe: () => void;
  onSwitchProfile: (profileId: string) => void;
  onOpenConnect: () => void;
  searchOpen: boolean;
  onCloseSearch: () => void;
  workspaces: WorkspaceItem[];
  selectedSessionId: string | null;
  onSelectSession: (ws: WorkspaceItem, session: SessionItem) => void;
  onCreateNew: () => void;
}

/** 移动端主机档案底部表单与全局会话搜索弹窗组合。 */
export const MobileWorkspaceOverlays: React.FC<MobileWorkspaceOverlaysProps> = ({
  hostSheetOpen,
  onCloseHostSheet,
  snapshot,
  busy,
  switchingId,
  onRetryProbe,
  onSwitchProfile,
  onOpenConnect,
  searchOpen,
  onCloseSearch,
  workspaces,
  selectedSessionId,
  onSelectSession,
  onCreateNew,
}) => (
  <>
    <MobileHostSheet
      open={hostSheetOpen}
      onClose={onCloseHostSheet}
      snapshot={snapshot}
      busy={busy}
      switchingId={switchingId}
      onRetryProbe={onRetryProbe}
      onSwitchProfile={onSwitchProfile}
      onOpenConnect={onOpenConnect}
    />
    <SessionSearchModal
      open={searchOpen}
      onClose={onCloseSearch}
      workspaces={workspaces}
      selectedSessionId={selectedSessionId}
      onSelectSession={onSelectSession}
      onCreateNew={onCreateNew}
    />
  </>
);
