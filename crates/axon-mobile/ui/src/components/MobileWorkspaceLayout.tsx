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
} from './MobileNavigationShell';
import { MobileOfflinePanel } from './MobileOfflinePanel';
import { MobileTopBar } from './MobileTopBar';
import { MobileIncomingCall } from './MobileIncomingCall';
import { MobileUpdatePrompt } from './MobileUpdateHint';
import { resetCallStream } from './callStream';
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
  incomingCall,
  onSetIncomingCall,
  voiceStartRef,
  voiceStopRef,
  sessionReloadRef,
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
  onClearIncomingShareText,
  incomingShareAttachment,
  onClearIncomingShareAttachment,
}) => {
  const metricsOpenRef = useRef<(() => void) | null>(null);
  const goalsRefreshRef = useRef<(() => void) | null>(null);
  const shortViewport = viewportState?.shortViewport === true;
  const health = snapshot?.health;

  const { drawerDragOffset, swipeHandlers } = useDrawerSwipe({
    windowClass,
    drawerOpen,
    navMode,
    gestureLeft,
    onSetDrawerOpen,
  });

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
    ],
  );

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
        />
      )}

      <main className="flex-1 min-w-0 min-h-0 flex flex-col bg-canvas">
        <MobileTopBar
          windowClass={windowClass}
          shortViewport={shortViewport}
          onToggleNav={() => {
            if (windowClass === 'expanded') onToggleSidebar();
            else onSetDrawerOpen(true);
          }}
          title={headerTitle}
          statusDot={headerDot}
          onOpenHostSheet={() => onSetHostSheetOpen(true)}
          onStartCall={() => {
            resetCallStream();
            onSetIncomingCall(true);
            voiceStartRef.current?.();
          }}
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
            }
          }}
          onReloadSession={() => sessionReloadRef.current?.()}
        />

        {isConnected && section === 'chat' && originBar !== null && (
          <SessionOriginBar
            backLabel={originBar.backLabel}
            title={originBar.title}
            onBack={originBar.onBack}
          />
        )}

        {(factError !== null || actionNotice !== null || localNotice !== null) && (
          <div className="px-3.5 pt-2 space-y-2 shrink-0">
            {factError !== null && (
              <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={factError} />
            )}
            {actionNotice !== null && (
              <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={actionNotice} />
            )}
            {localNotice !== null && (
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
            goalsOpen={goalsOpen}
            onCloseGoals={() => onSetGoalsOpen(false)}
            subagentsOpen={subagentsOpen}
            onCloseSubagents={() => onSetSubagentsOpen(false)}
            jobsOpen={jobsOpen}
            onCloseJobs={() => onSetJobsOpen(false)}
            onChatMetaChange={onChatMetaChange}
            incomingShareText={incomingShareText}
            incomingShareAttachment={incomingShareAttachment}
            onClearIncomingShareText={onClearIncomingShareText}
            onClearIncomingShareAttachment={onClearIncomingShareAttachment}
            voiceStartRef={voiceStartRef}
            voiceStopRef={voiceStopRef}
            sessionReloadRef={sessionReloadRef}
            onStartCall={() => {
              resetCallStream();
              onSetIncomingCall(true);
            }}
            onBumpConfigRevision={onBumpConfigRevision}
            snapshot={snapshot}
            onOpenHostSheet={() => onSetHostSheetOpen(true)}
            onOpenConnect={onOpenConnect}
            theme={theme}
            onToggleTheme={onToggleTheme}
            notificationsEnabled={notificationsEnabled}
            onToggleNotifications={onToggleNotifications}
          />
        )}
      </main>

      {windowClass !== 'expanded' && (
        <MobileDrawerOverlay
          open={drawerOpen}
          dragOffsetX={drawerDragOffset}
          onClose={handleCloseDrawer}
          drawerProps={drawerProps}
        />
      )}

      <MobileIncomingCall
        open={incomingCall}
        shortViewport={shortViewport}
        personaName={personaName}
        userName={userName}
        portraitUrl={portraitUrl}
        userAvatarUrl={userAvatarUrl}
        onHangup={() => {
          onSetIncomingCall(false);
          resetCallStream();
          voiceStopRef.current?.();
        }}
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
