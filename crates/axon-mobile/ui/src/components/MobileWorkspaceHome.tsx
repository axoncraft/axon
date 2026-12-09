import React, { useCallback, useRef, useState } from 'react';
import { loadConnectionState, switchProfile } from '@axon/ui-core/connectionState';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import * as ipc from '@axon/ui-core/ipc';
import { useWorkspacesFeed } from '@axon/ui-core/useWorkspacesFeed';
import { resolveEnterSubmits, useEnterToSendMode } from '../layout/enterToSendPref';
import { dispatchMobileBack, triggerHaptic } from '../layout/nativeBridge';
import { useMobileShortcuts } from '../layout/useMobileShortcuts';
import {
  resolveViewportState,
  type ViewportState,
} from '../layout/windowClass';
import type { MobileConversationMeta } from './MobileConversationView';
import { sameMobileConversationMeta } from './mobileTopBarEntries';
import { type MobileNavSection } from './MobileNavDrawer';
import { MobileWorkspaceLayout } from './MobileWorkspaceLayout';
import { useMobileWorkspaceLifecycle } from './useMobileWorkspaceLifecycle';

export type { MobileWorkspaceHomeProps } from './mobileWorkspaceHomeTypes';
import type { MobileWorkspaceHomeProps } from './mobileWorkspaceHomeTypes';

/** 移动端原生体验主工作台（协调会话状态、视口安全区、全局快捷键与外壳布局）。 */
export const MobileWorkspaceHome: React.FC<MobileWorkspaceHomeProps> = ({
  fact,
  windowClass,
  viewportState,
  viewportInsets,
  onOpenConnect,
}) => {
  const effectiveViewport: ViewportState = viewportState ?? resolveViewportState({
    width: typeof window !== 'undefined' ? window.innerWidth : 412,
    height: typeof window !== 'undefined' ? window.innerHeight : 915,
  });
  const [section, setSection] = useState<MobileNavSection>('chat');
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [hostSheetOpen, setHostSheetOpen] = useState(false);
  const [incomingCall, setIncomingCall] = useState(false);
  /** 会话视图把「开始语音」挂进来，顶栏电话键用它触发同一条链路。 */
  const voiceStartRef = useRef<(() => void) | null>(null);
  const voiceStopRef = useRef<(() => void) | null>(null);
  const [searchOpen, setSearchOpen] = useState(false);
  const [activeInspector, setActiveInspector] = useState<'goals' | 'subagents' | 'jobs' | null>(null);
  const goalsOpen = activeInspector === 'goals';
  const subagentsOpen = activeInspector === 'subagents';
  const jobsOpen = activeInspector === 'jobs';
  const setGoalsOpen = (next: boolean): void => {
    setActiveInspector((prev) => (next ? 'goals' : prev === 'goals' ? null : prev));
  };
  const setSubagentsOpen = (next: boolean): void => {
    setActiveInspector((prev) => (next ? 'subagents' : prev === 'subagents' ? null : prev));
  };
  const setJobsOpen = (next: boolean): void => {
    setActiveInspector((prev) => (next ? 'jobs' : prev === 'jobs' ? null : prev));
  };
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [enterToSendMode] = useEnterToSendMode();
  const [selection, setSelection] = useState<SessionSelection | null>(null);
  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [configRevision, setConfigRevision] = useState(0);
  const [chatMeta, setChatMeta] = useState<MobileConversationMeta>({
    modelLabel: '',
    working: false,
    inSessionDetail: false,
    goalCount: 0,
    goalRunningCount: 0,
    subagentCount: 0,
    subagentRunningCount: 0,
    jobCount: 0,
    jobRunningCount: 0,
  });
  const handleChatMetaChange = useCallback((next: MobileConversationMeta) => {
    setChatMeta((previous) => (sameMobileConversationMeta(previous, next) ? previous : next));
  }, []);

  const snapshot = fact.snapshot;
  const health = snapshot?.health;
  const isConnected = snapshot !== null && health?.dot === 'done';

  const { imeComposing, gestureLeft, navMode } = viewportInsets ?? {
    keyboardInset: 0,
    keyboardVisible: false,
    imeComposing: false,
    gestureLeft: 0,
    navMode: 'unknown' as const,
  };
  const { workspaces, setWorkspaces, retry: retryWorkspaces } = useWorkspacesFeed({
    connected: () => isConnected,
    refreshOn: `${isConnected ? '1' : '0'}:${snapshot?.activeId ?? ''}:${selection?.sessionId ?? ''}`,
    intervalMs: isConnected ? 15000 : 0,
  });

  React.useEffect(() => {
    if (windowClass === 'expanded') setDrawerOpen(false);
  }, [windowClass]);

  const lifecycle = useMobileWorkspaceLifecycle({
    snapshot,
    factBusy: fact.busy,
    isConnected,
    section,
    setSection,
    selection,
    setSelection,
    workspaces,
    setWorkspaces,
    retryWorkspaces,
    drawerOpen,
    setDrawerOpen,
    searchOpen,
    setSearchOpen,
    inSessionDetail: section === 'chat' && isConnected && chatMeta.inSessionDetail,
    configRevision,
    onSidebarCollapsedLoaded: setSidebarCollapsed,
  });

  const handleToggleSidebar = (): void => {
    setSidebarCollapsed((prev) => {
      const next = !prev;
      void ipc.desktopSetSidebarCollapsed(next).catch(() => {});
      return next;
    });
  };

  const enterSubmits = resolveEnterSubmits(
    enterToSendMode,
    effectiveViewport.hasPhysicalKeyboard,
  );

  const handleSwitchProfile = async (profileId: string): Promise<void> => {
    setSwitchingId(profileId);
    setSelection(null);
    triggerHaptic('selection');
    try {
      await switchProfile(profileId);
      await loadConnectionState();
      void retryWorkspaces();
      setConfigRevision((value) => value + 1);
      setHostSheetOpen(false);
    } finally {
      setSwitchingId(null);
    }
  };

  useMobileShortcuts(imeComposing, (action) => {
    switch (action) {
      case 'new-draft':
        void lifecycle.handleCreateDraft();
        break;
      case 'open-search':
        setSearchOpen(true);
        break;
      case 'escape': {
        const active = document.activeElement;
        if (
          active instanceof HTMLElement &&
          active.closest('input, textarea, [contenteditable]') !== null
        ) {
          return;
        }
        dispatchMobileBack();
        break;
      }
      case 'toggle-nav':
        if (windowClass === 'expanded') handleToggleSidebar();
        else setDrawerOpen((value) => !value);
        break;
      case 'section-chat':
        setSection('chat');
        break;
      case 'section-goals':
        setSection('goals');
        break;
      case 'section-memory':
        setSection('memory');
        break;
      case 'section-usage':
        setSection('usage');
        break;
      case 'section-automation':
        setSection('automation');
        break;
      case 'section-settings':
        setSection('settings');
        break;
    }
  });

  return (
    <MobileWorkspaceLayout
      windowClass={windowClass}
      viewportState={effectiveViewport}
      gestureLeft={gestureLeft}
      navMode={navMode}
      snapshot={snapshot}
      factBusy={fact.busy}
      factError={fact.error}
      isConnected={isConnected}
      section={section}
      onSelectSection={setSection}
      selection={selection}
      onSelectSelection={setSelection}
      workspaces={workspaces}
      activeWorkspace={lifecycle.activeWorkspace}
      onWorkspacesUpdated={setWorkspaces}
      onRetryWorkspaces={() => void retryWorkspaces()}
      drawerOpen={drawerOpen}
      onSetDrawerOpen={setDrawerOpen}
      sidebarCollapsed={sidebarCollapsed}
      onToggleSidebar={handleToggleSidebar}
      enterSubmits={enterSubmits}
      hostSheetOpen={hostSheetOpen}
      onSetHostSheetOpen={setHostSheetOpen}
      incomingCall={incomingCall}
      onSetIncomingCall={setIncomingCall}
      voiceStartRef={voiceStartRef}
      voiceStopRef={voiceStopRef}
      sessionReloadRef={lifecycle.sessionReloadRef}
      searchOpen={searchOpen}
      onSetSearchOpen={setSearchOpen}
      goalsOpen={goalsOpen}
      onSetGoalsOpen={setGoalsOpen}
      subagentsOpen={subagentsOpen}
      onSetSubagentsOpen={setSubagentsOpen}
      jobsOpen={jobsOpen}
      onSetJobsOpen={setJobsOpen}
      chatMeta={chatMeta}
      onChatMetaChange={handleChatMetaChange}
      configRevision={configRevision}
      onBumpConfigRevision={() => setConfigRevision((value) => value + 1)}
      switchingId={switchingId}
      onSwitchProfile={(id) => void handleSwitchProfile(id)}
      onOpenConnect={onOpenConnect}
      theme={lifecycle.theme}
      onToggleTheme={() => void lifecycle.toggleTheme()}
      notificationsEnabled={lifecycle.notificationsEnabled}
      onToggleNotifications={() => void lifecycle.toggleNotifications()}
      personaName={lifecycle.personaName}
      userName={lifecycle.userName}
      portraitUrl={lifecycle.portraitUrl}
      userAvatarUrl={lifecycle.userAvatarUrl}
      originBar={lifecycle.originBar}
      actionNotice={lifecycle.actionNotice}
      localNotice={lifecycle.localNotice}
      onDismissLocalNotice={lifecycle.dismissLocalNotice}
      onOpenSessionById={lifecycle.openSessionById}
      onCreateDraft={() => void lifecycle.handleCreateDraft()}
      incomingShareText={lifecycle.incomingShareText}
      onClearIncomingShareText={lifecycle.clearIncomingShareText}
      incomingShareAttachment={lifecycle.incomingShareAttachment}
      onClearIncomingShareAttachment={lifecycle.clearIncomingShareAttachment}
    />
  );
};
