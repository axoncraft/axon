import React, { useCallback, useMemo, useRef } from 'react';
import { retryProbe } from '@axon/ui-core/connectionState';
import type { ProfileView } from '@axon/ui-core/connectionTypes';
import type { SessionItem, WorkspaceItem } from '@axon/ui-core/types';
import { SessionOriginBar } from '@axon/ui-core/components/conversation/SessionOriginBar';
import { Banner, LoadingState } from '@axon/ui-core/components/ui/surfaces';
import { AlertCircleIcon } from '@axon/ui-core/icons';
import { MobileNavDrawer } from './MobileNavDrawer';
import {
  MOBILE_SECTION_TITLE,
  MobileDrawerOverlay,
  MobileLocalNoticeBanner,
  MobileMediumRail,
  MobileWorkspaceOverlays,
  selectionOf,
  type MobileDrawerDragHandle,
} from './MobileNavigationShell';
import { MobileOfflinePanel } from './MobileOfflinePanel';
import { MobileTopBar } from './MobileTopBar';
import { MobileIncomingCall } from './MobileIncomingCall';
import { MobileCompanionIsland } from './MobileCompanionIsland';
import { MobilePartnerSheet } from './MobilePartnerSheet';
import { MobileUpdatePrompt } from './MobileUpdateHint';
import { summarizePendingQuestions } from './mobileIslandModel';
import type { MobileWorkspaceLayoutProps } from './mobileWorkspaceLayoutTypes';
import { useDrawerSwipe } from './useDrawerSwipe';
import { MobileWorkspaceSectionHost } from './MobileWorkspaceSectionHost';

export type { MobileWorkspaceLayoutProps } from './mobileWorkspaceLayoutTypes';

const EMPTY_PROFILES: ProfileView[] = [];

/** 移动工作台视觉外壳：三档侧栏/抽屉、手势边界、顶栏与浮层装配。 */
export const MobileWorkspaceLayout: React.FC<MobileWorkspaceLayoutProps> = ({
  windowClass,
  viewportState,
  gestureLeft = 0,
  navMode = 'unknown',
  snapshot,
  factBusy,
  factError,
  isConnected,
  section,
  onSelectSection,
  selection,
  onSelectSelection,
  workspaces,
  activeWorkspace,
  onWorkspacesUpdated,
  onRetryWorkspaces,
  drawerOpen,
  onSetDrawerOpen,
  sidebarCollapsed,
  onToggleSidebar,
  enterSubmits,
  hostSheetOpen,
  onSetHostSheetOpen,
  partnerSheetOpen,
  onSetPartnerSheetOpen,
  incomingCall,
  callMinimized,
  onStartVoiceCall,
  onOpenCallOverlayOnly,
  onMinimizeCall,
  onRestoreCall,
  onHangupCall,
  islandEnabled,
  onSetIslandEnabled,
  voiceStartRef,
  onVoiceStartReady,
  voiceStopRef,
  textSubmitRef,
  sessionReloadRef,
  pendingSettingsSection,
  onConsumePendingSettingsSection,
  onOpenPersonaSettings,
  searchOpen,
  onSetSearchOpen,
  goalsOpen,
  onSetGoalsOpen,
  subagentsOpen,
  onSetSubagentsOpen,
  jobsOpen,
  onSetJobsOpen,
  chatMeta,
  onChatMetaChange,
  configRevision,
  onBumpConfigRevision,
  switchingId,
  onSwitchProfile,
  onOpenConnect,
  theme,
  onToggleTheme,
  notificationsEnabled,
  onToggleNotifications,
  personaName,
  personaRole,
  personaReady,
  personaVisuals,
  userName,
  portraitUrl,
  userAvatarUrl,
  originBar,
  actionNotice,
  localNotice,
  onDismissLocalNotice,
  onOpenSessionById,
  onCreateDraft,
  incomingShareText,
  incomingShareSource = 'share',
  onStageShareText,
  onClearIncomingShareText,
  incomingShareAttachment,
  onClearIncomingShareAttachment,
}) => {
  const metricsOpenRef = useRef<(() => void) | null>(null);
  const goalsRefreshRef = useRef<(() => void) | null>(null);
  const memoryRefreshRef = useRef<(() => void) | null>(null);
  const drawerDragHandleRef = useRef<MobileDrawerDragHandle | null>(null);
  const shortViewport = viewportState?.shortViewport === true;
  const health = snapshot?.health;

  const handleDrawerDragOffset = useCallback((offsetX: number | null) => {
    drawerDragHandleRef.current?.applyDragOffset(offsetX);
  }, []);

  const { swipeHandlers } = useDrawerSwipe({
    windowClass,
    drawerOpen,
    navMode,
    gestureLeft,
    onSetDrawerOpen,
    onDragOffset: handleDrawerDragOffset,
  });

  const handleSelectIslandSession = useCallback(
    (ws: WorkspaceItem, session: SessionItem): void => {
      onSelectSelection(selectionOf(ws, session));
      onSelectSection('chat');
    },
    [onSelectSelection, onSelectSection],
  );

  const handleCallSubmitText = useCallback(
    (text: string): void => {
      textSubmitRef.current?.(text);
    },
    [textSubmitRef],
  );

  const handleGoHome = useCallback((): void => {
    onSelectSelection(null);
    onSelectSection('chat');
  }, [onSelectSelection, onSelectSection]);

  const handleOpenSearchFromDrawer = useCallback((): void => {
    onSetSearchOpen(true);
  }, [onSetSearchOpen]);

  const handleSelectDrawerSession = useCallback(
    (ws: WorkspaceItem, session: SessionItem): void => {
      onSelectSelection(selectionOf(ws, session));
    },
    [onSelectSelection],
  );

  const handleCloseDrawer = useCallback((): void => {
    onSetDrawerOpen(false);
  }, [onSetDrawerOpen]);

  const drawerLiveRunningSessionId =
    section === 'chat' && chatMeta.working ? (selection?.sessionId ?? null) : null;

  const handleOpenPartnerSheet = useCallback((): void => {
    onSetPartnerSheetOpen(true);
  }, [onSetPartnerSheetOpen]);

  const drawerProps = useMemo(
    () => ({
      profiles: snapshot?.profiles ?? EMPTY_PROFILES,
      activeProfileId: snapshot?.activeId ?? null,
      switchingId,
      onSwitchProfile,
      onOpenConnect,
      section,
      onSelectSection,
      onGoHome: handleGoHome,
      onOpenSearch: handleOpenSearchFromDrawer,
      onClearSelection: handleGoHome,
      workspaces,
      selectedSessionId: selection?.sessionId ?? null,
      liveRunningSessionId: drawerLiveRunningSessionId,
      onSelectSession: handleSelectDrawerSession,
      onWorkspacesUpdated,
      onRefreshWorkspaces: onRetryWorkspaces,
      personaName,
      personaRole,
      personaReady,
      personaVisuals,
      onOpenPartnerSheet: handleOpenPartnerSheet,
    }),
    [
      snapshot?.profiles,
      snapshot?.activeId,
      switchingId,
      onSwitchProfile,
      onOpenConnect,
      section,
      onSelectSection,
      handleGoHome,
      handleOpenSearchFromDrawer,
      workspaces,
      selection?.sessionId,
      drawerLiveRunningSessionId,
      handleSelectDrawerSession,
      onWorkspacesUpdated,
      onRetryWorkspaces,
      personaName,
      personaRole,
      personaReady,
      personaVisuals,
      handleOpenPartnerSheet,
    ],
  );

  const heroPending = useMemo(() => summarizePendingQuestions(workspaces), [workspaces]);
  const handleOpenHeroPending = useCallback((): void => {
    const first = heroPending.firstTarget;
    if (first === null) return;
    onSelectSelection(selectionOf(first.workspace, first.session));
    onSelectSection('chat');
  }, [heroPending, onSelectSelection, onSelectSection]);

  const isSecondarySession =
    originBar !== null ||
    (selection !== null &&
      (selection.channel === 'goal' ||
        selection.channel === 'cron' ||
        selection.channel === 'agent' ||
        selection.channel === 'subagent'));
  const autoConnecting =
    !isConnected &&
    snapshot !== null &&
    snapshot.activeId !== null &&
    snapshot.profiles.length > 0 &&
    factBusy &&
    (health?.dot === 'idle' || health?.dot === 'ongoing');

  const connectionKey = `${snapshot?.activeId ?? ''}:${isConnected ? '1' : '0'}:${configRevision}`;
  const headerTitle =
    section === 'chat'
      ? (selection?.title ?? activeWorkspace?.name ?? '新对话')
      : MOBILE_SECTION_TITLE[section];
  const headerDot =
    factBusy || (section === 'chat' && chatMeta.working) ? 'ongoing' : (health?.dot ?? 'idle');

  return (
    <div
      {...swipeHandlers}
      className="flex-1 min-h-0 flex bg-sidebar relative overflow-clip"
      style={{
        paddingTop: 'var(--safe-top)',
        paddingBottom: 'var(--effective-safe-bottom, var(--safe-bottom))',
        paddingLeft: 'var(--safe-left)',
        paddingRight: 'var(--safe-right)',
      }}
    >
      {windowClass === 'expanded' && !sidebarCollapsed && (
        <aside className="w-[280px] shrink-0 h-full bg-sidebar hairline-r border-border-hairline">
          <MobileNavDrawer {...drawerProps} />
        </aside>
      )}

      {(windowClass === 'medium' || (windowClass === 'expanded' && sidebarCollapsed)) && (
        <MobileMediumRail
          section={section}
          statusDot={headerDot}
          onToggleDrawer={
            windowClass === 'expanded' ? onToggleSidebar : () => onSetDrawerOpen((open) => !open)
          }
          onGoHome={handleGoHome}
          onOpenSearch={() => onSetSearchOpen(true)}
          onOpenHostSheet={() => onSetHostSheetOpen(true)}
          onOpenConnect={onOpenConnect}
          onSelectSection={onSelectSection}
          personaName={personaName}
          personaReady={personaReady}
          personaVisuals={personaVisuals}
          onOpenPartnerSheet={handleOpenPartnerSheet}
        />
      )}

      <main className="flex-1 min-w-0 min-h-0 flex flex-col bg-canvas">
        <MobileTopBar
          windowClass={windowClass}
          shortViewport={shortViewport}
          ultraCompact={viewportState?.ultraCompact === true}
          onToggleNav={() => {
            if (windowClass === 'expanded') onToggleSidebar();
            else onSetDrawerOpen(true);
          }}
          title={headerTitle}
          statusDot={headerDot}
          onOpenHostSheet={() => onSetHostSheetOpen(true)}
          onStartCall={incomingCall ? undefined : onStartVoiceCall}
          showBack={section === 'settings'}
          onBack={() => onSelectSection('chat')}
          showNewChat={
            section === 'chat' &&
            isConnected &&
            !isSecondarySession &&
            !(windowClass === 'expanded' && !sidebarCollapsed && !chatMeta.inSessionDetail)
          }
          showSessionBadges={section === 'chat' && isConnected}
          showRefresh={!isConnected || (section !== 'chat' && section !== 'settings')}
          inSessionDetail={section === 'chat' && isConnected && chatMeta.inSessionDetail}
          goalCount={chatMeta.goalCount}
          goalRunningCount={chatMeta.goalRunningCount}
          subagentCount={chatMeta.subagentCount}
          subagentRunningCount={chatMeta.subagentRunningCount}
          jobCount={chatMeta.jobCount}
          jobRunningCount={chatMeta.jobRunningCount}
          onOpenJobs={() => onSetJobsOpen(true)}
          onOpenMetrics={() => metricsOpenRef.current?.()}
          refreshBusy={factBusy}
          onCreateDraft={onCreateDraft}
          onOpenGoals={() => onSetGoalsOpen(true)}
          onOpenSubagents={() => onSetSubagentsOpen(true)}
          onRefresh={() => {
            void retryProbe();
            onRetryWorkspaces();
            if (isConnected && section === 'goals') {
              goalsRefreshRef.current?.();
            } else if (isConnected && section === 'memory') {
              memoryRefreshRef.current?.();
            }
          }}
          onReloadSession={() => sessionReloadRef.current?.()}
        />

        <MobileCompanionIsland
          enabled={islandEnabled}
          isConnected={isConnected}
          section={section}
          activeSessionId={selection?.draft === true ? null : (selection?.sessionId ?? null)}
          inSessionDetail={section === 'chat' && isConnected && chatMeta.inSessionDetail}
          callActive={incomingCall}
          callMinimized={callMinimized}
          workspaces={workspaces}
          localNotice={localNotice}
          personaName={personaName}
          visuals={personaVisuals}
          onRestoreCall={onRestoreCall}
          onHangupCall={onHangupCall}
          onOpenNoticeSession={onOpenSessionById}
          onSelectWorkspaceSession={handleSelectIslandSession}
          onDismissNotice={onDismissLocalNotice}
        />

        {isConnected && section === 'chat' && originBar !== null && (
          <SessionOriginBar
            backLabel={originBar.backLabel}
            title={originBar.title}
            onBack={originBar.onBack}
          />
        )}

        {(factError !== null || actionNotice !== null || (!islandEnabled && localNotice !== null)) && (
          <div className="px-3.5 pt-2 space-y-2 shrink-0">
            {factError !== null && (
              <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={factError} />
            )}
            {actionNotice !== null && (
              <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={actionNotice} />
            )}
            {!islandEnabled && localNotice !== null && (
              <MobileLocalNoticeBanner
                notice={localNotice}
                onOpenSession={onOpenSessionById}
                onDismiss={onDismissLocalNotice}
              />
            )}
          </div>
        )}

        {!isConnected && section !== 'settings' && snapshot !== null && health !== undefined && (
          autoConnecting ? (
            <div className="flex-1 min-h-0 flex items-center justify-center">
              <LoadingState label="正在自动连接主机…" />
            </div>
          ) : (
            <MobileOfflinePanel snapshot={snapshot} busy={factBusy} onOpenConnect={onOpenConnect} />
          )
        )}

        {(isConnected || section === 'settings') && (
          <MobileWorkspaceSectionHost
            section={section}
            isConnected={isConnected}
            keepChatMounted={incomingCall || chatMeta.working}
            windowClass={windowClass}
            shortViewport={shortViewport}
            enterSubmits={enterSubmits}
            selection={selection}
            onSelectSelection={onSelectSelection}
            onSelectSection={onSelectSection}
            activeWorkspace={activeWorkspace}
            connectionKey={connectionKey}
            configRevision={configRevision}
            metricsOpenRef={metricsOpenRef}
            goalsRefreshRef={goalsRefreshRef}
            memoryRefreshRef={memoryRefreshRef}
            goalsOpen={goalsOpen}
            onCloseGoals={() => onSetGoalsOpen(false)}
            subagentsOpen={subagentsOpen}
            onCloseSubagents={() => onSetSubagentsOpen(false)}
            jobsOpen={jobsOpen}
            onCloseJobs={() => onSetJobsOpen(false)}
            onChatMetaChange={onChatMetaChange}
            incomingShareText={incomingShareText}
            incomingShareSource={incomingShareSource}
            incomingShareAttachment={incomingShareAttachment}
            onStageShareText={onStageShareText}
            onClearIncomingShareText={onClearIncomingShareText}
            onClearIncomingShareAttachment={onClearIncomingShareAttachment}
            heroPendingCount={heroPending.totalCount}
            onOpenHeroPendingQuestion={
              heroPending.firstTarget !== null ? handleOpenHeroPending : undefined
            }
            voiceStartRef={voiceStartRef}
            onVoiceStartReady={onVoiceStartReady}
            voiceStopRef={voiceStopRef}
            textSubmitRef={textSubmitRef}
            sessionReloadRef={sessionReloadRef}
            onStartCall={onOpenCallOverlayOnly}
            onBumpConfigRevision={onBumpConfigRevision}
            snapshot={snapshot}
            onOpenHostSheet={() => onSetHostSheetOpen(true)}
            onOpenConnect={onOpenConnect}
            theme={theme}
            onToggleTheme={onToggleTheme}
            notificationsEnabled={notificationsEnabled}
            onToggleNotifications={onToggleNotifications}
            pendingSettingsSection={pendingSettingsSection}
            onConsumePendingSettingsSection={onConsumePendingSettingsSection}
          />
        )}
      </main>

      {windowClass !== 'expanded' && (
        <MobileDrawerOverlay
          open={drawerOpen}
          dragHandleRef={drawerDragHandleRef}
          onClose={handleCloseDrawer}
          drawerProps={drawerProps}
        />
      )}

      <MobileIncomingCall
        open={incomingCall}
        minimized={callMinimized}
        shortViewport={shortViewport}
        personaName={personaName}
        userName={userName}
        portraitUrl={portraitUrl}
        visuals={personaVisuals}
        userAvatarUrl={userAvatarUrl}
        onMinimize={islandEnabled ? onMinimizeCall : undefined}
        onSubmitText={chatMeta.writable ? handleCallSubmitText : undefined}
        onHangup={onHangupCall}
      />

      <MobilePartnerSheet
        open={partnerSheetOpen}
        onClose={() => onSetPartnerSheetOpen(false)}
        personaName={personaName}
        personaRole={personaRole}
        visuals={personaVisuals}
        isConnected={isConnected}
        islandEnabled={islandEnabled}
        onToggleIsland={onSetIslandEnabled}
        onStartVoiceCall={onStartVoiceCall}
        onOpenPersonaSettings={onOpenPersonaSettings}
      />

      <MobileWorkspaceOverlays
        hostSheetOpen={hostSheetOpen}
        onCloseHostSheet={() => onSetHostSheetOpen(false)}
        snapshot={snapshot}
        busy={factBusy}
        switchingId={switchingId}
        onRetryProbe={() => void retryProbe()}
        onSwitchProfile={onSwitchProfile}
        onOpenConnect={onOpenConnect}
        searchOpen={searchOpen}
        onCloseSearch={() => onSetSearchOpen(false)}
        workspaces={workspaces}
        selectedSessionId={selection?.sessionId ?? null}
        onSelectSession={(ws, session) => {
          onSelectSelection(selectionOf(ws, session));
          onSelectSection('chat');
        }}
        onCreateNew={onCreateDraft}
      />

      <MobileUpdatePrompt />
    </div>
  );
};
