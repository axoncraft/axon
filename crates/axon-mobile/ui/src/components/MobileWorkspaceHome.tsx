import React, { useCallback, useRef, useState } from 'react';
import { loadConnectionState, switchProfile } from '@axon/ui-core/connectionState';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import * as ipc from '@axon/ui-core/ipc';
import type { SettingsSection } from '@axon/ui-core/types';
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
import { resetCallControlState } from './callControlStore';
import { resetCallStream } from './callStream';
import { useMobileIslandEnabled } from './mobileIslandPrefs';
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
  const [partnerSheetOpen, setPartnerSheetOpen] = useState(false);
  const [incomingCall, setIncomingCall] = useState(false);
  const [callMinimized, setCallMinimized] = useState(false);
  const [pendingSettingsSection, setPendingSettingsSection] = useState<SettingsSection | null>(null);
  const [islandEnabled, setIslandEnabled] = useMobileIslandEnabled();
  /** 会话视图把「开始语音」「收线」「文字插话」挂进来，顶栏、微岛与通话页共用同一条链路。 */
  const voiceStartRef = useRef<(() => void) | null>(null);
  const voiceStopRef = useRef<(() => void) | null>(null);
  const textSubmitRef = useRef<((text: string) => void) | null>(null);
  const pendingVoiceStartRef = useRef(false);

  const handleOpenCallOverlayOnly = useCallback(() => {
    resetCallStream();
    resetCallControlState();
    setCallMinimized(false);
    setIncomingCall(true);
  }, []);

  const handleStartVoiceCall = useCallback(() => {
    resetCallStream();
    resetCallControlState();
    setCallMinimized(false);
    setIncomingCall(true);
    if (voiceStartRef.current !== null) {
      pendingVoiceStartRef.current = false;
      voiceStartRef.current();
      return;
    }
    // 跨页起呼且对话视图尚未挂载：切到 chat 后在 voiceStartHook 就绪瞬间确定性触发，消除固定延迟竞态。
    pendingVoiceStartRef.current = true;
    setSection('chat');
  }, []);

  const handleVoiceStartReady = useCallback(() => {
    if (!pendingVoiceStartRef.current) return;
    const starter = voiceStartRef.current;
    if (starter === null) return;
    pendingVoiceStartRef.current = false;
    queueMicrotask(starter);
  }, []);

  const handleHangupCall = useCallback(() => {
    pendingVoiceStartRef.current = false;
    setIncomingCall(false);
    setCallMinimized(false);
    resetCallStream();
    resetCallControlState();
    voiceStopRef.current?.();
  }, []);

  const handleMinimizeCall = useCallback(() => setCallMinimized(true), []);
  const handleRestoreCall = useCallback(() => setCallMinimized(false), []);
  const handleConsumePendingSettingsSection = useCallback(
    () => setPendingSettingsSection(null),
    [],
  );
  const handleBumpConfigRevision = useCallback(() => {
    setConfigRevision((value) => value + 1);
  }, []);
  const handleSetIslandEnabled = useCallback(
    (next: boolean) => {
      setIslandEnabled(next);
      if (!next) {
        setCallMinimized(false);
      }
    },
    [setIslandEnabled],
  );

  const handleOpenPersonaSettings = useCallback(() => {
    setPendingSettingsSection('soul');
    setSection('settings');
  }, []);

  // 无论用户在「设置 › 系统设置」还是伙伴底单关闭随身微岛，若有通话被最小化立即还原全屏，杜绝无界面僵尸通话。
  React.useEffect(() => {
    if (!islandEnabled && callMinimized) {
      setCallMinimized(false);
    }
  }, [islandEnabled, callMinimized]);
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
    writable: true,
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
    onStartVoiceCall: handleStartVoiceCall,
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
    if (incomingCall) {
      handleHangupCall();
    }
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
      partnerSheetOpen={partnerSheetOpen}
      onSetPartnerSheetOpen={setPartnerSheetOpen}
      incomingCall={incomingCall}
      callMinimized={callMinimized}
      onStartVoiceCall={handleStartVoiceCall}
      onOpenCallOverlayOnly={handleOpenCallOverlayOnly}
      onMinimizeCall={handleMinimizeCall}
      onRestoreCall={handleRestoreCall}
      onHangupCall={handleHangupCall}
      islandEnabled={islandEnabled}
      onSetIslandEnabled={handleSetIslandEnabled}
      voiceStartRef={voiceStartRef}
      onVoiceStartReady={handleVoiceStartReady}
      voiceStopRef={voiceStopRef}
      textSubmitRef={textSubmitRef}
      sessionReloadRef={lifecycle.sessionReloadRef}
      pendingSettingsSection={pendingSettingsSection}
      onConsumePendingSettingsSection={handleConsumePendingSettingsSection}
      onOpenPersonaSettings={handleOpenPersonaSettings}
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
      onBumpConfigRevision={handleBumpConfigRevision}
      switchingId={switchingId}
      onSwitchProfile={(id) => void handleSwitchProfile(id)}
      onOpenConnect={onOpenConnect}
      theme={lifecycle.theme}
      onToggleTheme={() => void lifecycle.toggleTheme()}
      notificationsEnabled={lifecycle.notificationsEnabled}
      onToggleNotifications={() => void lifecycle.toggleNotifications()}
      personaName={lifecycle.personaName}
      personaRole={lifecycle.personaRole}
      personaReady={lifecycle.personaReady}
      personaVisuals={lifecycle.personaVisuals}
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
      incomingShareSource={lifecycle.incomingShareSource}
      onStageShareText={lifecycle.stageShareText}
      onClearIncomingShareText={lifecycle.clearIncomingShareText}
      incomingShareAttachment={lifecycle.incomingShareAttachment}
      onClearIncomingShareAttachment={lifecycle.clearIncomingShareAttachment}
    />
  );
};
